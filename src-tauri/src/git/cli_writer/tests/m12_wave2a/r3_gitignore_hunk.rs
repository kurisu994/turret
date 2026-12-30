//! Wave 2A 第 3 轮 `.gitignore` 原子替换、测试隔离与 Hunk 局部暂存定向回归测试（P0-06 / P0-N01 / P0-N03 / P1-02 / P1-03 / P1-04 / P1-07 / P1-09 / P1-N02 / P1-N03 / P2-N01 / P2-N02）

use super::*;
use crate::git::cli_writer::discard_guard::reject_tracked_path_case_alias_or_physical_collision;
use crate::git::cli_writer::discard_index::{fold_path_case_key, DiscardAuthoritativeView};
use crate::git::cli_writer::{
    append_gitignore_with_hooks, apply_hunk_with_before_spawn_hook, GitignoreTestHooks,
};
use std::io::{Seek, SeekFrom, Write};

fn assert_no_gitignore_temp_leak(repo_root: &Path) {
    let leaked: Vec<String> = fs::read_dir(repo_root)
        .expect("read repo root")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            n.starts_with(".turret-gitignore-")
                || n.starts_with(".turret-tmp-cleanup-")
                || n.starts_with(".turret-unlink-guard-")
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "must not leak gitignore temp or swap-guard files: {leaked:?}"
    );
}

#[test]
fn m12_r3_p0_06_gitignore_after_reread_concurrent_edit_and_concurrent_create_protected() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p006", true);
        repo.write_file("logs/app.log", b"log\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p006-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Subcase A：原本 `.gitignore` 不存在；在二读之后、原子创建（RENAME_EXCL / RENAME_NOREPLACE）之前并发新建 `.gitignore`
        assert!(!repo.path().join(".gitignore").exists());
        let gi_create = repo.path().join(".gitignore");
        let err_create = append_gitignore_with_hooks(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "logs/app.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/logs/app.log".to_string(),
                operation_id: "op-r3-p006-conc-create".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            GitignoreTestHooks {
                before_reread: None,
                after_reread_before_commit: Some(Box::new(move || {
                    fs::write(&gi_create, b"# concurrently created by user\n*.secret\n")
                        .expect("concurrently create .gitignore");
                })),
            },
        )
        .await
        .expect_err("concurrently created .gitignore must NOT be clobbered");
        assert_eq!(err_create.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"# concurrently created by user\n*.secret\n",
            "concurrently created .gitignore must remain 100% intact"
        );
        assert_no_gitignore_temp_leak(repo.path());

        // Subcase B：原本 `.gitignore` 已存在；在二读之后、原子交换（RENAME_SWAP / RENAME_EXCHANGE / ReplaceFileW）之前并发修改 `.gitignore`
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let gi_edit = repo.path().join(".gitignore");
        let err_edit = append_gitignore_with_hooks(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: "logs/app.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/logs/app.log".to_string(),
                operation_id: "op-r3-p006-conc-edit".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            GitignoreTestHooks {
                before_reread: None,
                after_reread_before_commit: Some(Box::new(move || {
                    fs::write(&gi_edit, b"# edited after reread before atomic swap\n*.keep\n")
                        .expect("concurrent edit after reread");
                })),
            },
        )
        .await
        .expect_err("concurrent edit after second reread must be detected and rolled back");
        assert_eq!(err_edit.code, AppErrorCode::StaleState);
        assert_eq!(
            repo.read_file(".gitignore"),
            b"# edited after reread before atomic swap\n*.keep\n",
            "concurrent edit after second reread must be swapped back intact"
        );
        assert_no_gitignore_temp_leak(repo.path());
    });
}

