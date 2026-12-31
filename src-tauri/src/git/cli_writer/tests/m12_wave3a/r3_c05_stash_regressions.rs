//! M1.2 Wave 3A 第 3/4 轮回归测试（c05 Stash）：
//! 覆盖 W3A-R2-P0-01、P0-02、P0-07、P0-10、P1-01..06，以及 W3A-R3-P0-02、P0-07、P0-11、P1-02..05、P1-07、P1-08、P1-13、P1-14。

use super::*;
use crate::env_fix::{
    set_next_post_spawn_fault_for_test, FirstObservedExit, ProcessRunnerPostSpawnFault,
};
use crate::git::reader::extract_exact_target_diff_sections;
use crate::ipc::{
    DiffTruncatedReason, StashApplyRequest, StashDetailRequest, StashDropRequest, StashDropStatus,
    StashFileSource, StashListRequest, StashPopRequest, StashSaveRequest,
};

#[test]
fn r3_c05_p0_01_and_p0_10_in_lock_cancel_close_and_physical_repo_swap_before_commit() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c05-p001", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c05-p001-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.write_file("tracked.txt", b"payload for lock-held barriers\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("锁内终检 Stash".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p001-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save stash");
        let oid = saved.created_stash_oid.clone().expect("oid");
        let token = handle.session_token();

        // 1. 持双锁并写完锁文件 `sync_all()` 之后、首次不可逆提交前触发取消 -> Drop 拦截返回 Cancelled，原 Stash 完好且无残留锁！
        let cancel_tok = CancellationToken::new();
        let cancel_in_lock = cancel_tok.clone();
        let snap_now = handle.latest_snapshot();
        let drop_cancelled = stash_drop_with_hooks(
            &handle,
            &token,
            StashDropRequest {
                repo_id: snap_now.repo_id.clone(),
                expected_stash_oid: oid.clone(),
                operation_id: "op-r3-p001-drop-in-lock-cancel".to_string(),
                expected_state_version: snap_now.state_version,
                expected_index_version: snap_now.index_version,
            },
            Some(&cancel_tok),
            StashDropTestHooks {
                after_prepare_before_commit: Some(Box::new(move || {
                    cancel_in_lock.cancel();
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("drop cancelled inside lock before commit MUST abort");
        assert_eq!(drop_cancelled.code, AppErrorCode::Cancelled);
        assert!(
            !handle.common_dir().join("refs").join("stash.lock").exists(),
            "owned refs/stash.lock must be cleaned up on cancel"
        );
        assert!(
            !handle
                .common_dir()
                .join("logs")
                .join("refs")
                .join("stash.lock")
                .exists(),
            "owned logs/refs/stash.lock must be cleaned up on cancel"
        );
        let list_1 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after lock cancel");
        assert_eq!(list_1.stashes.len(), 1);
        assert_eq!(list_1.stashes[0].stash_oid, oid);

        // 2. Pop 在持锁准备完成、提交删除前被取消 -> 返回已应用、未删除且原 Stash 保留！
        let cancel_pop = CancellationToken::new();
        let cancel_pop_in_lock = cancel_pop.clone();
        let snap_pop = handle.latest_snapshot();
        let pop_res = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_pop.repo_id.clone(),
                expected_stash_oid: oid.clone(),
                restore_index: false,
                operation_id: "op-r3-p001-pop-in-lock-cancel".to_string(),
                expected_state_version: snap_pop.state_version,
                expected_index_version: snap_pop.index_version,
            },
            Some(&cancel_pop),
            StashApplyPopTestHooks {
                drop_hooks: Some(StashDropTestHooks {
                    after_prepare_before_commit: Some(Box::new(move || {
                        cancel_pop_in_lock.cancel();
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("pop cancelled in-lock before drop commit must report applied & preserved");
        assert!(!pop_res.stash_dropped);
        assert!(pop_res.stash_preserved);
        assert_eq!(pop_res.drop_status, StashDropStatus::Preserved);
        assert_eq!(
            pop_res.drop_error.as_ref().map(|e| e.code),
            Some(AppErrorCode::Cancelled)
        );
        assert_eq!(repo.read_file("tracked.txt"), b"payload for lock-held barriers\n");

        // 3. 持锁准备完成后、不可逆提交前关仓 -> 必须拦截返回 StaleState，原 Stash 完好
        let mgr_for_close = app_state.repo_manager.clone();
        let repo_id_for_close = snap1.repo_id.clone();
        let snap_close = handle.latest_snapshot();
        let drop_closed = stash_drop_with_hooks(
            &handle,
            &token,
            StashDropRequest {
                repo_id: snap_close.repo_id.clone(),
                expected_stash_oid: oid.clone(),
                operation_id: "op-r3-p001-drop-in-lock-close".to_string(),
                expected_state_version: snap_close.state_version,
                expected_index_version: snap_close.index_version,
            },
            None,
            StashDropTestHooks {
                after_prepare_before_commit: Some(Box::new(move || {
                    let _ = mgr_for_close.close_repo(&repo_id_for_close);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("drop with session closed inside lock before commit MUST fail");
        assert_eq!(drop_closed.code, AppErrorCode::StaleState);

        // 重新打开后确认原 Stash 完好无损
        let (reopened_handle, snap_re) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("reopen");
        let list_re = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_re.repo_id.clone(),
            },
        )
        .await
        .expect("list reopened");
        assert_eq!(list_re.stashes.len(), 1);
        assert_eq!(list_re.stashes[0].stash_oid, oid);

        // 4. W3A-R2-P0-01 & P0-10：持锁准备完成后、首次不可逆提交前，同路径物理目录替换为同 HEAD/Index/Stash 副本 -> 必拦！
        fn copy_dir_recursive_for_test(src: &Path, dst: &Path) {
            fs::create_dir_all(dst).expect("create copy dst dir");
            for entry in fs::read_dir(src).expect("read src dir") {
                let entry = entry.expect("dir entry");
                let ty = entry.file_type().expect("file type");
                let to = dst.join(entry.file_name());
                if ty.is_dir() {
                    copy_dir_recursive_for_test(&entry.path(), &to);
                } else {
                    fs::copy(entry.path(), &to).expect("copy file");
                }
            }
        }
        let swap_stage = ExclusiveTempDir::new_or_panic("turret-m12-r3-c05-swap");
        let copy_dir = swap_stage.path().join("repo-copy");
        copy_dir_recursive_for_test(repo.path(), &copy_dir);
        let orig_dir = repo.path().to_path_buf();
        let displaced_dir = swap_stage.path().join("orig-displaced");
        let d_hook = displaced_dir.clone();
        let c_hook = copy_dir.clone();
        let o_hook = orig_dir.clone();
        let reopened_token = reopened_handle.session_token();
        let drop_swapped = stash_drop_with_hooks(
            &reopened_handle,
            &reopened_token,
            StashDropRequest {
                repo_id: snap_re.repo_id.clone(),
                expected_stash_oid: oid.clone(),
                operation_id: "op-r3-p001-p010-drop-physical-swap".to_string(),
                expected_state_version: snap_re.state_version,
                expected_index_version: snap_re.index_version,
            },
            None,
            StashDropTestHooks {
                after_prepare_before_commit: Some(Box::new(move || {
                    fs::rename(&o_hook, &d_hook).expect("displace original repo");
                    fs::rename(&c_hook, &o_hook).expect("place identical physical copy");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("drop after physical repo swap before commit MUST fail");
        assert_eq!(drop_swapped.code, AppErrorCode::StaleState);
        // 验证替换副本的 refs/stash 未被删，随后还原原仓目录
        let copy_stash = build_isolated_test_git_cmd(
            &repo.env_state,
            &orig_dir,
            &["rev-parse", "--verify", "refs/stash"],
            &repo.isolated_git_envs(),
        )
        .output()
        .expect("check swapped copy refs/stash");
        assert!(copy_stash.status.success());
        assert_eq!(String::from_utf8_lossy(&copy_stash.stdout).trim(), oid);
        fs::rename(&orig_dir, &copy_dir).expect("move copy back");
        fs::rename(&displaced_dir, &orig_dir).expect("restore original repo");

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c05_p0_02_standard_git_drop_packed_refs_drift_and_fsck() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c05-p002-std-drop", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c05-p002-std-drop-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 连续创建 3 条 Stash（S1 / S2 / S3），通过标准 Git 原语删除中间条目 S2，验证顺序与 fsck 合法
        let mut oids = Vec::new();
        for tag in ["S1", "S2", "S3"] {
            repo.write_file("tracked.txt", format!("stash {tag}\n").as_bytes());
            let snap = handle.refresh_snapshot(None).await.expect("refresh");
            let saved = crate::commands::repo_stash_save_in_state(
                &app_state,
                StashSaveRequest {
                    repo_id: snap.repo_id.clone(),
                    message: Some(format!("Stash {tag}")),
                    include_untracked: false,
                    keep_index: false,
                    operation_id: format!("op-r3-std-save-{tag}"),
                    expected_state_version: snap.state_version,
                    expected_index_version: snap.index_version,
                },
            )
            .await
            .expect("save");
            oids.push(saved.created_stash_oid.expect("oid"));
        }

        let snap_mid = handle.latest_snapshot();
        let drop_s2 = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_mid.repo_id.clone(),
                expected_stash_oid: oids[1].clone(),
                operation_id: "op-r3-std-drop-s2".to_string(),
                expected_state_version: snap_mid.state_version,
                expected_index_version: snap_mid.index_version,
            },
        )
        .await
        .expect("drop middle S2");
        assert!(drop_s2.stash_dropped);
        assert!(drop_s2.drop_error.is_none());
        let list_after_mid = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_mid.repo_id.clone(),
            },
        )
        .await
        .expect("list after middle drop");
        let mid_oids: Vec<String> = list_after_mid
            .stashes
            .iter()
            .map(|s| s.stash_oid.clone())
            .collect();
        assert_eq!(mid_oids, vec![oids[2].clone(), oids[0].clone()]);
        repo.git_ok(&["fsck", "--no-progress"]);

        // 2. 启动前（`after_prepare_before_commit`）外部并发插入 S4 导致序号漂移 -> 触发 2 轮重定位精准删除 S3，绝不误删新栈顶 S4
        repo.write_file("tracked.txt", b"stash S4 concurrent drift\n");
        let oid_s4 = repo
            .git_stdout(&["stash", "create", "Stash S4 Drift"])
            .trim()
            .to_string();
        repo.git_ok(&["checkout", "HEAD", "--", "tracked.txt"]);

        let token = handle.session_token();
        let snap_drift = handle.refresh_snapshot(None).await.expect("refresh drift");
        let rp_drift = repo.path().to_path_buf();
        let env_drift = repo.env_state.clone();
        let envs_drift = repo.isolated_git_envs();
        let s4_for_hook = oid_s4.clone();
        let drop_s3_drifted = stash_drop_with_hooks(
            &handle,
            &token,
            StashDropRequest {
                repo_id: snap_drift.repo_id.clone(),
                expected_stash_oid: oids[2].clone(),
                operation_id: "op-r3-std-drop-s3-before-spawn-drift".to_string(),
                expected_state_version: snap_drift.state_version,
                expected_index_version: snap_drift.index_version,
            },
            None,
            StashDropTestHooks {
                after_prepare_before_commit: Some(Box::new(move || {
                    let st = build_isolated_test_git_cmd(
                        &env_drift,
                        &rp_drift,
                        &["stash", "store", "-m", "Stash S4 Drift", &s4_for_hook],
                        &envs_drift,
                    )
                    .output()
                    .expect("store S4 before spawn");
                    assert!(
                        st.status.success(),
                        "store S4 failed: {}",
                        String::from_utf8_lossy(&st.stderr)
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect("drop S3 must detect before_spawn drift, re-locate, and spare S4");
        assert!(drop_s3_drifted.stash_dropped);
        assert!(drop_s3_drifted.drop_error.is_none());

        let list_after_drift = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap_drift.repo_id.clone(),
            },
        )
        .await
        .expect("list after drift retry");
        let drift_oids: Vec<String> = list_after_drift
            .stashes
            .iter()
            .map(|s| s.stash_oid.clone())
            .collect();
        assert_eq!(drift_oids, vec![oid_s4.clone(), oids[0].clone()]);

        // 删除 S4，仅剩 S1，再打包引用至 packed-refs（含非 UTF-8 分支记录与 annotated peeled tag）
        let snap_s4 = handle.latest_snapshot();
        crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_s4.repo_id.clone(),
                expected_stash_oid: oid_s4,
                operation_id: "op-r3-std-drop-s4".to_string(),
                expected_state_version: snap_s4.state_version,
                expected_index_version: snap_s4.index_version,
            },
        )
        .await
        .expect("drop S4");

        let head_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.git_ok(&["branch", "keep-branch-a"]);
        repo.git_ok(&["tag", "-a", "v-keep", "-m", "annotated tag"]);
        repo.git_ok(&["pack-refs", "--all"]);

        let ref_path = handle.common_dir().join("refs").join("stash");
        let packed_path = handle.common_dir().join("packed-refs");
        assert!(!ref_path.exists(), "refs/stash MUST be packed (no loose ref)");
        let packed_before = fs::read(&packed_path).expect("read packed-refs before");
        assert!(
            packed_before.windows(10).any(|w| w == b"refs/stash"),
            "refs/stash MUST be present in packed-refs before drop"
        );
        // 按 Git packed-refs 严格字节序在 refs/heads/ 段内插入非 UTF-8 引用，避免人为破坏字典序触发 packedRefUnsorted
        let mut nonutf8_line = Vec::new();
        nonutf8_line.extend_from_slice(head_oid.as_bytes());
        nonutf8_line.extend_from_slice(b" refs/heads/nonutf8-\xFF\xFE\n");
        let mut packed_with_nonutf8 = Vec::with_capacity(packed_before.len() + nonutf8_line.len());
        let mut inserted_nonutf8 = false;
        for line in packed_before.split_inclusive(|&b| b == b'\n') {
            if !inserted_nonutf8
                && !line.starts_with(b"#")
                && !line.starts_with(b"^")
                && line
                    .iter()
                    .position(|&b| b == b' ')
                    .is_some_and(|sp| &line[sp + 1..] > b"refs/heads/nonutf8-\xFF\xFE\n".as_slice())
            {
                packed_with_nonutf8.extend_from_slice(&nonutf8_line);
                inserted_nonutf8 = true;
            }
            packed_with_nonutf8.extend_from_slice(line);
        }
        if !inserted_nonutf8 {
            packed_with_nonutf8.extend_from_slice(&nonutf8_line);
        }
        fs::write(&packed_path, &packed_with_nonutf8).expect("write sorted non-utf8 packed ref");

        // 3. 外部持有 packed-refs.lock 时必须返回 ExternalLock 且绝不删除外部锁
        let ext_packed_lock = handle.common_dir().join("packed-refs.lock");
        fs::write(&ext_packed_lock, b"external-pack").expect("write packed-refs.lock");
        let snap_plock = handle.refresh_snapshot(None).await.expect("refresh plock");
        let plock_err = crate::commands::repo_stash_drop_in_state(
            &app_state,
            StashDropRequest {
                repo_id: snap_plock.repo_id.clone(),
                expected_stash_oid: oids[0].clone(),
                operation_id: "op-r3-std-packed-locked".to_string(),
                expected_state_version: snap_plock.state_version,
                expected_index_version: snap_plock.index_version,
            },
        )
        .await
        .expect_err("external packed-refs.lock must block last-entry drop");
        assert_eq!(plock_err.code, AppErrorCode::ExternalLock);
        assert!(ext_packed_lock.exists(), "external packed-refs.lock MUST remain");
        fs::remove_file(&ext_packed_lock).expect("clean packed-refs.lock");

        // 4. 并发打包新分支后经 `git update-ref --no-deref -d refs/stash <oid>` 删除末条 S1：
        //    refs/stash 彻底移除，全部无关分支、peeled annotated tag 与非 UTF-8 引用完好保留，git fsck 通过！
        let repo_p = repo.path().to_path_buf();
        let env_h = repo.env_state.clone();
        let envs_h = repo.isolated_git_envs();
        let snap_conc = handle.latest_snapshot();
        let drop_conc = stash_drop_with_hooks(
            &handle,
            &token,
            StashDropRequest {
                repo_id: snap_conc.repo_id.clone(),
                expected_stash_oid: oids[0].clone(),
                operation_id: "op-r3-std-packed-concurrent".to_string(),
                expected_state_version: snap_conc.state_version,
                expected_index_version: snap_conc.index_version,
            },
            None,
            StashDropTestHooks {
                before_lock: Some(Box::new(move || {
                    let b = build_isolated_test_git_cmd(
                        &env_h,
                        &repo_p,
                        &["branch", "concurrent-packed-branch"],
                        &envs_h,
                    )
                    .output()
                    .expect("create concurrent branch");
                    assert!(b.status.success());
                    let p = build_isolated_test_git_cmd(
                        &env_h,
                        &repo_p,
                        &["pack-refs", "--all"],
                        &envs_h,
                    )
                    .output()
                    .expect("concurrent pack-refs");
                    assert!(p.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("packed last-entry drop with concurrent branch pack must succeed");
        assert!(drop_conc.stash_dropped);

        let packed_after = fs::read(&packed_path).expect("read packed-refs after");
        let n_nonutf8 = b"refs/heads/nonutf8-\xFF\xFE\n";
        let n_peeled = format!("^{head_oid}");
        assert!(
            packed_after
                .windows(n_nonutf8.len())
                .any(|w| w == n_nonutf8),
            "standard git update-ref MUST preserve non-UTF-8 packed ref bytes"
        );
        assert!(
            packed_after
                .windows(n_peeled.len())
                .any(|w| w == n_peeled.as_bytes()),
            "standard git update-ref MUST preserve peeled annotated tag line"
        );
        assert!(
            !packed_after.windows(10).any(|w| w == b"refs/stash"),
            "refs/stash MUST be removed from packed-refs"
        );

        let all_refs = repo.git_stdout(&["for-each-ref", "--format=%(refname) %(objectname)"]);
        assert!(!all_refs.contains("refs/stash"), "refs/stash MUST be gone");
        assert!(all_refs.contains("refs/heads/main"));
        assert!(all_refs.contains("refs/heads/keep-branch-a"));
        assert!(all_refs.contains("refs/heads/concurrent-packed-branch"));
        assert!(all_refs.contains("refs/tags/v-keep"));
        repo.git_ok(&["fsck", "--no-progress"]);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c05_p0_02_save_post_scan_drift_create_dir_hardlink_and_swap_blocked() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c05-p002", true);
        repo.write_file("item", b"tracked regular file\n");
        repo.git_ok(&["add", "item"]);
        repo.git_ok(&["commit", "-m", "feat: add item"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c05-p002-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 场景 1（报告精确复现）：HEAD 存在普通文件 `item`，Index 暂存删除 `item`，扫描时 `item/` 尚不存在；
        // 在扫描完成后、spawn 之前外部编辑器创建 `item/draft.txt` -> 必须被冻结路径终检拦截！
        repo.git_ok(&["rm", "item"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let token = handle.session_token();
        let repo_dir = repo.path().to_path_buf();
        let err1 = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("扫描后新建 item/draft.txt".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p002-post-scan-dir".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            StashSaveTestHooks {
                before_spawn: Some(Box::new(move || {
                    let dir = repo_dir.join("item");
                    fs::create_dir_all(&dir).expect("create item/");
                    fs::write(dir.join("draft.txt"), b"created after initial scan\n")
                        .expect("write item/draft.txt");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Save MUST reject post-scan creation of item/draft.txt");
        assert_eq!(err1.code, AppErrorCode::RepoConflict);
        assert_eq!(
            repo.read_file("item/draft.txt"),
            b"created after initial scan\n",
            "post-scan created item/draft.txt MUST remain intact"
        );

        // 场景 2：扫描后将已跟踪普通文件替换为硬链接指向外部未跟踪文件 -> 物理 FileIdentity 变化必拦！
        fs::remove_dir_all(repo.path().join("item")).expect("clean item/");
        repo.git_ok(&["checkout", "HEAD", "--", "item"]);
        repo.write_file("tracked.txt", b"normal edit\n");
        repo.write_file("precious_untracked.txt", b"hardlink source data\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let repo_dir2 = repo.path().to_path_buf();
        let err2 = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("扫描后硬链接替换".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p002-post-scan-hardlink".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
            StashSaveTestHooks {
                before_spawn: Some(Box::new(move || {
                    let target = repo_dir2.join("item");
                    fs::remove_file(&target).expect("rm item");
                    fs::hard_link(repo_dir2.join("precious_untracked.txt"), &target)
                        .expect("hard link item -> precious_untracked.txt");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Save MUST reject post-scan hardlink swap on frozen target");
        assert_eq!(err2.code, AppErrorCode::RepoConflict);
        assert_eq!(
            repo.read_file("precious_untracked.txt"),
            b"hardlink source data\n"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c05_p0_07_pop_same_path_a_b_c_mode_change_and_second_parent_check_failure() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c05-p007", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c05-p007-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 同路径 A -> B (Index) -> C (Worktree)：B 是无法由默认恢复保留的独有暂存内容！
        repo.write_file("tracked.txt", b"staged-unique-B\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.write_file("tracked.txt", b"worktree-final-C\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved_abc = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("同路径 A-B-C".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p007-save-abc".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save A-B-C");
        let oid_abc = saved_abc.created_stash_oid.clone().expect("oid abc");

        // 列表与详情必须清晰暴露独有暂存条目 B
        let detail_abc = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: oid_abc.clone(),
                preview_path: None,
                preview_source: None,
            },
        )
        .await
        .expect("detail A-B-C");
        assert!(detail_abc.entry.has_index_changes);
        assert!(
            detail_abc
                .files
                .iter()
                .any(|f| f.repo_path == "tracked.txt" && !f.is_index_only),
            "worktree entry C must appear"
        );
        assert!(
            detail_abc
                .files
                .iter()
                .any(|f| f.repo_path == "tracked.txt" && f.is_index_only),
            "same-path unique staged entry B MUST also be exposed as is_index_only"
        );

        // Pop(restoreIndex=false) 必须拒绝自动删除并保留 Stash 备份！
        let pop_abc_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: saved_abc.snapshot.repo_id.clone(),
                expected_stash_oid: oid_abc.clone(),
                restore_index: false,
                operation_id: "op-r3-p007-pop-abc-blocked".to_string(),
                expected_state_version: saved_abc.snapshot.state_version,
                expected_index_version: saved_abc.snapshot.index_version,
            },
        )
        .await
        .expect_err("Pop(restoreIndex=false) MUST reject A->B->C to prevent losing staged B");
        assert_eq!(pop_abc_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            pop_abc_err.details.as_ref().expect("d")["reason"],
            "stash_has_index_only_changes"
        );
        let list_still = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list still has abc");
        assert_eq!(list_still.stashes.len(), 1);

        // Pop(restoreIndex=true) 成功恢复 Index=B、Worktree=C 并删除备份
        let snap_before_pop_true = handle.latest_snapshot();
        let pop_abc_ok = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_before_pop_true.repo_id.clone(),
                expected_stash_oid: oid_abc,
                restore_index: true,
                operation_id: "op-r3-p007-pop-abc-restore-idx".to_string(),
                expected_state_version: snap_before_pop_true.state_version,
                expected_index_version: snap_before_pop_true.index_version,
            },
        )
        .await
        .expect("Pop(restoreIndex=true) should succeed");
        assert!(pop_abc_ok.stash_dropped);
        assert_eq!(
            repo.git_stdout(&["cat-file", "-p", ":tracked.txt"]),
            "staged-unique-B\n"
        );
        assert_eq!(repo.read_file("tracked.txt"), b"worktree-final-C\n");

        // 2. 同路径文件模式变化（Index 暂存 100755，Worktree 改回 100644）-> Pop(restoreIndex=false) 必须拒删！
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.git_ok(&["update-index", "--chmod=+x", "tracked.txt"]);
        let snap_mode = handle.refresh_snapshot(None).await.expect("refresh mode");
        let saved_mode = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_mode.repo_id.clone(),
                message: Some("模式变化暂存".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p007-save-mode".to_string(),
                expected_state_version: snap_mode.state_version,
                expected_index_version: snap_mode.index_version,
            },
        )
        .await
        .expect("save mode stash");
        let oid_mode = saved_mode.created_stash_oid.clone().expect("oid mode");

        let pop_mode_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: saved_mode.snapshot.repo_id.clone(),
                expected_stash_oid: oid_mode.clone(),
                restore_index: false,
                operation_id: "op-r3-p007-pop-mode-blocked".to_string(),
                expected_state_version: saved_mode.snapshot.state_version,
                expected_index_version: saved_mode.snapshot.index_version,
            },
        )
        .await
        .expect_err("Pop(restoreIndex=false) MUST block mode-only staged difference");
        assert_eq!(pop_mode_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            pop_mode_err.details.as_ref().expect("d")["reason"],
            "stash_has_index_only_changes"
        );

        // 3. W3A-R3-P0-07：第二父对象读取失败时，Pop 无论 restoreIndex=false 还是 true 均必须 fail-closed 保留备份绝不放行自动删除！
        let p2_oid = repo
            .git_stdout(&["rev-parse", &format!("{oid_mode}^2")])
            .trim()
            .to_string();
        let p2_obj_path = handle
            .common_dir()
            .join("objects")
            .join(&p2_oid[..2])
            .join(&p2_oid[2..]);
        assert!(
            p2_obj_path.exists(),
            "second-parent loose object MUST exist at {}",
            p2_obj_path.display()
        );
        let saved_p2_bytes = fs::read(&p2_obj_path).expect("read p2 object");
        fs::remove_file(&p2_obj_path).expect("remove p2 object to simulate inspect failure");

        for (restore_idx, op_id) in [
            (false, "op-r3-p007-inspect-fail-false"),
            (true, "op-r3-p007-inspect-fail-true"),
        ] {
            let snap_fail = handle.latest_snapshot();
            let check_fail_err = crate::commands::repo_stash_pop_in_state(
                &app_state,
                StashPopRequest {
                    repo_id: snap_fail.repo_id.clone(),
                    expected_stash_oid: oid_mode.clone(),
                    restore_index: restore_idx,
                    operation_id: op_id.to_string(),
                    expected_state_version: snap_fail.state_version,
                    expected_index_version: snap_fail.index_version,
                },
            )
            .await
            .expect_err("second-parent inspect failure MUST refuse pop regardless of restore_index");
            assert_eq!(check_fail_err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                check_fail_err.details.as_ref().expect("d")["reason"],
                "stash_index_only_check_failed"
            );
            assert_eq!(
                check_fail_err.details.as_ref().expect("d")["stashPreserved"],
                true
            );
        }

        fs::write(&p2_obj_path, saved_p2_bytes).expect("restore p2 object");
        let list_after_fail = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list after inspect fail");
        assert_eq!(list_after_fail.stashes.len(), 1);
        assert_eq!(list_after_fail.stashes[0].stash_oid, oid_mode);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c05_p1_01_02_save_replace_delete_attribution_and_apply_pop_external_delete_diag() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r3-c05-p101-p102", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c05-p101-p102-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 预先构造同 base 的外部 Stash B
        repo.write_file("tracked.txt", b"external replacement B payload\n");
        let premade_b = repo
            .git_stdout(&["stash", "create", "Replacement B"])
            .trim()
            .to_string();
        repo.git_ok(&["checkout", "HEAD", "--", "tracked.txt"]);

        // 1. W3A-R2-P1-01 屏障 A（净增 1 条替换）：本进程保存 A，after_push 外部删 A 并存入同 base 的 B -> 必须返回 identity_uncertain=true, created_stash_oid=None！
        repo.write_file("tracked.txt", b"my genuine save A\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let token = handle.session_token();
        let rp1 = repo.path().to_path_buf();
        let env1 = repo.env_state.clone();
        let envs1 = repo.isolated_git_envs();
        let b_for_hook = premade_b.clone();
        let replace_resp = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Primary A".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p101-net-plus-one".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            StashSaveTestHooks {
                after_push: Some(Box::new(move || {
                    let d = build_isolated_test_git_cmd(
                        &env1,
                        &rp1,
                        &["stash", "drop", "stash@{0}"],
                        &envs1,
                    )
                    .output()
                    .expect("external drop A");
                    assert!(d.status.success());
                    let s = build_isolated_test_git_cmd(
                        &env1,
                        &rp1,
                        &["stash", "store", "-m", "On main: Primary A", &b_for_hook],
                        &envs1,
                    )
                    .output()
                    .expect("external store B");
                    assert!(s.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("net +1 replacement must succeed with uncertain identity");
        assert!(replace_resp.identity_uncertain);
        assert!(
            replace_resp.created_stash_oid.is_none(),
            "external B MUST NOT be attributed as createdStashOid even with net +1 and same base"
        );

        // 2. W3A-R2-P1-01 屏障 B（净增 0 条）：本进程保存 A 后，after_push 外部立刻删掉 A -> 绝不可误报“没有可贮藏变更”！
        repo.write_file("tracked.txt", b"deleted right after save\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let rp2 = repo.path().to_path_buf();
        let env2 = repo.env_state.clone();
        let envs2 = repo.isolated_git_envs();
        let net_zero_resp = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("Soon Deleted".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p101-net-zero".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
            StashSaveTestHooks {
                after_push: Some(Box::new(move || {
                    let d = build_isolated_test_git_cmd(
                        &env2,
                        &rp2,
                        &["stash", "drop", "stash@{0}"],
                        &envs2,
                    )
                    .output()
                    .expect("external drop just-saved A");
                    assert!(d.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("net 0 after genuine stash push must return identity_uncertain instead of InvalidInput");
        assert!(net_zero_resp.identity_uncertain);
        assert!(net_zero_resp.created_stash_oid.is_none());

        // 3. W3A-R2-P1-02：Apply 后外部删除原 Stash -> 实测 stash_preserved=false，诊断文案绝不宣称“已保留”！
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh 3");
        let rp3 = repo.path().to_path_buf();
        let env3 = repo.env_state.clone();
        let envs3 = repo.isolated_git_envs();
        let apply_ext_del = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap3.repo_id.clone(),
                expected_stash_oid: premade_b.clone(),
                restore_index: false,
                operation_id: "op-r3-p102-apply-ext-del".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
            None,
            StashApplyPopTestHooks {
                after_apply_before_probe: Some(Box::new(move || {
                    let d = build_isolated_test_git_cmd(
                        &env3,
                        &rp3,
                        &["stash", "drop", "stash@{0}"],
                        &envs3,
                    )
                    .output()
                    .expect("external drop after apply");
                    assert!(d.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("apply followed by external drop");
        assert!(!apply_ext_del.stash_preserved);
        assert!(!apply_ext_del.preservation_uncertain);
        let diag_text = apply_ext_del.diagnostic_output.unwrap_or_default();
        assert!(
            !diag_text.contains("原备份已保留") && !diag_text.contains("原 Stash 备份已保留"),
            "diagnostic MUST NOT claim preserved when stash_preserved == false: {diag_text}"
        );
        assert!(diag_text.contains("已不在列表中"));

        // 3b. W3A-R2-P1-02：Pop 应用后外部提前删除原 Stash -> stash_preserved=false、drop_status=Uncertain 且诊断不自相矛盾！
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.git_ok(&["stash", "store", "-m", "Pop External Delete Target", &premade_b]);
        let snap_pop_ext = handle.refresh_snapshot(None).await.expect("refresh pop ext");
        let rp_pop = repo.path().to_path_buf();
        let env_pop = repo.env_state.clone();
        let envs_pop = repo.isolated_git_envs();
        let pop_ext_del = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_pop_ext.repo_id.clone(),
                expected_stash_oid: premade_b.clone(),
                restore_index: false,
                operation_id: "op-r3-p102-pop-ext-del".to_string(),
                expected_state_version: snap_pop_ext.state_version,
                expected_index_version: snap_pop_ext.index_version,
            },
            None,
            StashApplyPopTestHooks {
                after_apply_before_probe: Some(Box::new(move || {
                    let d = build_isolated_test_git_cmd(
                        &env_pop,
                        &rp_pop,
                        &["stash", "drop", "stash@{0}"],
                        &envs_pop,
                    )
                    .output()
                    .expect("external drop after pop apply");
                    assert!(d.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("pop followed by external drop");
        assert!(!pop_ext_del.stash_dropped);
        assert!(!pop_ext_del.stash_preserved);
        assert_eq!(pop_ext_del.drop_status, StashDropStatus::Uncertain);
        let pop_diag = pop_ext_del.diagnostic_output.unwrap_or_default();
        assert!(
            !pop_diag.contains("原备份已保留") && !pop_diag.contains("原 Stash 备份已保留"),
            "pop diagnostic MUST NOT claim preserved when externally deleted: {pop_diag}"
        );
        assert!(pop_diag.contains("已不在列表中"));

        // 4. W3A-R2-P1-02：重复 OID 的 Apply 与 Pop 反例均必须拒绝并返回 RepoConflict
        //    （git stash store 连续存同 OID 会因 old==new 抑制写 reflog，因此在两次之间夹入不同 mid_oid 形成真实重复 reflog）
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.write_file("tracked.txt", b"middle distinct stash payload\n");
        let mid_oid = repo
            .git_stdout(&["stash", "create", "Middle Distinct"])
            .trim()
            .to_string();
        repo.git_ok(&["checkout", "HEAD", "--", "tracked.txt"]);
        repo.git_ok(&["stash", "store", "-m", "Dup 1", &premade_b]);
        repo.git_ok(&["stash", "store", "-m", "Mid", &mid_oid]);
        repo.git_ok(&["stash", "store", "-m", "Dup 2", &premade_b]);
        let snap_dup = handle.refresh_snapshot(None).await.expect("refresh dup");
        let dup_apply_err = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_dup.repo_id.clone(),
                expected_stash_oid: premade_b.clone(),
                restore_index: false,
                operation_id: "op-r3-p102-dup-apply".to_string(),
                expected_state_version: snap_dup.state_version,
                expected_index_version: snap_dup.index_version,
            },
        )
        .await
        .expect_err("duplicate OID Apply must reject");
        assert_eq!(dup_apply_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            dup_apply_err.details.as_ref().expect("dup apply details")["reason"],
            "ambiguous_duplicate_stash_oid"
        );

        let snap_dup2 = handle.latest_snapshot();
        let dup_pop_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_dup2.repo_id.clone(),
                expected_stash_oid: premade_b,
                restore_index: false,
                operation_id: "op-r3-p102-dup-pop".to_string(),
                expected_state_version: snap_dup2.state_version,
                expected_index_version: snap_dup2.index_version,
            },
        )
        .await
        .expect_err("duplicate OID Pop must reject");
        assert_eq!(dup_pop_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            dup_pop_err.details.as_ref().expect("dup pop details")["reason"],
            "ambiguous_duplicate_stash_oid"
        );

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r3_c05_p1_03_04_05_06_diff_special_paths_utf8_limits_corrupt_filename_and_real_rescan_fail() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. W3A-R2-P1-03：含 `" b/"`、空格、换行与非 UTF-8 路径的目录转换二进制区块绝不污染单文件 Diff！
        let synthetic_diff = concat!(
            "diff --git a/item b/item\n",
            "deleted file mode 100644\n",
            "index 1111111..0000000\n",
            "--- a/item\n",
            "+++ /dev/null\n",
            "@@ -1 +0,0 @@\n",
            "-clean text file\n",
            "diff --git a/item/x b/item b/item/x b/item\n",
            "new file mode 100644\n",
            "index 0000000..2222222\n",
            "Binary files /dev/null and b/item/x b/item differ\n",
            "diff --git \"a/item/nl\\n b/item\" \"b/item/nl\\n b/item\"\n",
            "new file mode 100644\n",
            "index 0000000..3333333\n",
            "Binary files /dev/null and \"b/item/nl\\n b/item\" differ\n",
            "diff --git \"a/item/\\377 b/item\" \"b/item/\\377 b/item\"\n",
            "new file mode 100644\n",
            "index 0000000..4444444\n",
            "Binary files /dev/null and \"b/item/\\377 b/item\" differ\n"
        );
        let (filtered, is_bin) = extract_exact_target_diff_sections(
            synthetic_diff.as_bytes(),
            b"item",
            None,
            Some("1111111000000000000000000000000000000000"),
            None,
            false,
            Some("100644"),
            None,
            false,
        )
        .expect("matching deleted section for item must succeed");
        assert!(!is_bin, "tricky sibling binary paths MUST NOT pollute 'item'");
        let filtered_str = String::from_utf8_lossy(&filtered);
        assert!(filtered_str.contains("-clean text file"));
        assert!(!filtered_str.contains("item/x"));
        assert!(!filtered_str.contains("Binary files"));

        // 2. 真实仓库测试：目录转换 `item` -> `item/x b/item`（二进制）+ UTF-8 非法字节膨胀 > 512 KiB + 恰好 3,000 行等值边界
        let repo = TempGitRepo::new("turret-m12-r3-c05-diff-utf8", true);
        repo.write_file("item", b"plain text item line\n");
        repo.write_file("corrupt.txt", b"line 1\n");
        repo.git_ok(&["add", "item", "corrupt.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add item and corrupt.txt"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r3-c05-diff-utf8-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.git_ok(&["rm", "item"]);
        repo.write_file("item/x b/item", b"\x00\x01\x02binary-sneaky\x00");
        repo.git_ok(&["add", "item/x b/item"]);

        // 构造原始字节 ~220 KiB（< 512 KiB）但全部为非 UTF-8 0xFF 字节的文件：
        // `from_utf8_lossy` 每个 0xFF 膨胀为 3 字节 U+FFFD，最终 UTF-8 约 660 KiB > 512 KiB，必须触发截断且返回 <= 512 KiB！
        let mut invalid_utf8_rows = Vec::with_capacity(230_000);
        for _ in 0..2_200 {
            invalid_utf8_rows.extend_from_slice(&[0xFFu8; 100]);
            invalid_utf8_rows.push(b'\n');
        }
        repo.write_file("invalid_utf8_expand.txt", &invalid_utf8_rows);

        // 构造 diff 总行数恰好为 3,000 行（6 行 unified diff header + 2994 行正文 = 恰好 3,000 行）
        let mut exact_3000 = String::new();
        for i in 0..2_994 {
            exact_3000.push_str(&format!("E{i}\n"));
        }
        repo.write_file("exact_3000_lines.txt", exact_3000.as_bytes());

        // 构造基准文件以实测精确 header 字节数，再精准校准恰好 512 KiB（不截断）与 512 KiB + 1（截断）
        let mut probe_512 = String::with_capacity(521_000);
        for _ in 0..1_000 {
            probe_512.push_str(&"a".repeat(520));
            probe_512.push('\n');
        }
        repo.write_file("exact_512kib.txt", probe_512.as_bytes());

        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Diff 边界回归".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-r3-p103-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save diff edge stash");
        let diff_oid = saved.created_stash_oid.clone().expect("diff oid");

        let prev_item = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: diff_oid.clone(),
                preview_path: Some("item".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail item")
        .preview
        .expect("preview item");
        assert!(!prev_item.is_binary, "real repo item/x b/item must not pollute item");
        assert!(prev_item.diff_text.contains("-plain text item line"));

        let prev_utf8 = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: diff_oid.clone(),
                preview_path: Some("invalid_utf8_expand.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail invalid_utf8_expand")
        .preview
        .expect("preview invalid_utf8_expand");
        assert!(
            prev_utf8.truncated && prev_utf8.truncated_reasons.contains(&DiffTruncatedReason::MaxBytes),
            "invalid UTF-8 expansion exceeding 512 KiB MUST trigger MaxBytes truncation"
        );
        assert!(
            prev_utf8.diff_text.len() <= crate::thresholds::MAX_DIFF_BYTES,
            "returned UTF-8 diff_text len {} MUST NOT exceed 512 KiB",
            prev_utf8.diff_text.len()
        );

        let prev_3000 = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: diff_oid.clone(),
                preview_path: Some("exact_3000_lines.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail exact_3000")
        .preview
        .expect("preview exact_3000");
        assert_eq!(prev_3000.total_lines, 3_000);
        assert!(
            !prev_3000.truncated,
            "exact 3,000 lines MUST NOT trigger truncation"
        );

        // 精确 512 KiB 等值边界（MAX_DIFF_BYTES 不截断，MAX_DIFF_BYTES + 1 触发 MaxBytes）
        let prev_probe_512 = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: diff_oid,
                preview_path: Some("exact_512kib.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail probe 512")
        .preview
        .expect("preview probe 512");
        assert!(!prev_probe_512.truncated);
        let missing_bytes = crate::thresholds::MAX_DIFF_BYTES
            .checked_sub(prev_probe_512.diff_text.len())
            .expect("probe 512 must be below MAX_DIFF_BYTES");
        // 将缺口均匀分散到前 10 行，保持总行数 1000 行且单行远低于 2,000 字符上限
        let build_calibrated = |extra_total: usize| {
            let mut s = String::with_capacity(525_000);
            let base = extra_total / 10;
            let rem = extra_total % 10;
            for line_idx in 0..1_000 {
                let extra = if line_idx < 10 {
                    base + usize::from(line_idx < rem)
                } else {
                    0
                };
                s.push_str(&"a".repeat(520 + extra));
                s.push('\n');
            }
            s
        };
        repo.write_file("exact_512kib.txt", build_calibrated(missing_bytes).as_bytes());
        repo.write_file(
            "over1_512kib.txt",
            build_calibrated(missing_bytes + 1).as_bytes(),
        );
        let snap_512 = handle.refresh_snapshot(None).await.expect("refresh 512");
        let saved_512 = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_512.repo_id.clone(),
                message: Some("Exact 512KiB Boundary".to_string()),
                include_untracked: true,
                keep_index: false,
                operation_id: "op-r3-p104-exact-512kib".to_string(),
                expected_state_version: snap_512.state_version,
                expected_index_version: snap_512.index_version,
            },
        )
        .await
        .expect("save 512kib boundary");
        let oid_512 = saved_512.created_stash_oid.expect("oid 512");
        let prev_exact_512 = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: oid_512.clone(),
                preview_path: Some("exact_512kib.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail exact 512kib")
        .preview
        .expect("preview exact 512kib");
        assert_eq!(prev_exact_512.diff_text.len(), crate::thresholds::MAX_DIFF_BYTES);
        assert!(
            !prev_exact_512.truncated,
            "exact 512 KiB (MAX_DIFF_BYTES) MUST NOT trigger truncation"
        );
        let prev_over_512 = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: oid_512,
                preview_path: Some("over1_512kib.txt".to_string()),
                preview_source: None,
            },
        )
        .await
        .expect("detail over 512kib")
        .preview
        .expect("preview over 512kib");
        assert!(prev_over_512.truncated);
        assert!(prev_over_512
            .truncated_reasons
            .contains(&DiffTruncatedReason::MaxBytes));
        assert!(prev_over_512.diff_text.len() <= crate::thresholds::MAX_DIFF_BYTES);

        // 3. W3A-R2-P1-04：有界 stdout 限流器不得将非零退出失败伪装成 success=true
        let runner = ProcessRunner::new(repo.env_state.clone())
            .with_extra_envs(repo.isolated_git_envs());
        let bad_cmd = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["rev-parse", "--verify", "nonexistent-ref-for-limit-test"],
            &repo.isolated_git_envs(),
        );
        let bounded_fail = runner
            .run_command_with_stdout_limit(bad_cmd, None, Some(Duration::from_secs(5)), 16)
            .await
            .expect("bounded fail command");
        assert!(!bounded_fail.output.success);
        assert!(!bounded_fail.controlled_truncation);
        assert!(bounded_fail.output.status_code.is_some_and(|c| c != 0));

        // 4. W3A-R2-P1-05：普通冲突文件名为 `corrupt.txt` 时，Stash Apply 冲突绝不可被误判为致命错误！
        repo.write_file("corrupt.txt", b"stash side line\n");
        let snap_corrupt = handle.refresh_snapshot(None).await.expect("refresh corrupt");
        let saved_corrupt = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap_corrupt.repo_id.clone(),
                message: Some("corrupt filename conflict".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p105-save-corrupt".to_string(),
                expected_state_version: snap_corrupt.state_version,
                expected_index_version: snap_corrupt.index_version,
            },
        )
        .await
        .expect("save corrupt.txt stash");
        let corrupt_oid = saved_corrupt.created_stash_oid.expect("corrupt oid");

        repo.write_file("corrupt.txt", b"committed conflicting line\n");
        repo.git_ok(&["add", "corrupt.txt"]);
        repo.git_ok(&["commit", "-m", "feat: conflict on corrupt.txt"]);
        let snap_c = handle.refresh_snapshot(None).await.expect("refresh c");
        let apply_corrupt_conflict = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_c.repo_id.clone(),
                expected_stash_oid: corrupt_oid,
                restore_index: false,
                operation_id: "op-r3-p105-apply-corrupt".to_string(),
                expected_state_version: snap_c.state_version,
                expected_index_version: snap_c.index_version,
            },
        )
        .await
        .expect("conflict on 'corrupt.txt' MUST return structured conflict Ok, NOT fatal Err");
        assert!(apply_corrupt_conflict.has_conflicts);
        assert!(apply_corrupt_conflict.stash_preserved);
        repo.git_ok(&["reset", "--hard", "HEAD"]);

        // 5. W3A-R2-P1-06：真实写入路径中注入强制重扫失败 -> 验证真实经过 post_publish 保留 writeSucceeded & createdStashOid！
        repo.write_file("tracked.txt", b"real post-rescan failure payload\n");
        let snap_rescan = handle.refresh_snapshot(None).await.expect("refresh rescan");
        let token = handle.session_token();
        let repo_root_to_move = repo.path().to_path_buf();
        let moved_backup = repo.path().with_file_name("repo-moved-for-rescan-fail");
        let moved_backup_hook = moved_backup.clone();
        let rescan_err = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap_rescan.repo_id.clone(),
                message: Some("真实重扫失败保留结论".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r3-p106-real-rescan-fail".to_string(),
                expected_state_version: snap_rescan.state_version,
                expected_index_version: snap_rescan.index_version,
            },
            None,
            StashSaveTestHooks {
                post_rescan: Some(Box::new(move || {
                    // 在重扫后、发布前移走仓库目录，确定性触发 `execute_write_core` 真实重扫身份失败路径！
                    fs::rename(&repo_root_to_move, &moved_backup_hook)
                        .expect("move repo to trigger real rescan failure");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("real post-write rescan failure must return enriched error");
        // 立刻恢复目录路径
        fs::rename(&moved_backup, repo.path()).expect("restore repo path");

        let r_details = rescan_err.details.as_ref().expect("enriched rescan details");
        assert_eq!(r_details["writeSucceeded"], true);
        assert_eq!(r_details["refreshFailed"], true);
        assert_eq!(r_details["needsRecovery"], true);
        assert_eq!(r_details["completedAction"], "stash_save");
        assert!(
            r_details["knownOutcome"]["createdStashOid"]
                .as_str()
                .is_some_and(|s| s.len() == 40),
            "knownOutcome MUST retain real createdStashOid from live git stash push"
        );
        assert!(handle.needs_recovery());

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p0_07_pop_restore_index_verifies_index_content_and_mode_before_drop() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p007-verify", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p007-verify-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1. 构造 A->B->C 独有暂存 Stash，Pop(restoreIndex=true) 在 after_apply_before_probe 篡改 Index 内容 -> 必须拦截 Drop 并返回结构化 drop_error
        repo.write_file("tracked.txt", b"staged-unique-B\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.write_file("tracked.txt", b"worktree-final-C\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved_abc = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("P0-07 内容篡改验证".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p007-save-abc".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save A-B-C");
        let oid_abc = saved_abc.created_stash_oid.expect("oid abc");

        let token = handle.session_token();
        let rp1 = repo.path().to_path_buf();
        let env1 = repo.env_state.clone();
        let envs1 = repo.isolated_git_envs();
        let snap_pop1 = handle.latest_snapshot();
        let pop_content_tampered = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_pop1.repo_id.clone(),
                expected_stash_oid: oid_abc.clone(),
                restore_index: true,
                operation_id: "op-r4-p007-pop-tampered-content".to_string(),
                expected_state_version: snap_pop1.state_version,
                expected_index_version: snap_pop1.index_version,
            },
            None,
            StashApplyPopTestHooks {
                after_apply_before_probe: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env1,
                        &rp1,
                        &["reset", "--", "tracked.txt"],
                        &envs1,
                    )
                    .output()
                    .expect("tamper index content back to HEAD");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("pop must skip drop and return structured drop_error when index content mismatches");
        assert!(!pop_content_tampered.stash_dropped);
        assert!(pop_content_tampered.stash_preserved);
        assert_eq!(pop_content_tampered.drop_status, StashDropStatus::Preserved);
        let de1 = pop_content_tampered
            .drop_error
            .as_ref()
            .expect("tampered index content must populate drop_error");
        assert_eq!(de1.code, AppErrorCode::RepoConflict);
        assert_eq!(
            de1.details.as_ref().expect("drop_error details")["reason"],
            "stash_pop_index_restore_verification_failed"
        );
        let list_1 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list 1");
        assert_eq!(list_1.stashes.len(), 1);
        assert_eq!(list_1.stashes[0].stash_oid, oid_abc);

        // 2. 构造权限模式独有暂存（Index=100755, Worktree=100644），在 after_apply_before_probe 篡改回 100644 -> 同样拦截 Drop 并保留备份！
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.git_ok(&["stash", "clear"]);
        repo.git_ok(&["update-index", "--chmod=+x", "tracked.txt"]);
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let saved_mode = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("P0-07 权限篡改验证".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p007-save-mode".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("save mode stash");
        let oid_mode = saved_mode.created_stash_oid.expect("oid mode");

        let rp2 = repo.path().to_path_buf();
        let env2 = repo.env_state.clone();
        let envs2 = repo.isolated_git_envs();
        let snap_pop2 = handle.latest_snapshot();
        let pop_mode_tampered = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_pop2.repo_id.clone(),
                expected_stash_oid: oid_mode.clone(),
                restore_index: true,
                operation_id: "op-r4-p007-pop-tampered-mode".to_string(),
                expected_state_version: snap_pop2.state_version,
                expected_index_version: snap_pop2.index_version,
            },
            None,
            StashApplyPopTestHooks {
                after_apply_before_probe: Some(Box::new(move || {
                    let out = build_isolated_test_git_cmd(
                        &env2,
                        &rp2,
                        &["update-index", "--chmod=-x", "tracked.txt"],
                        &envs2,
                    )
                    .output()
                    .expect("tamper index mode back to 100644");
                    assert!(out.status.success());
                })),
                ..Default::default()
            },
        )
        .await
        .expect("pop must skip drop and return structured drop_error when index mode mismatches");
        assert!(!pop_mode_tampered.stash_dropped);
        assert!(pop_mode_tampered.stash_preserved);
        assert_eq!(pop_mode_tampered.drop_status, StashDropStatus::Preserved);
        let de2 = pop_mode_tampered
            .drop_error
            .as_ref()
            .expect("tampered index mode must populate drop_error");
        assert_eq!(de2.code, AppErrorCode::RepoConflict);
        assert_eq!(
            de2.details.as_ref().expect("drop_error details")["reason"],
            "stash_pop_index_restore_verification_failed"
        );
        let list_2 = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list 2");
        assert_eq!(list_2.stashes.len(), 1);
        assert_eq!(list_2.stashes[0].stash_oid, oid_mode);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p0_11_apply_and_pop_protect_ignored_files_pre_scan_and_post_scan() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p011-ignored", true);
        repo.write_file(".gitignore", b"local_ignored.log\n");
        repo.git_ok(&["add", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "feat: ignore local_ignored.log"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p011-ignored-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 通过 `git add -f` 将与 `.gitignore` 同名的文件放入 Stash，再回到干净工作区
        repo.write_file("local_ignored.log", b"stash forced ignored payload\n");
        repo.git_ok(&["add", "-f", "local_ignored.log"]);
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("含被忽略路径 Stash".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p011-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save stash with ignored path");
        let stash_oid = saved.created_stash_oid.expect("stash oid");
        assert!(!repo.path().join("local_ignored.log").exists());

        // 1. 写前已存在本地被忽略文件：Apply 与 Pop 均必须写前拒绝，ignored 文件字节零改动且原 Stash 完好
        repo.write_file("local_ignored.log", b"precious local ignored bytes\n");
        let snap_pre = handle.refresh_snapshot(None).await.expect("refresh pre");

        let apply_err = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap_pre.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r4-p011-apply-pre-ignored".to_string(),
                expected_state_version: snap_pre.state_version,
                expected_index_version: snap_pre.index_version,
            },
        )
        .await
        .expect_err("Apply MUST reject overwriting pre-existing ignored file");
        assert_eq!(apply_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            apply_err.details.as_ref().expect("d")["reason"],
            "stash_apply_would_overwrite_untracked_or_ignored"
        );
        assert_eq!(
            repo.read_file("local_ignored.log"),
            b"precious local ignored bytes\n"
        );

        let snap_pop_pre = handle.latest_snapshot();
        let pop_err = crate::commands::repo_stash_pop_in_state(
            &app_state,
            StashPopRequest {
                repo_id: snap_pop_pre.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r4-p011-pop-pre-ignored".to_string(),
                expected_state_version: snap_pop_pre.state_version,
                expected_index_version: snap_pop_pre.index_version,
            },
        )
        .await
        .expect_err("Pop MUST reject overwriting pre-existing ignored file");
        assert_eq!(pop_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            pop_err.details.as_ref().expect("d")["reason"],
            "stash_apply_would_overwrite_untracked_or_ignored"
        );
        assert_eq!(
            repo.read_file("local_ignored.log"),
            b"precious local ignored bytes\n"
        );

        // 2. 扫描完成后、spawn 前新增本地 ignored 文件 -> 零 `.await` 冻结守卫拦截且 ignored 文件字节零改动！
        fs::remove_file(repo.path().join("local_ignored.log")).expect("remove local_ignored.log");
        let snap_post = handle.refresh_snapshot(None).await.expect("refresh post");
        let token = handle.session_token();
        let repo_root = repo.path().to_path_buf();
        let drift_err = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap_post.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r4-p011-apply-post-scan-ignored".to_string(),
                expected_state_version: snap_post.state_version,
                expected_index_version: snap_post.index_version,
            },
            None,
            StashApplyPopTestHooks {
                before_spawn: Some(Box::new(move || {
                    fs::write(
                        repo_root.join("local_ignored.log"),
                        b"post-scan ignored bytes\n",
                    )
                    .expect("create ignored file after scan");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("Apply MUST reject post-scan creation of ignored file before spawn");
        assert_eq!(drift_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            drift_err.details.as_ref().expect("d")["reason"],
            "protected_worktree_path_drifted_before_spawn"
        );
        assert_eq!(
            repo.read_file("local_ignored.log"),
            b"post-scan ignored bytes\n"
        );

        let list_still = crate::commands::repo_list_stashes_in_state(
            &app_state,
            StashListRequest {
                repo_id: snap1.repo_id.clone(),
            },
        )
        .await
        .expect("list still");
        assert_eq!(list_still.stashes.len(), 1);
        assert_eq!(list_still.stashes[0].stash_oid, stash_oid);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_02_bounded_stdout_never_masks_nonzero_or_signal_exit_after_limit() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p102-bounded", true);
        let runner = ProcessRunner::new(repo.env_state.clone())
            .with_extra_envs(repo.isolated_git_envs());

        if platform::current_platform() != PlatformTarget::Windows {
            // 1. 输出超限后自然非零退出（exit 7）绝不可被 `controlled_truncation` 掩盖
            let mut cmd_nz = std::process::Command::new("sh");
            cmd_nz
                .args(["-c", "printf '%0128d\\n' 0; exit 7"])
                .current_dir(repo.path());
            let res_nz = runner
                .run_command_with_stdout_limit(cmd_nz, None, Some(Duration::from_secs(5)), 16)
                .await
                .expect("run over-limit nonzero exit");
            assert!(!res_nz.output.success);
            assert!(res_nz.stdout_limit_reached);
            assert!(
                !res_nz.controlled_truncation,
                "natural non-zero exit after stdout limit MUST NOT be marked controlled_truncation"
            );
            assert_eq!(
                res_nz.first_observed_exit,
                FirstObservedExit::NaturalNonZeroExit(7)
            );
            assert_eq!(res_nz.output.status_code, Some(7));

            // 2. 输出超限后子进程自行信号异常退出（kill -9 $$）绝不可被 `controlled_truncation` 掩盖
            let mut cmd_sig = std::process::Command::new("sh");
            cmd_sig
                .args(["-c", "printf '%0128d\\n' 0; kill -9 $$"])
                .current_dir(repo.path());
            let res_sig = runner
                .run_command_with_stdout_limit(cmd_sig, None, Some(Duration::from_secs(5)), 16)
                .await
                .expect("run over-limit signal exit");
            assert!(!res_sig.output.success);
            assert!(res_sig.stdout_limit_reached);
            assert!(
                !res_sig.controlled_truncation,
                "signal abnormal exit after stdout limit MUST NOT be marked controlled_truncation"
            );
            assert_eq!(
                res_sig.first_observed_exit,
                FirstObservedExit::NaturalAbnormalOrSignalExit
            );
            assert!(res_sig.output.status_code.is_none());
        } else {
            let cmd_win = build_isolated_test_git_cmd(
                &repo.env_state,
                repo.path(),
                &[
                    "-c",
                    "alias.overfail=!sh -c 'printf \"%0128d\\n\" 0; exit 7'",
                    "overfail",
                ],
                &repo.isolated_git_envs(),
            );
            let res_win = runner
                .run_command_with_stdout_limit(cmd_win, None, Some(Duration::from_secs(5)), 16)
                .await
                .expect("run over-limit nonzero on windows");
            assert!(!res_win.output.success);
            assert!(res_win.stdout_limit_reached);
            assert!(!res_win.controlled_truncation);
            assert!(res_win.first_observed_exit.is_natural_failure());
        }
    });
}

#[test]
fn r4_c05_p1_03_conflict_filename_with_lock_keywords_not_misclassified_as_external_lock() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p103-lockname", true);
        let tricky_name = "could not lock index.lock";
        repo.write_file(tricky_name, b"base line\n");
        repo.git_ok(&["add", tricky_name]);
        repo.git_ok(&["commit", "-m", "feat: add file named could not lock index.lock"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p103-lockname-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.write_file(tricky_name, b"stash side edit\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("锁关键词文件名冲突测试".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p103-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save tricky filename stash");
        let stash_oid = saved.created_stash_oid.expect("stash oid");

        repo.write_file(tricky_name, b"main conflicting edit\n");
        repo.git_ok(&["add", tricky_name]);
        repo.git_ok(&["commit", "-m", "feat: diverge on tricky filename"]);
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");

        let apply_resp = crate::commands::repo_stash_apply_in_state(
            &app_state,
            StashApplyRequest {
                repo_id: snap2.repo_id.clone(),
                expected_stash_oid: stash_oid,
                restore_index: false,
                operation_id: "op-r4-p103-apply".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("conflict on 'could not lock index.lock' MUST NOT be misclassified as ExternalLock");
        assert!(apply_resp.has_conflicts);
        assert!(apply_resp.stash_preserved);
        assert!(apply_resp.drop_error.is_none());
        assert!(apply_resp
            .snapshot
            .conflicted_paths
            .contains(&tricky_name.to_string()));

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_04_apply_probe_failure_authority_conflict_and_save_summary_read_failure() {
    use std::io::Write;
    use std::process::Stdio;

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p104-probe", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p104-probe-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.write_file("tracked.txt", b"clean stash payload\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("P1-04 探针失败测试".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p104-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save");
        let stash_oid = saved.created_stash_oid.expect("oid");
        let blob_a = repo
            .git_stdout(&["rev-parse", "HEAD:tracked.txt"])
            .trim()
            .to_string();
        let blob_b = repo
            .git_stdout(&["rev-parse", "HEAD:README.md"])
            .trim()
            .to_string();

        // 1. Apply 独立探针失败但随后真实权威重扫包含未合并冲突 -> 最终 has_conflicts == true 且保留探针失败诊断！
        let token = handle.session_token();
        let rp = repo.path().to_path_buf();
        let env_h = repo.env_state.clone();
        let envs_h = repo.isolated_git_envs();
        let blob_a_h = blob_a.clone();
        let blob_b_h = blob_b.clone();
        let snap_apply = handle.latest_snapshot();
        let apply_resp = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap_apply.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                restore_index: false,
                operation_id: "op-r4-p104-apply-probe-fail-auth-conflict".to_string(),
                expected_state_version: snap_apply.state_version,
                expected_index_version: snap_apply.index_version,
            },
            None,
            StashApplyPopTestHooks {
                after_apply_before_probe: Some(Box::new(move || {
                    let mut cmd = build_isolated_test_git_cmd(
                        &env_h,
                        &rp,
                        &["update-index", "--index-info"],
                        &envs_h,
                    );
                    cmd.stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                    let mut child = cmd.spawn().expect("spawn update-index");
                    let payload = format!(
                        "0 0000000000000000000000000000000000000000\ttracked.txt\n100644 {blob_a_h} 1\ttracked.txt\n100644 {blob_b_h} 2\ttracked.txt\n100644 {blob_a_h} 3\ttracked.txt\n"
                    );
                    child
                        .stdin
                        .take()
                        .expect("stdin")
                        .write_all(payload.as_bytes())
                        .expect("write index-info");
                    let out = child.wait_with_output().expect("wait update-index");
                    assert!(
                        out.status.success(),
                        "update-index failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                })),
                inject_post_probe_error: Some("模拟独立状态探针 I/O 故障".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("apply with probe error and authoritative rescan conflict must return Ok");
        assert!(
            apply_resp.has_conflicts,
            "authoritative rescan conflict MUST set has_conflicts = true even when post probe failed"
        );
        assert!(apply_resp.snapshot.conflict_count > 0);
        let diag = apply_resp.diagnostic_output.unwrap_or_default();
        assert!(
            diag.contains("模拟独立状态探针 I/O 故障"),
            "diagnostic MUST preserve independent probe failure: {diag}"
        );

        // 1b. Apply 独立探针失败且权威重扫也失败 -> writeOutcomeStatus = "outcome_unknown" 且 knownOutcome.hasConflicts = null！
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        let snap_unk = handle.refresh_snapshot(None).await.expect("refresh unk");
        let rp_move = repo.path().to_path_buf();
        let moved_bak = repo.path().with_file_name("repo-moved-r4-p104-unknown");
        let moved_bak_h = moved_bak.clone();
        let unk_err = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap_unk.repo_id.clone(),
                expected_stash_oid: stash_oid,
                restore_index: false,
                operation_id: "op-r4-p104-apply-both-fail".to_string(),
                expected_state_version: snap_unk.state_version,
                expected_index_version: snap_unk.index_version,
            },
            None,
            StashApplyPopTestHooks {
                inject_post_probe_error: Some("探针断连错误".to_string()),
                post_rescan: Some(Box::new(move || {
                    fs::rename(&rp_move, &moved_bak_h).expect("move repo to fail rescan");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("probe failure + rescan failure must return outcome_unknown error");
        fs::rename(&moved_bak, repo.path()).expect("restore repo path");
        let ud = unk_err.details.as_ref().expect("unknown details");
        assert_eq!(ud["writeOutcomeStatus"], "outcome_unknown");
        assert!(ud["knownOutcome"]["hasConflicts"].is_null());
        assert_eq!(ud["knownOutcome"]["conflictState"], "unknown");
        assert!(ud["postProbeError"]
            .as_str()
            .is_some_and(|s| s.contains("探针断连错误")));

        // 2. Save 单条摘要读取失败绝不静默吞错：保留 created_stash_oid 并向 diagnostic_output 追加错误说明
        let repo2 = TempGitRepo::new("turret-m12-r4-c05-p104-save-sum", true);
        let d0_2 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p104-save-sum-d0");
        let app_state2 = d0_2.create_app_state(repo2.isolated_git_envs());
        let (handle2, _) = app_state2
            .repo_manager
            .open_repo_handle(repo2.path(), None)
            .await
            .expect("open repo2");
        repo2.write_file("tracked.txt", b"save summary failure payload\n");
        let snap_s2 = handle2.refresh_snapshot(None).await.expect("refresh s2");
        let token2 = handle2.session_token();
        let common_dir2 = handle2.common_dir().to_path_buf();
        type DisplacedObjectSlot = Arc<StdMutex<Option<(PathBuf, Vec<u8>)>>>;
        let displaced_obj: DisplacedObjectSlot = Arc::new(StdMutex::new(None));
        let displaced_ref = Arc::clone(&displaced_obj);

        let save_resp = stash_save_with_hooks(
            &handle2,
            &token2,
            StashSaveRequest {
                repo_id: snap_s2.repo_id.clone(),
                message: Some("摘要失败不吞错".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p104-save-summary-fail".to_string(),
                expected_state_version: snap_s2.state_version,
                expected_index_version: snap_s2.index_version,
            },
            None,
            StashSaveTestHooks {
                before_summary_read: Some(Box::new(move || {
                    let oid_txt = fs::read_to_string(common_dir2.join("refs").join("stash"))
                        .expect("read created refs/stash")
                        .trim()
                        .to_string();
                    let obj_path = common_dir2
                        .join("objects")
                        .join(&oid_txt[..2])
                        .join(&oid_txt[2..]);
                    assert!(obj_path.exists(), "created stash loose object must exist");
                    let saved_bytes = fs::read(&obj_path).expect("read loose stash object");
                    fs::remove_file(&obj_path).expect("temporarily remove stash object");
                    *displaced_ref.lock().expect("lock") = Some((obj_path, saved_bytes));
                })),
                ..Default::default()
            },
        )
        .await
        .expect("save must still succeed with created_stash_oid and diagnostic when summary read fails");

        if let Some((orig_p, saved_bytes)) = displaced_obj.lock().expect("lock").take() {
            fs::write(orig_p, saved_bytes).expect("restore displaced stash object");
        }
        assert!(save_resp
            .created_stash_oid
            .as_deref()
            .is_some_and(|s| s.len() == 40));
        assert!(save_resp.created_entry.is_none());
        let save_diag = save_resp
            .diagnostic_output
            .as_deref()
            .expect("summary read failure MUST surface diagnostic_output");
        assert!(
            save_diag.contains("读取新建条目摘要失败"),
            "unexpected save diagnostic: {save_diag}"
        );
        repo2.git_ok(&["fsck", "--no-progress"]);

        d0.assert_decoy_untouched();
        d0_2.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_05_save_session_close_before_and_after_summary_read_rejects_stale_snapshot() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p105-close", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p105-close-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());

        // 1. 摘要读取前关仓 -> 拒绝交付旧会话快照，返回 StaleState + knownOutcome.createdStashOid
        let (handle1, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open 1");
        repo.write_file("tracked.txt", b"close before summary read\n");
        let snap1 = handle1.refresh_snapshot(None).await.expect("refresh 1");
        let token1 = handle1.session_token();
        let mgr1 = app_state.repo_manager.clone();
        let rid1 = snap1.repo_id.clone();

        let err_before = stash_save_with_hooks(
            &handle1,
            &token1,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("读摘要前关仓".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p105-close-before-summary".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            StashSaveTestHooks {
                before_summary_read: Some(Box::new(move || {
                    assert!(mgr1.close_repo(&rid1));
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("closing session before summary read MUST return StaleState");
        assert_eq!(err_before.code, AppErrorCode::StaleState);
        let d1 = err_before.details.as_ref().expect("details before");
        assert_eq!(d1["reason"], "session_closed_after_write_completed");
        assert_eq!(d1["writeCompleted"], true);
        assert_eq!(d1["autoRetryAllowed"], false);
        assert!(d1["knownOutcome"]["createdStashOid"]
            .as_str()
            .is_some_and(|s| s.len() == 40));

        // 2. 摘要读取后、交付响应前关仓 -> 同样拒绝交付旧会话快照并返回 StaleState + knownOutcome
        let (handle2, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open 2");
        repo.write_file("tracked.txt", b"close after summary read\n");
        let snap2 = handle2.refresh_snapshot(None).await.expect("refresh 2");
        let token2 = handle2.session_token();
        let mgr2 = app_state.repo_manager.clone();
        let rid2 = snap2.repo_id.clone();

        let err_after = stash_save_with_hooks(
            &handle2,
            &token2,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("读摘要后关仓".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p105-close-after-summary".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
            StashSaveTestHooks {
                after_summary_read: Some(Box::new(move || {
                    assert!(mgr2.close_repo(&rid2));
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("closing session after summary read MUST return StaleState");
        assert_eq!(err_after.code, AppErrorCode::StaleState);
        let d2 = err_after.details.as_ref().expect("details after");
        assert_eq!(d2["reason"], "session_closed_after_write_completed");
        assert_eq!(d2["writeCompleted"], true);
        assert_eq!(d2["autoRetryAllowed"], false);
        assert!(d2["knownOutcome"]["createdStashOid"]
            .as_str()
            .is_some_and(|s| s.len() == 40));

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_07_pop_drop_failure_preserves_structured_drop_error() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p107-droperr", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p107-droperr-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        repo.write_file("tracked.txt", b"pop drop error payload\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Pop Drop 错误保留测试".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p107-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save");
        let oid = saved.created_stash_oid.expect("oid");
        let token = handle.session_token();

        // 1. Pop 第二阶段遇到外部 `refs/stash.lock` -> 返回完整结构化 `drop_error`（ExternalLock + details）
        let ext_lock = handle.common_dir().join("refs").join("stash.lock");
        let ext_lock_h = ext_lock.clone();
        let snap_lock = handle.latest_snapshot();
        let pop_locked = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_lock.repo_id.clone(),
                expected_stash_oid: oid.clone(),
                restore_index: false,
                operation_id: "op-r4-p107-pop-lock".to_string(),
                expected_state_version: snap_lock.state_version,
                expected_index_version: snap_lock.index_version,
            },
            None,
            StashApplyPopTestHooks {
                drop_hooks: Some(StashDropTestHooks {
                    before_lock: Some(Box::new(move || {
                        fs::write(&ext_lock_h, b"ext-holder").expect("write external stash.lock");
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("pop blocked by external lock on drop must preserve applied state and drop_error");
        assert!(!pop_locked.stash_dropped);
        assert!(pop_locked.stash_preserved);
        assert_eq!(pop_locked.drop_status, StashDropStatus::Preserved);
        let de_lock = pop_locked
            .drop_error
            .as_ref()
            .expect("drop_error MUST be populated on external lock");
        assert_eq!(de_lock.code, AppErrorCode::ExternalLock);
        assert!(de_lock.retryable);
        assert_eq!(de_lock.operation_id.as_deref(), Some("op-r4-p107-pop-lock"));
        let dl_details = de_lock.details.as_ref().expect("drop_error details");
        assert_eq!(dl_details["reason"], "stash_pop_drop_external_lock");
        assert_eq!(dl_details["failedStep"], "pop_drop");
        assert_eq!(dl_details["partialWrite"], true);
        assert_eq!(dl_details["stashPreserved"], true);
        assert!(dl_details.get("lockPath").is_some());
        assert!(ext_lock.exists(), "external refs/stash.lock must stay intact");
        fs::remove_file(&ext_lock).expect("clean ext lock");

        // 2. Pop 第二阶段目标已被外部提前删除（NotFound） -> `drop_error` 保留 StaleState 与结构化诊断
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        let snap_nf = handle.refresh_snapshot(None).await.expect("refresh nf");
        let rp_nf = repo.path().to_path_buf();
        let env_nf = repo.env_state.clone();
        let envs_nf = repo.isolated_git_envs();
        let pop_nf = stash_pop_with_hooks(
            &handle,
            &token,
            StashPopRequest {
                repo_id: snap_nf.repo_id.clone(),
                expected_stash_oid: oid,
                restore_index: false,
                operation_id: "op-r4-p107-pop-not-found".to_string(),
                expected_state_version: snap_nf.state_version,
                expected_index_version: snap_nf.index_version,
            },
            None,
            StashApplyPopTestHooks {
                drop_hooks: Some(StashDropTestHooks {
                    before_lock: Some(Box::new(move || {
                        let out = build_isolated_test_git_cmd(
                            &env_nf,
                            &rp_nf,
                            &["stash", "drop", "stash@{0}"],
                            &envs_nf,
                        )
                        .output()
                        .expect("external drop target");
                        assert!(out.status.success());
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .expect("pop with missing target on drop must return structured drop_error");
        assert!(!pop_nf.stash_dropped);
        assert!(!pop_nf.stash_preserved);
        assert_eq!(pop_nf.drop_status, StashDropStatus::Uncertain);
        let de_nf = pop_nf
            .drop_error
            .as_ref()
            .expect("drop_error MUST be populated on NotFound");
        assert_eq!(de_nf.code, AppErrorCode::StaleState);
        let dnf_details = de_nf.details.as_ref().expect("not found details");
        assert_eq!(dnf_details["reason"], "stash_pop_drop_target_not_found");
        assert_eq!(dnf_details["stashPreserved"], false);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_08_post_spawn_faults_preserve_spawned_and_uncertain_outcome() {
    struct PostSpawnFaultCleanupGuard(std::path::PathBuf);
    impl Drop for PostSpawnFaultCleanupGuard {
        fn drop(&mut self) {
            set_next_post_spawn_fault_for_test(&self.0, None);
        }
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p108-fault", true);
        let _cleanup = PostSpawnFaultCleanupGuard(repo.path().to_path_buf());
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p108-fault-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let token = handle.session_token();

        // 1. Save 在 `before_spawn` 注入 `ExitUnconfirmed` -> 精确命中 `git stash push` 已启动异常并保留不确定性！
        repo.write_file("tracked.txt", b"save post-spawn fault payload\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let rp_save = repo.path().to_path_buf();
        let save_err = stash_save_with_hooks(
            &handle,
            &token,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("Save ExitUnconfirmed".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p108-save-exit-unconfirmed".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
            StashSaveTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp_save,
                        Some(ProcessRunnerPostSpawnFault::ExitUnconfirmed(
                            "injected exit unconfirmed on stash save".to_string(),
                        )),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("ExitUnconfirmed after spawn MUST return error");
        assert!(!save_err.retryable);
        let sd = save_err.details.as_ref().expect("save fault details");
        assert_eq!(sd["processSpawned"], true);
        assert_eq!(sd["writeStarted"], true);
        assert_eq!(sd["writeOutcomeUncertain"], true);
        assert_eq!(sd["autoRetryAllowed"], false);
        assert_eq!(sd["completedAction"], "stash_save");

        // 2. Apply 在 `before_spawn` 注入 `PipeReadFailed` -> 精确命中 `git stash apply` 已启动异常并保留不确定性与备份实测态！
        repo.git_ok(&["reset", "--hard", "HEAD"]);
        repo.git_ok(&["stash", "clear"]);
        repo.write_file("tracked.txt", b"apply post-spawn fault payload\n");
        let snap2 = handle.refresh_snapshot(None).await.expect("refresh 2");
        let saved_ok = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap2.repo_id.clone(),
                message: Some("待 Apply 注入故障".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p108-save-clean".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
        )
        .await
        .expect("clean save");
        let stash_oid = saved_ok.created_stash_oid.expect("oid");

        let snap_apply = handle.latest_snapshot();
        let rp_apply = repo.path().to_path_buf();
        let apply_err = stash_apply_with_hooks(
            &handle,
            &token,
            StashApplyRequest {
                repo_id: snap_apply.repo_id.clone(),
                expected_stash_oid: stash_oid,
                restore_index: false,
                operation_id: "op-r4-p108-apply-pipe-failed".to_string(),
                expected_state_version: snap_apply.state_version,
                expected_index_version: snap_apply.index_version,
            },
            None,
            StashApplyPopTestHooks {
                before_spawn: Some(Box::new(move || {
                    set_next_post_spawn_fault_for_test(
                        &rp_apply,
                        Some(ProcessRunnerPostSpawnFault::PipeReadFailed(
                            "injected pipe read failed on stash apply".to_string(),
                        )),
                    );
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("PipeReadFailed after spawn MUST return error");
        assert!(!apply_err.retryable);
        let ad = apply_err.details.as_ref().expect("apply fault details");
        assert_eq!(ad["processSpawned"], true);
        assert_eq!(ad["writeStarted"], true);
        assert_eq!(ad["writeOutcomeUncertain"], true);
        assert_eq!(ad["autoRetryAllowed"], false);
        assert_eq!(ad["completedAction"], "stash_apply");
        assert!(ad
            .get("stashPreserved")
            .and_then(serde_json::Value::as_bool)
            .is_some());

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_13_same_path_worktree_and_index_only_preview_source_selection() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-m12-r4-c05-p113-src", true);
        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p113-src-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (handle, _) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 同路径 A -> B (Index) -> C (Worktree)
        repo.write_file("tracked.txt", b"staged-unique-B-only\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.write_file("tracked.txt", b"worktree-final-C-only\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh 1");
        let saved = crate::commands::repo_stash_save_in_state(
            &app_state,
            StashSaveRequest {
                repo_id: snap1.repo_id.clone(),
                message: Some("同路径双来源预览".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-r4-p113-save".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
        )
        .await
        .expect("save A-B-C");
        let stash_oid = saved.created_stash_oid.expect("oid");

        // 1. 指定 preview_source = Worktree：正文准确包含 C 且不含 B
        let detail_wt = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                preview_path: Some("tracked.txt".to_string()),
                preview_source: Some(StashFileSource::Worktree),
            },
        )
        .await
        .expect("detail worktree source");
        assert!(detail_wt
            .files
            .iter()
            .any(|f| f.repo_path == "tracked.txt" && f.source == StashFileSource::Worktree));
        assert!(detail_wt
            .files
            .iter()
            .any(|f| f.repo_path == "tracked.txt" && f.source == StashFileSource::IndexOnly));
        let prev_wt = detail_wt.preview.expect("worktree preview");
        assert_eq!(prev_wt.source, StashFileSource::Worktree);
        assert!(!prev_wt.is_index_only);
        assert!(prev_wt.diff_text.contains("+worktree-final-C-only"));
        assert!(!prev_wt.diff_text.contains("staged-unique-B-only"));

        // 2. 指定 preview_source = IndexOnly：正文准确包含 B 且不含 C
        let detail_idx = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                preview_path: Some("tracked.txt".to_string()),
                preview_source: Some(StashFileSource::IndexOnly),
            },
        )
        .await
        .expect("detail index-only source");
        let prev_idx = detail_idx.preview.expect("index-only preview");
        assert_eq!(prev_idx.source, StashFileSource::IndexOnly);
        assert!(prev_idx.is_index_only);
        assert!(prev_idx.diff_text.contains("+staged-unique-B-only"));
        assert!(!prev_idx.diff_text.contains("worktree-final-C-only"));

        // 3. 指定不存在的来源（Untracked）返回 InvalidInput
        let bad_src_err = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap1.repo_id.clone(),
                expected_stash_oid: stash_oid,
                preview_path: Some("tracked.txt".to_string()),
                preview_source: Some(StashFileSource::Untracked),
            },
        )
        .await
        .expect_err("non-matching preview_source must return InvalidInput");
        assert_eq!(bad_src_err.code, AppErrorCode::InvalidInput);

        d0.assert_decoy_untouched();
    });
}

#[test]
fn r4_c05_p1_14_typechange_preview_merges_both_sides_and_oid_mismatch_errors() {
    use std::io::Write;
    use std::process::Stdio;

    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 纯函数级验证：TypeChange（100644 <-> 120000）按删除侧 + '\n' + 新增侧合并，伪造 OID 失配或单侧缺失一律返回 Err
        let tc_diff = concat!(
            "diff --git a/morph.txt b/morph.txt\n",
            "new file mode 120000\n",
            "index 0000000..bbbbbbb\n",
            "--- /dev/null\n",
            "+++ b/morph.txt\n",
            "@@ -0,0 +1 @@\n",
            "+target/linked.txt\n",
            "diff --git a/morph.txt b/morph.txt\n",
            "deleted file mode 100644\n",
            "index aaaaaaa..0000000\n",
            "--- a/morph.txt\n",
            "+++ /dev/null\n",
            "@@ -1 +0,0 @@\n",
            "-regular-file-before-typechange\n"
        );
        let (merged, is_bin) = extract_exact_target_diff_sections(
            tc_diff.as_bytes(),
            b"morph.txt",
            None,
            Some("aaaaaaa000000000000000000000000000000000"),
            Some("bbbbbbb000000000000000000000000000000000"),
            true,
            Some("100644"),
            Some("120000"),
            false,
        )
        .expect("TypeChange both sides must merge cleanly");
        assert!(!is_bin);
        let merged_str = String::from_utf8_lossy(&merged);
        let del_pos = merged_str
            .find("deleted file mode 100644")
            .expect("deleted side present");
        let add_pos = merged_str
            .find("new file mode 120000")
            .expect("added side present");
        assert!(
            del_pos < add_pos,
            "TypeChange merged output MUST place deleted side before added side"
        );
        assert!(merged_str.contains("-regular-file-before-typechange"));
        assert!(merged_str.contains("+target/linked.txt"));

        // 伪造 OID 失配 -> 必须返回 Err 而非空成功
        let mismatch_tc_err = extract_exact_target_diff_sections(
            tc_diff.as_bytes(),
            b"morph.txt",
            None,
            Some("ccccccc000000000000000000000000000000000"),
            Some("bbbbbbb000000000000000000000000000000000"),
            true,
            Some("100644"),
            Some("120000"),
            false,
        )
        .expect_err("TypeChange missing deleted side due to OID mismatch MUST return Err");
        assert_eq!(mismatch_tc_err.code, AppErrorCode::GitCliFailed);

        let mismatch_plain_err = extract_exact_target_diff_sections(
            b"diff --git a/a.txt b/a.txt\nindex 1111111..2222222 100644\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n",
            b"a.txt",
            None,
            Some("9999999000000000000000000000000000000000"),
            Some("2222222000000000000000000000000000000000"),
            false,
            Some("100644"),
            Some("100644"),
            false,
        )
        .expect_err("OID mismatch MUST return Err rather than empty Ok");
        assert_eq!(mismatch_plain_err.code, AppErrorCode::GitCliFailed);

        // 2. 真实仓库端到端验证：通过纯 Git 对象构造 100644 -> 120000 TypeChange Stash（零平台符号链接权限依赖）
        let repo = TempGitRepo::new("turret-m12-r4-c05-p114-tc", true);
        repo.write_file("morph.txt", b"regular-file-before-typechange\n");
        repo.git_ok(&["add", "morph.txt"]);
        repo.git_ok(&["commit", "-m", "feat: add regular morph.txt"]);

        let d0 = D0IsolatedAppDataPair::new("turret-m12-r4-c05-p114-tc-d0");
        let app_state = d0.create_app_state(repo.isolated_git_envs());
        let (_handle, snap0) = app_state
            .repo_manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        let head_oid = snap0.head_oid.clone().expect("head oid");
        let mut hash_cmd = build_isolated_test_git_cmd(
            &repo.env_state,
            repo.path(),
            &["hash-object", "-w", "--stdin"],
            &repo.isolated_git_envs(),
        );
        hash_cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut hash_child = hash_cmd.spawn().expect("spawn hash-object");
        hash_child
            .stdin
            .take()
            .expect("stdin")
            .write_all(b"target/linked.txt")
            .expect("write symlink target blob");
        let hash_out = hash_child.wait_with_output().expect("wait hash-object");
        assert!(hash_out.status.success());
        let link_blob_oid = String::from_utf8_lossy(&hash_out.stdout).trim().to_string();

        // 在隔离临时 Index 构造 120000 树，生成合法 2-parent Stash 并写入 refs/stash
        let tmp_idx_dir = ExclusiveTempDir::new_or_panic("turret-m12-r4-c05-p114-idx");
        let tmp_index = tmp_idx_dir.path().join("tmp-typechange-index");
        let mut envs_tmp = repo.isolated_git_envs();
        envs_tmp.push((OsString::from("GIT_INDEX_FILE"), path_for_git_env(&tmp_index)));
        let run_tmp = |args: &[&str]| {
            let out = build_isolated_test_git_cmd(&repo.env_state, repo.path(), args, &envs_tmp)
                .output()
                .expect("run tmp index git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run_tmp(&["read-tree", &head_oid]);
        run_tmp(&[
            "update-index",
            "--cacheinfo",
            &format!("120000,{link_blob_oid},morph.txt"),
        ]);
        let tc_tree_oid = run_tmp(&["write-tree"]);

        let p2_oid = repo
            .git_stdout(&[
                "commit-tree",
                &tc_tree_oid,
                "-p",
                &head_oid,
                "-m",
                "index on main: typechange",
            ])
            .trim()
            .to_string();
        let tc_stash_oid = repo
            .git_stdout(&[
                "commit-tree",
                &tc_tree_oid,
                "-p",
                &head_oid,
                "-p",
                &p2_oid,
                "-m",
                "On main: typechange regular to symlink",
            ])
            .trim()
            .to_string();
        repo.git_ok(&[
            "stash",
            "store",
            "-m",
            "On main: typechange regular to symlink",
            &tc_stash_oid,
        ]);

        let detail_tc = crate::commands::repo_get_stash_detail_in_state(
            &app_state,
            StashDetailRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: tc_stash_oid,
                preview_path: Some("morph.txt".to_string()),
                preview_source: Some(StashFileSource::Worktree),
            },
        )
        .await
        .expect("real repo TypeChange stash detail must succeed");
        let tc_file = detail_tc
            .files
            .iter()
            .find(|f| f.repo_path == "morph.txt")
            .expect("morph.txt in stash files");
        assert_eq!(tc_file.status, FileChangeStatus::TypeChanged);
        let tc_preview = detail_tc.preview.expect("TypeChange preview");
        assert!(!tc_preview.is_binary);
        assert!(tc_preview.diff_text.contains("deleted file mode 100644"));
        assert!(tc_preview.diff_text.contains("new file mode 120000"));
        assert!(tc_preview
            .diff_text
            .contains("-regular-file-before-typechange"));
        assert!(tc_preview.diff_text.contains("+target/linked.txt"));

        d0.assert_decoy_untouched();
    });
}