#[test]
fn m12_r3_p0_n03_gitignore_same_inode_inplace_tamper_after_flush_rejected() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p0n03", true);
        repo.write_file(".gitignore", b"base.rule\n");
        repo.write_file("tmp/file.log", b"x\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p0n03-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let repo_root = repo.path().to_path_buf();
        let tampered = Arc::new(AtomicBool::new(false));
        let tampered_c = Arc::clone(&tampered);
        let win_blocked_open = Arc::new(AtomicBool::new(false));
        let win_blocked_c = Arc::clone(&win_blocked_open);

        // 刷盘之后、原子发布之前：
        // - POSIX：对同一 inode 临时文件原地改写等长字节，验证内容校验拒绝发布；
        // - Windows：零共享句柄存活时操作系统本身拒绝外部重新打开写入（P2-R4-02）。
        let res = append_gitignore_with_hooks(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "tmp/file.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/tmp/file.log".to_string(),
                operation_id: "op-r3-p0n03-tamper".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            GitignoreTestHooks {
                before_reread: None,
                after_reread_before_commit: Some(Box::new(move || {
                    let tmp_entry = fs::read_dir(&repo_root)
                        .expect("list root")
                        .filter_map(Result::ok)
                        .find(|e| {
                            e.file_name()
                                .to_string_lossy()
                                .starts_with(".turret-gitignore-")
                        })
                        .expect("temp file must exist");
                    match fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(tmp_entry.path())
                    {
                        Ok(mut f) => {
                            f.seek(SeekFrom::Start(0)).expect("seek start");
                            f.write_all(b"EVIL").expect("inplace tamper 4 bytes");
                            f.sync_all().expect("sync tampered");
                            tampered_c.store(true, Ordering::SeqCst);
                        }
                        Err(_) if platform::current_platform() == PlatformTarget::Windows => {
                            win_blocked_c.store(true, Ordering::SeqCst);
                        }
                        Err(err) => panic!("POSIX same-inode open must succeed: {err}"),
                    }
                })),
            },
        )
        .await;

        if platform::current_platform() == PlatformTarget::Windows {
            assert!(
                win_blocked_open.load(Ordering::SeqCst),
                "Windows zero-share temp handle must reject concurrent open for tampering"
            );
            res.expect("un-tampered Windows append_gitignore should complete cleanly");
        } else {
            let err = res.expect_err("same-inode tampered temp file must be rejected before publish");
            assert!(tampered.load(Ordering::SeqCst));
            assert_eq!(err.code, AppErrorCode::IoError);
            assert_eq!(
                repo.read_file(".gitignore"),
                b"base.rule\n",
                ".gitignore must NOT receive tampered temp content"
            );
        }
        assert_no_gitignore_temp_leak(repo.path());
    });
}

#[test]
fn m12_r3_p1_07_gitignore_after_reread_temp_swap_preserves_foreign_file() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p107-swap", true);
        repo.write_file(".gitignore", b"keep.rule\n");
        repo.write_file("tmp/one.log", b"1\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p107-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let repo_root = repo.path().to_path_buf();
        let planted_name = Arc::new(StdMutex::new(Option::<String>::None));
        let planted_c = Arc::clone(&planted_name);
        let win_blocked_unlink = Arc::new(AtomicBool::new(false));
        let win_blocked_c = Arc::clone(&win_blocked_unlink);

        let res = append_gitignore_with_hooks(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "tmp/one.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/tmp/one.log".to_string(),
                operation_id: "op-r3-p107-late-swap".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            GitignoreTestHooks {
                before_reread: None,
                after_reread_before_commit: Some(Box::new(move || {
                    let tmp_entry = fs::read_dir(&repo_root)
                        .expect("list root")
                        .filter_map(Result::ok)
                        .find(|e| {
                            e.file_name()
                                .to_string_lossy()
                                .starts_with(".turret-gitignore-")
                        })
                        .expect("temp file must exist");
                    let name = tmp_entry.file_name().to_string_lossy().into_owned();
                    let p = tmp_entry.path();
                    match fs::remove_file(&p) {
                        Ok(()) => {
                            fs::write(&p, b"FOREIGN-INODE-CONTENT\n").expect("plant foreign file");
                            *planted_c.lock().unwrap() = Some(name);
                        }
                        Err(_) if platform::current_platform() == PlatformTarget::Windows => {
                            win_blocked_c.store(true, Ordering::SeqCst);
                        }
                        Err(err) => panic!("POSIX unlink original tmp must succeed: {err}"),
                    }
                })),
            },
        )
        .await;

        if platform::current_platform() == PlatformTarget::Windows {
            assert!(
                win_blocked_unlink.load(Ordering::SeqCst),
                "Windows zero-share temp handle must block external remove_file before commit"
            );
            res.expect("un-swapped Windows append_gitignore should complete cleanly");
        } else {
            let err =
                res.expect_err("foreign file planted at temp name right before commit must be rejected");
            assert_eq!(err.code, AppErrorCode::IoError);
            assert_eq!(repo.read_file(".gitignore"), b"keep.rule\n");
            let name = planted_name.lock().unwrap().clone().expect("planted name");
            assert_eq!(
                repo.read_file(&name),
                b"FOREIGN-INODE-CONTENT\n",
                "identity-checked cleanup must preserve foreign file"
            );
        }
    });
}

#[test]
fn m12_r3_p1_09_gitignore_cancel_after_reread_before_commit_aborts_cleanly() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p109-gi", true);
        repo.write_file(".gitignore", b"keep/\n");
        repo.write_file("tmp/late.log", b"late\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p109-gi-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let cancel_tok = CancellationToken::new();
        let cancel_hook = cancel_tok.clone();
        let err = append_gitignore_with_hooks(
            &handle,
            AppendGitignoreRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "tmp/late.log".to_string(),
                mode: IgnoreRuleMode::ExactPath,
                expected_is_directory: false,
                expected_rule: "/tmp/late.log".to_string(),
                operation_id: "op-r3-p109-after-reread".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            Some(&cancel_tok),
            GitignoreTestHooks {
                before_reread: None,
                after_reread_before_commit: Some(Box::new(move || {
                    cancel_hook.cancel();
                })),
            },
        )
        .await
        .expect_err("cancel after reread and right before commit must abort");

        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert_eq!(repo.read_file(".gitignore"), b"keep/\n");
        assert_no_gitignore_temp_leak(repo.path());
    });
}

#[test]
fn m12_r3_p1_n03_gitignore_protects_tracked_case_alias_and_physical_node() {
    // 1. 卷无关纯逻辑验证：在任何文件系统上模拟大小写不敏感卷，拦截已跟踪文件/目录的大小写别名
    let mut view = DiscardAuthoritativeView::default();
    let tracked_raw = b"Src/Tracked.txt".to_vec();
    let tracked_dir = b"Src".to_vec();
    view.stage0_entries
        .insert(tracked_raw.clone(), (0o100644, "a".repeat(40)));
    view.folded_stage0
        .insert(fold_path_case_key(&tracked_raw), tracked_raw.clone());
    view.dir_prefixes.insert(tracked_dir.clone());
    view.folded_dir_prefixes
        .insert(fold_path_case_key(&tracked_dir), tracked_dir.clone());

    let dummy_root = ExclusiveTempDir::new_or_panic("turret-m12-r3-p1n03-pure");
    let err_file_alias = reject_tracked_path_case_alias_or_physical_collision(
        dummy_root.path(),
        b"src/tracked.txt",
        false,
        None,
        &[],
        &[],
        &view,
        false,
        "src/tracked.txt",
        "追加 .gitignore 规则",
    )
    .expect_err("case-alias file must be rejected");
    assert_eq!(err_file_alias.code, AppErrorCode::InvalidInput);

    let err_dir_alias = reject_tracked_path_case_alias_or_physical_collision(
        dummy_root.path(),
        b"src",
        true,
        None,
        &[],
        &[],
        &view,
        false,
        "src",
        "追加 .gitignore 规则",
    )
    .expect_err("case-alias directory must be rejected");
    assert_eq!(err_dir_alias.code, AppErrorCode::InvalidInput);

    // 2. 真实隔离仓端到端验证（大小写不敏感卷直接命中）
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p1n03-real", true);
        repo.write_file(".gitignore", b"init/\n");
        repo.write_file("Src/Tracked.txt", b"important tracked\n");
        repo.git_ok(&["add", ".gitignore", "Src/Tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add Src/Tracked.txt"]);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p1n03-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        if !platform::is_dir_case_sensitive(handle.worktree_root()) {
            let err_f = append_gitignore(
                &handle,
                AppendGitignoreRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: "src/tracked.txt".to_string(),
                    mode: IgnoreRuleMode::ExactPath,
                    expected_is_directory: false,
                    expected_rule: "/src/tracked.txt".to_string(),
                    operation_id: "op-r3-p1n03-file".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect_err("case-alias tracked file must be rejected by append_gitignore");
            assert_eq!(err_f.code, AppErrorCode::InvalidInput);

            let snap1 = handle.latest_snapshot();
            let err_d = append_gitignore(
                &handle,
                AppendGitignoreRequest {
                    repo_id: snap1.repo_id.clone(),
                    repo_path: "src".to_string(),
                    mode: IgnoreRuleMode::Directory,
                    expected_is_directory: true,
                    expected_rule: "/src/".to_string(),
                    operation_id: "op-r3-p1n03-dir".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect_err("case-alias tracked directory must be rejected by append_gitignore");
            assert_eq!(err_d.code, AppErrorCode::InvalidInput);
            assert_eq!(repo.read_file(".gitignore"), b"init/\n");
        } else {
            // P2-04：在大小写敏感卷上也不得静默跳过，通过硬链接物理同节点验证真实端到端拦截
            let hardlink_path = repo.path().join("alias_hardlink.txt");
            fs::hard_link(repo.path().join("Src/Tracked.txt"), &hardlink_path)
                .expect("create hardlink to tracked file");
            let snap_hl = handle.refresh_snapshot(None).await.expect("refresh hardlink");
            let err_hl = append_gitignore(
                &handle,
                AppendGitignoreRequest {
                    repo_id: snap_hl.repo_id.clone(),
                    repo_path: "alias_hardlink.txt".to_string(),
                    mode: IgnoreRuleMode::ExactPath,
                    expected_is_directory: false,
                    expected_rule: "/alias_hardlink.txt".to_string(),
                    operation_id: "op-r3-p1n03-hardlink".to_string(),
                    expected_state_version: snap_hl.state_version,
                    expected_index_version: snap_hl.index_version,
                },
                None,
            )
            .await
            .expect_err("hardlink pointing to same physical node as tracked file must be rejected");
            assert_eq!(err_hl.code, AppErrorCode::InvalidInput);
            assert_eq!(repo.read_file(".gitignore"), b"init/\n");
        }
    });
}

#[test]
fn m12_r3_p0_n01_isolated_test_git_cmd_strips_inherited_git_env_and_protects_decoy_repo() {
    // 构造独立的临时诱饵仓库与目标测试仓库，绝不触碰本仓或宿主进程全局环境变量
    let decoy = TempGitRepo::new("turret-m12-r3-p0n01-decoy", true);
    decoy.write_file("decoy.txt", b"decoy-original-bytes\n");
    decoy.git_ok(&["add", "decoy.txt"]);
    decoy.git_ok(&["commit", "-m", "feat: decoy base"]);

    let decoy_head_before = String::from_utf8_lossy(&decoy.git_raw(&["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_string();
    let decoy_index_before = fs::read(decoy.path().join(".git").join("index")).expect("decoy index");
    let decoy_wt_before = decoy.read_file("decoy.txt");

    let target = TempGitRepo::new("turret-m12-r3-p0n01-target", true);
    target.write_file("target_added.txt", b"target-only\n");

    // 1. 验证 build_isolated_test_git_cmd 明确剥离所有危险的继承 GIT_* 重定向变量
    let cmd = build_isolated_test_git_cmd(
        &target.env_state,
        target.path(),
        &["add", "target_added.txt"],
        &target.isolated_git_envs(),
    );
    let env_map: HashMap<String, Option<String>> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect();
    for forbidden in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
    ] {
        assert_eq!(
            env_map.get(forbidden),
            Some(&None),
            "build_isolated_test_git_cmd must explicitly remove inherited {forbidden}"
        );
    }

    // 2. 实际通过隔离命令在目标仓执行 add & commit，并断言诱饵仓 HEAD、Index 与工作区逐字节不变
    let mut add_cmd = build_isolated_test_git_cmd(
        &target.env_state,
        target.path(),
        &["add", "target_added.txt"],
        &target.isolated_git_envs(),
    );
    assert!(add_cmd.status().expect("isolated git add").success());
    let mut commit_cmd = build_isolated_test_git_cmd(
        &target.env_state,
        target.path(),
        &["commit", "-m", "feat: commit target only"],
        &target.isolated_git_envs(),
    );
    assert!(commit_cmd.status().expect("isolated git commit").success());

    let decoy_head_after = String::from_utf8_lossy(&decoy.git_raw(&["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_string();
    let decoy_index_after = fs::read(decoy.path().join(".git").join("index")).expect("decoy index");
    let decoy_wt_after = decoy.read_file("decoy.txt");

    assert_eq!(decoy_head_after, decoy_head_before, "decoy HEAD must be untouched");
    assert_eq!(decoy_index_after, decoy_index_before, "decoy Index must be untouched");
    assert_eq!(decoy_wt_after, decoy_wt_before, "decoy worktree must be untouched");
}

#[test]
fn m12_r3_p1_02_large_over_16mib_file_middle_equal_length_edit_and_hash_cancel() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p102-large", true);
        let target = "large_17mib.txt";

        // 构造超过 16 MiB（约 17 MiB）的纯文本文件，前部小改、正中段（~8.5 MiB）远离首尾 4 MiB
        let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n"; // 64 bytes/line
        let line_count = (17 * 1024 * 1024) / line.len();
        let mut base = Vec::with_capacity(line_count * line.len() + 64);
        base.extend_from_slice(b"header-line-original\n");
        for _ in 0..line_count {
            base.extend_from_slice(line.as_bytes());
        }
        assert!(base.len() > 16 * 1024 * 1024);

        repo.write_file(target, &base);
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: add 17 MiB file"]);

        // 修改开头一行产生单个小 Hunk
        let mut modified = base.clone();
        modified[..20].copy_from_slice(b"header-line-EDITED!!");
        repo.write_file(target, &modified);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p102-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff of >16 MiB file");

        // 1. 在启动 git apply 紧邻前，原地改写文件正中段（8.5 MiB 处）等长 4 字节（首尾各 4 MiB 纹丝不动、总长度不变）
        let target_abs = repo.path().join(target);
        let mid_offset = (base.len() / 2) as u64;
        let err_mid = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint.clone(),
                ignore_whitespace: false,
                operation_id: "op-r3-p102-mid-edit".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(Box::new(move || {
                let mut f = fs::OpenOptions::new()
                    .write(true)
                    .open(&target_abs)
                    .expect("open large file");
                f.seek(SeekFrom::Start(mid_offset)).expect("seek middle");
                f.write_all(b"ZZZZ").expect("overwrite 4 middle bytes");
                f.sync_all().expect("sync");
            })),
        )
        .await
        .expect_err("middle equal-length edit of >16 MiB file must be caught by full SHA-256");
        assert_eq!(err_mid.code, AppErrorCode::StaleState);

        // 确认 Index 仍保持原始 header，未写入过期补丁
        let idx_head = &read_index_blob_bytes(&repo, target)[..21];
        assert_eq!(idx_head, b"header-line-original\n");

        // 2. 验证大文件全量哈希期间取消立刻中断返回 Cancelled
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let err_cancel = reader::probe_worktree_target_fingerprint_cancellable(
            handle.worktree_root(),
            Path::new(target),
            Some(&cancelled),
        )
        .expect_err("cancelled full hash must return Cancelled");
        assert_eq!(err_cancel.code, AppErrorCode::Cancelled);
    });
}

#[test]
fn m12_r3_p1_03_p1_04_untracked_stage_rejects_gitattributes_and_gitignore_change_before_apply_spawn(
) {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p103-attr", true);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        let target = "ut_attr.txt";
        repo.write_file(target, b"line1\r\nline2\r\n");

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p103-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // Case A（P1-03）：启动 git apply 前写入 .gitattributes 改变行尾转换规则与目标 blob OID -> 必须拒绝 StaleState
        let diff0 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff0");

        let attr_path = repo.path().join(".gitattributes");
        let err_attr = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff0.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r3-p103-attr-drift".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            Some(Box::new(move || {
                fs::write(&attr_path, b"*.txt text eol=lf\n").expect("write .gitattributes");
            })),
        )
        .await
        .expect_err(".gitattributes drift before git apply must reject stale transformed content");
        assert_eq!(err_attr.code, AppErrorCode::StaleState);
        // 确认未跟踪文件未被写入 Index
        let ls_a = repo.git_raw(&["ls-files", "--stage", "--", target]);
        assert!(ls_a.stdout.is_empty(), "target must NOT be staged after attr drift");

        // 清理 .gitattributes 后测试 Case B（P1-04）：启动 git apply 前写入 .gitignore 忽略该未跟踪文件 -> 必须拒绝 StaleState
        fs::remove_file(repo.path().join(".gitattributes")).expect("remove .gitattributes");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh snap1");
        let diff1 = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: target.to_string(),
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
        .expect("read diff1");

        let gi_path = repo.path().join(".gitignore");
        let err_ign = apply_hunk_with_before_spawn_hook(
            &handle,
            ApplyHunkRequest {
                repo_id: snap1.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff1.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r3-p104-ign-drift".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            Some(Box::new(move || {
                fs::write(&gi_path, b"ut_attr.txt\n").expect("write .gitignore");
            })),
        )
        .await
        .expect_err("untracked file ignored before git apply must be rejected");
        assert_eq!(err_ign.code, AppErrorCode::StaleState);
        let ls_b = repo.git_raw(&["ls-files", "--stage", "--", target]);
        assert!(ls_b.stdout.is_empty(), "ignored untracked file must NOT be staged");
    });
}

#[test]
fn m12_r3_p1_n02_untracked_stage_mode_matches_git_add_under_core_filemode_false_and_true() {
    let rt = build_test_rt();
    rt.block_on(async {
        for (case_label, filemode_val) in [("filemode-false", "false"), ("filemode-true", "true")] {
            let repo = TempGitRepo::new(&format!("turret-m12-r3-p1n02-{case_label}"), true);
            repo.git_ok(&["config", "--local", "core.filemode", filemode_val]);

            let script_body = b"#!/bin/sh\necho hello\n";
            let hunk_script = "run_hunk.sh";
            let ref_script = "run_gitadd.sh";
            repo.write_file(hunk_script, script_body);
            repo.write_file(ref_script, script_body);

            // 在 POSIX 上设置可执行位，验证 core.filemode=false 下不误写 100755，core.filemode=true 下与 git add 同为 100755
            if platform::current_platform() != PlatformTarget::Windows {
                let mut perms_h = fs::metadata(repo.path().join(hunk_script))
                    .expect("meta")
                    .permissions();
                let mut perms_r = fs::metadata(repo.path().join(ref_script))
                    .expect("meta")
                    .permissions();
                // 仅通过已有平台兼容工具或 chmod 命令设置可执行位，零新增平台 #[cfg]
                let _ = (&mut perms_h, &mut perms_r);
                let chmod_status = std::process::Command::new("chmod")
                    .args(["+x"])
                    .arg(repo.path().join(hunk_script))
                    .arg(repo.path().join(ref_script))
                    .status()
                    .expect("chmod +x");
                assert!(chmod_status.success());
            }

            // 对照组执行常规 git add
            repo.git_ok(&["add", ref_script]);
            let ref_stage_line =
                String::from_utf8_lossy(&repo.git_raw(&["ls-files", "--stage", "--", ref_script]).stdout)
                    .trim()
                    .to_string();
            let mut ref_cols = ref_stage_line.split_whitespace();
            let ref_mode = ref_cols.next().expect("ref mode").to_string();
            let ref_oid = ref_cols.next().expect("ref oid").to_string();
            if filemode_val == "false" || platform::current_platform() == PlatformTarget::Windows {
                assert_eq!(ref_mode, "100644", "{case_label}: git add expected 100644");
            } else {
                assert_eq!(ref_mode, "100755", "{case_label}: git add expected 100755");
            }

            let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p1n02-data");
            let manager = repo.new_isolated_manager(data_dir.path());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            let diff = reader::read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: hunk_script.to_string(),
                    basis: DiffBasis::Unstaged,
                    ignore_whitespace: false,
                    state_version: snap0.state_version,
                    index_version: snap0.index_version,
                    request_id: None,
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: None,
                    parent_oid: None,
                },
                &repo.env_state,
            )
            .await
            .expect("read untracked script diff");

            let _snap1 = apply_hunk(
                &handle,
                ApplyHunkRequest {
                    repo_id: snap0.repo_id.clone(),
                    repo_path: hunk_script.to_string(),
                    basis: DiffBasis::Unstaged,
                    action: HunkAction::Stage,
                    hunk_index: 0,
                    hunk_id: Some("hunk-0".to_string()),
                    source_fingerprint: diff.source_fingerprint,
                    ignore_whitespace: false,
                    operation_id: format!("op-r3-p1n02-{case_label}"),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect("untracked hunk stage should succeed");

            let hunk_stage_line =
                String::from_utf8_lossy(&repo.git_raw(&["ls-files", "--stage", "--", hunk_script]).stdout)
                    .trim()
                    .to_string();
            let mut hunk_cols = hunk_stage_line.split_whitespace();
            let hunk_mode = hunk_cols.next().expect("hunk mode");
            let hunk_oid = hunk_cols.next().expect("hunk oid");

            assert_eq!(
                hunk_mode, ref_mode,
                "{case_label}: hunk stage mode must match regular git add"
            );
            assert_eq!(
                hunk_oid, ref_oid,
                "{case_label}: hunk stage blob OID must match regular git add"
            );
        }
    });
}

#[test]
fn m12_r3_p2_n01_diff_suppress_blank_empty_true_still_applies_hunk_cleanly() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-p2n01-blank", true);
        // 显式开启 diff.suppressBlankEmpty=true（旧只读参数若未覆盖，空行上下文会丢前导空格导致 patcher 拒写）
        repo.git_ok(&["config", "--local", "diff.suppressBlankEmpty", "true"]);

        let target = "with_blank_ctx.txt";
        let base = b"alpha\n\nbeta\n\ngamma\n";
        let modified = b"alpha\n\nBETA-EDITED\n\ngamma\n";
        repo.write_file(target, base);
        repo.git_ok(&["add", target]);
        repo.git_ok(&["commit", "-m", "feat: add blank lines fixture"]);
        repo.write_file(target, modified);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-m12-r3-p2n01-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let diff = reader::read_file_diff_with_env(
            &handle,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: snap0.state_version,
                index_version: snap0.index_version,
                request_id: None,
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
            &repo.env_state,
        )
        .await
        .expect("read diff under suppressBlankEmpty=true");

        let _snap1 = apply_hunk(
            &handle,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: target.to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Stage,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-r3-p2n01-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("apply_hunk must succeed even when repo has diff.suppressBlankEmpty=true");

        assert_eq!(read_index_blob_bytes(&repo, target), modified);
    });
}
