use super::*;

use std::path::Component;
use std::process::Command;

use tokio::sync::Barrier;

use crate::ipc::{FileChangeStatus, FileStatusEntry};
use crate::platform::strip_inherited_git_env;

struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "turret-{prefix}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).expect("create test temp dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

fn has_file_path(snap: &RepoSnapshot, path: &str) -> bool {
    snap.files.iter().any(|f| f.repo_path == path)
}

fn find_file<'a>(snap: &'a RepoSnapshot, path: &str) -> Option<&'a FileStatusEntry> {
    snap.files.iter().find(|f| f.repo_path == path)
}

/// 严格隔离宿主全局/系统 Git 配置并剥离继承 `GIT_*` 环境变量的测试 Git 执行器
fn run_git(cwd: &Path, args: &[&str]) {
    let env_state = EnvFixState::new();
    let program = env_state.resolve_git_program(None);
    let null_cfg = if std::env::consts::OS == "windows" {
        "NUL"
    } else {
        "/dev/null"
    };
    let mut cmd = Command::new(program);
    strip_inherited_git_env(&mut cmd);
    cmd.current_dir(cwd)
        .args(args)
        .env("PATH", env_state.merged_path_env())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_cfg)
        .env("GIT_CONFIG_SYSTEM", null_cfg)
        .env("GIT_AUTHOR_NAME", "Turret Test")
        .env("GIT_AUTHOR_EMAIL", "test@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret Test")
        .env("GIT_COMMITTER_EMAIL", "test@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    let output = cmd.output().expect("spawn git test helper");
    assert!(
        output.status.success(),
        "git {:?} failed in {}: stdout={}, stderr={}",
        args,
        cwd.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_test_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("create repo dir");
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.name", "Turret Test"]);
    run_git(dir, &["config", "user.email", "test@turret.local"]);
    fs::write(dir.join("README.md"), "initial\n").expect("write initial README");
    run_git(dir, &["add", "README.md"]);
    run_git(dir, &["commit", "-m", "init commit"]);
}

fn init_separate_git_dir_repo(worktree_dir: &Path, separate_git_dir: &Path) {
    fs::create_dir_all(worktree_dir).expect("create separate-git-dir worktree");
    let git_dir_str = separate_git_dir.to_string_lossy().into_owned();
    run_git(
        worktree_dir,
        &["init", "-b", "main", "--separate-git-dir", &git_dir_str],
    );
    run_git(worktree_dir, &["config", "user.name", "Turret Test"]);
    run_git(worktree_dir, &["config", "user.email", "test@turret.local"]);
    fs::write(worktree_dir.join("README.md"), "separate-initial\n").expect("write separate README");
    run_git(worktree_dir, &["add", "README.md"]);
    run_git(worktree_dir, &["commit", "-m", "init separate git dir"]);
}

fn create_dir_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
    if std::env::consts::OS == "windows" {
        let status = Command::new("cmd")
            .args(["/C", "mklink", "/D"])
            .arg(link_path)
            .arg(target)
            .status()
            .map_err(|err| format!("spawn cmd mklink failed: {err}"))?;
        if !status.success() {
            return Err(format!("mklink /D failed with status: {status}"));
        }
    } else {
        let status = Command::new("ln")
            .args(["-s"])
            .arg(target)
            .arg(link_path)
            .status()
            .map_err(|err| format!("spawn ln -s failed: {err}"))?;
        if !status.success() {
            return Err(format!("ln -s failed with status: {status}"));
        }
    }
    Ok(())
}

/// 计算从 `base` 到 `target` 的相对路径（不修改进程全局 cwd，线程安全）
fn compute_relative_path(base: &Path, target: &Path) -> Option<PathBuf> {
    let base_comps: Vec<Component<'_>> = base.components().collect();
    let target_comps: Vec<Component<'_>> = target.components().collect();
    let mut common = 0usize;
    while common < base_comps.len()
        && common < target_comps.len()
        && base_comps[common] == target_comps[common]
    {
        common += 1;
    }
    if common == 0 {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..base_comps.len() {
        rel.push("..");
    }
    for comp in &target_comps[common..] {
        rel.push(comp.as_os_str());
    }
    Some(rel)
}

#[test]
fn sha256_matches_nist_test_vectors_and_repo_id_is_deterministic() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );

    let id1 = derive_repo_id(Path::new("/tmp/turret-sample/.git"));
    let id2 = derive_repo_id(Path::new("/tmp/turret-sample/.git"));
    let id3 = derive_repo_id(Path::new("/tmp/turret-other/.git"));
    assert_eq!(id1, id2);
    assert_ne!(id1, id3);
    assert!(id1.starts_with("repo-"));
    assert_eq!(id1.len(), "repo-".len() + 32);
}

#[test]
fn concurrent_open_repo_aliases_converge_to_single_handle_and_repo_id() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("alias-converge");
        let repo_root = tmp.path().join("workspace").join("main-repo");
        init_test_repo(&repo_root);

        let nested_dir = repo_root.join("src").join("deep").join("nested");
        fs::create_dir_all(&nested_dir).expect("create nested subdir");

        let symlink_root = tmp.path().join("link-to-repo-root");
        let symlink_sub = tmp.path().join("link-to-nested-sub");
        let symlink_root_created = create_dir_symlink(&repo_root, &symlink_root).is_ok();
        let symlink_sub_created = create_dir_symlink(&nested_dir, &symlink_sub).is_ok();
        if std::env::consts::OS != "windows" {
            assert!(symlink_root_created, "POSIX symlink to root must succeed");
            assert!(symlink_sub_created, "POSIX symlink to subdir must succeed");
        }

        let dotdot_alias = repo_root
            .join("src")
            .join("..")
            .join("src")
            .join("deep")
            .join("nested");

        let mut alias_paths = vec![repo_root.clone(), nested_dir.clone(), dotdot_alias];
        if symlink_root_created {
            alias_paths.push(symlink_root.clone());
        }
        if symlink_sub_created {
            alias_paths.push(symlink_sub.clone());
        }

        let cwd = std::env::current_dir().expect("read current_dir");
        let canonical_nested = fs::canonicalize(&nested_dir).expect("canonicalize nested");
        if let Some(rel_path) = compute_relative_path(&cwd, &canonical_nested) {
            assert!(!rel_path.is_absolute());
            alias_paths.push(rel_path);
        }

        let manager = RepoManager::new_shared(EnvFixState::new());
        let barrier = Arc::new(Barrier::new(alias_paths.len()));
        let mut tasks = Vec::new();
        for alias in alias_paths {
            let mgr = Arc::clone(&manager);
            let bar = Arc::clone(&barrier);
            tasks.push(tokio::spawn(async move {
                bar.wait().await;
                mgr.open_repo_handle(&alias, None).await
            }));
        }

        let mut handles = Vec::new();
        let mut snapshots = Vec::new();
        for task in tasks {
            let (handle, snap) = task
                .await
                .expect("join open task")
                .expect("open alias must succeed");
            handles.push(handle);
            snapshots.push(snap);
        }

        let first_handle = &handles[0];
        let first_id = first_handle.repo_id();
        for (handle, snap) in handles.iter().zip(snapshots.iter()) {
            assert_eq!(handle.repo_id(), first_id);
            assert_eq!(snap.repo_id, first_id);
            assert!(
                Arc::ptr_eq(first_handle, handle),
                "concurrent alias open must converge to exact same Arc<RepoHandle>"
            );
        }
        assert_eq!(manager.list_open_repo_ids(), vec![first_id.to_string()]);

        // 验证 linked worktree 按独立 canonical_git_dir 注册，且其自身别名也原子收敛
        let linked_wt = tmp.path().join("linked-wt");
        let linked_wt_str = linked_wt.to_string_lossy().into_owned();
        run_git(
            &repo_root,
            &["worktree", "add", "-b", "feature-wt", &linked_wt_str],
        );
        let linked_sub = linked_wt.join("nested-in-wt");
        fs::create_dir_all(&linked_sub).expect("create linked worktree subdir");

        let (wt_h1, _) = manager
            .open_repo_handle(&linked_wt, None)
            .await
            .expect("open linked worktree root");
        let (wt_h2, _) = manager
            .open_repo_handle(&linked_sub, None)
            .await
            .expect("open linked worktree subdir");
        assert!(Arc::ptr_eq(&wt_h1, &wt_h2));
        assert!(wt_h1.is_linked_worktree());
        assert_ne!(wt_h1.repo_id(), first_id);
    });
}

#[test]
fn same_repo_writes_are_strictly_serial_and_cross_repo_writes_run_in_parallel() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("write-serial-parallel");
        let repo_a_dir = tmp.path().join("repo-a");
        let repo_b_dir = tmp.path().join("repo-b");
        init_test_repo(&repo_a_dir);
        init_test_repo(&repo_b_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle_a, _) = manager
            .open_repo_handle(&repo_a_dir, None)
            .await
            .expect("open repo A");
        let (handle_b, _) = manager
            .open_repo_handle(&repo_b_dir, None)
            .await
            .expect("open repo B");

        // 1. 同仓 6 个并发写任务必须严格串行（活跃写峰值严格等于 1）
        let active_writes = Arc::new(AtomicUsize::new(0));
        let peak_active = Arc::new(AtomicUsize::new(0));
        let start_barrier = Arc::new(Barrier::new(6));
        let mut same_repo_tasks = Vec::new();
        for idx in 0..6usize {
            let handle = Arc::clone(&handle_a);
            let active = Arc::clone(&active_writes);
            let peak = Arc::clone(&peak_active);
            let bar = Arc::clone(&start_barrier);
            same_repo_tasks.push(tokio::spawn(async move {
                bar.wait().await;
                let req = WriteOpRequest::new(format!("serial-op-{idx}"));
                handle
                    .execute_write(req, None, move |ctx| async move {
                        let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(cur, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(15)).await;
                        fs::write(
                            ctx.worktree_root.join(format!("serial-{idx}.txt")),
                            format!("payload-{idx}\n"),
                        )
                        .map_err(|err| AppError::io_error(err.to_string()))?;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(idx)
                    })
                    .await
            }));
        }

        let mut versions = Vec::new();
        for task in same_repo_tasks {
            let outcome = task
                .await
                .expect("join serial write")
                .expect("serial write must succeed");
            versions.push(outcome.snapshot.state_version);
        }
        versions.sort_unstable();
        assert_eq!(peak_active.load(Ordering::SeqCst), 1);
        assert_eq!(versions, vec![2, 3, 4, 5, 6, 7]);

        // 2. 跨仓并发写入互不阻塞：使用 2 方 Barrier 证明 A 和 B 同时处于各自写临界区内
        let cross_barrier = Arc::new(Barrier::new(2));
        let ha = Arc::clone(&handle_a);
        let hb = Arc::clone(&handle_b);
        let bar_a = Arc::clone(&cross_barrier);
        let bar_b = Arc::clone(&cross_barrier);

        let task_a = tokio::spawn(async move {
            ha.execute_write(
                WriteOpRequest::new("cross-a"),
                None,
                move |_ctx| async move {
                    bar_a.wait().await;
                    Ok("a-done")
                },
            )
            .await
        });
        let task_b = tokio::spawn(async move {
            hb.execute_write(
                WriteOpRequest::new("cross-b"),
                None,
                move |_ctx| async move {
                    bar_b.wait().await;
                    Ok("b-done")
                },
            )
            .await
        });

        let joined = tokio::time::timeout(Duration::from_secs(5), async {
            let res_a = task_a.await.expect("join task A").expect("write A ok");
            let res_b = task_b.await.expect("join task B").expect("write B ok");
            (res_a, res_b)
        })
        .await
        .expect("cross-repo writes must proceed concurrently without blocking each other");

        assert_eq!(joined.0.value, "a-done");
        assert_eq!(joined.1.value, "b-done");
    });
}

#[test]
fn readonly_operations_do_not_acquire_write_lock() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("readonly-no-write-lock");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let entered_write = Arc::new(Notify::new());
        let release_write = Arc::new(Notify::new());
        let entered_clone = Arc::clone(&entered_write);
        let release_clone = Arc::clone(&release_write);
        let writer_handle = Arc::clone(&handle);

        let write_task = tokio::spawn(async move {
            writer_handle
                .execute_write(
                    WriteOpRequest::new("long-holding-write"),
                    None,
                    move |_ctx| async move {
                        entered_clone.notify_one();
                        release_clone.notified().await;
                        Ok(())
                    },
                )
                .await
        });

        entered_write.notified().await;

        let readonly_ok = tokio::time::timeout(Duration::from_secs(3), async {
            let ai_ctx_value = handle
                .run_readonly_task(None, |ctx| async move {
                    let readme = fs::read_to_string(ctx.worktree_root.join("README.md"))
                        .map_err(|err| AppError::io_error(err.to_string()))?;
                    Ok((ctx.repo_id, ctx.fixed_index_snapshot.index_version, readme))
                })
                .await
                .expect("AI/highlight readonly task must not block on write lock");
            assert_eq!(ai_ctx_value.0, handle.repo_id());
            assert_eq!(ai_ctx_value.1, 1);
            assert_eq!(ai_ctx_value.2, "initial\n");

            let fixed = handle
                .read_fixed_index_snapshot(None)
                .await
                .expect("read_fixed_index_snapshot must not block on write lock");
            assert_eq!(fixed.repo_id, handle.repo_id());

            let snap = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh_snapshot must not block on write lock");
            assert_eq!(snap.repo_id, handle.repo_id());
        })
        .await;

        assert!(
            readonly_ok.is_ok(),
            "readonly tasks timed out while write lock was held"
        );

        release_write.notify_one();
        let outcome = write_task
            .await
            .expect("join write task")
            .expect("write task must complete cleanly");
        assert_eq!(outcome.snapshot.state_version, 2);
    });
}

#[test]
fn external_index_lock_blocks_write_preserves_lock_file_and_retries_after_release() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("external-lock");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, initial) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert_eq!(initial.state_version, 1);

        let lock_path = handle.git_dir().join("index.lock");
        let sentinel_bytes = b"external-process-index-lock-sentinel";
        fs::write(&lock_path, sentinel_bytes).expect("create external index.lock");

        let closure_ran = Arc::new(AtomicBool::new(false));
        let ran_flag = Arc::clone(&closure_ran);
        let req = WriteOpRequest::new("blocked-by-lock");
        let err = handle
            .execute_write(req, None, move |_ctx| async move {
                ran_flag.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
            .expect_err("write must fail with ExternalLock when index.lock exists");

        assert_eq!(err.code, AppErrorCode::ExternalLock);
        assert!(err.retryable);
        assert_eq!(err.operation_id.as_deref(), Some("blocked-by-lock"));
        assert_eq!(err.latest_state_version, Some(1));
        assert_eq!(err.latest_index_version, Some(1));
        let reported_lock = err
            .details
            .as_ref()
            .and_then(|d| d.get("lockPath"))
            .and_then(serde_json::Value::as_str);
        assert_eq!(reported_lock, Some(lock_path.to_string_lossy().as_ref()));
        assert!(
            !closure_ran.load(Ordering::SeqCst),
            "write closure must not execute while index.lock is present"
        );

        assert!(lock_path.exists(), "index.lock must never be deleted");
        assert_eq!(
            fs::read(&lock_path).expect("read preserved index.lock"),
            sentinel_bytes
        );
        assert_eq!(handle.current_versions(), (1, 1));

        fs::remove_file(&lock_path).expect("simulate external lock release");
        let retry_req = WriteOpRequest::new("retry-after-unlock");
        let retry_outcome = handle
            .execute_write(retry_req, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("after-unlock.txt"), "ok\n")
                    .map_err(|e| AppError::io_error(e.to_string()))?;
                Ok("retried")
            })
            .await
            .expect("retry after external lock release must succeed");

        assert_eq!(retry_outcome.value, "retried");
        assert_eq!(retry_outcome.snapshot.state_version, 2);
        assert!(has_file_path(&retry_outcome.snapshot, "after-unlock.txt"));
    });
}

#[test]
fn stale_write_request_is_rejected_with_latest_versions() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("stale-write");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let req_stage = WriteOpRequest::new("op-stage-1").with_expected_versions(Some(1), Some(1));
        let first = handle
            .execute_write(req_stage, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("staged.txt"), "hello\n")
                    .map_err(|e| AppError::io_error(e.to_string()))?;
                run_git(&ctx.worktree_root, &["add", "staged.txt"]);
                Ok(())
            })
            .await
            .expect("initial write must succeed");
        assert_eq!(first.snapshot.state_version, 2);
        assert_eq!(first.snapshot.index_version, 2);

        let ran_state = Arc::new(AtomicBool::new(false));
        let ran_state_clone = Arc::clone(&ran_state);
        let req_stale_state =
            WriteOpRequest::new("op-stale-state").with_expected_versions(Some(1), Some(2));
        let stale_state_err = handle
            .execute_write(req_stale_state, None, move |_ctx| async move {
                ran_state_clone.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
            .expect_err("stale state_version must be rejected");
        assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
        assert!(stale_state_err.retryable);
        assert_eq!(
            stale_state_err.operation_id.as_deref(),
            Some("op-stale-state")
        );
        assert_eq!(stale_state_err.latest_state_version, Some(2));
        assert_eq!(stale_state_err.latest_index_version, Some(2));
        assert!(!ran_state.load(Ordering::SeqCst));

        let ran_index = Arc::new(AtomicBool::new(false));
        let ran_index_clone = Arc::clone(&ran_index);
        let req_stale_index =
            WriteOpRequest::new("op-stale-index").with_expected_versions(Some(2), Some(1));
        let stale_index_err = handle
            .execute_write(req_stale_index, None, move |_ctx| async move {
                ran_index_clone.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
            .expect_err("stale index_version must be rejected");
        assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_index_err.operation_id.as_deref(),
            Some("op-stale-index")
        );
        assert_eq!(stale_index_err.latest_state_version, Some(2));
        assert_eq!(stale_index_err.latest_index_version, Some(2));
        assert!(!ran_index.load(Ordering::SeqCst));

        let req_fresh = WriteOpRequest::new("op-fresh").with_expected_versions(Some(2), Some(2));
        let valid = handle
            .execute_write(req_fresh, None, |_ctx| async move { Ok("fresh-ok") })
            .await
            .expect("write with matching versions must succeed");
        assert_eq!(valid.value, "fresh-ok");
        assert_eq!(valid.snapshot.state_version, 3);
        assert_eq!(valid.snapshot.index_version, 2);

        let bar = Arc::new(Barrier::new(2));
        let h1 = Arc::clone(&handle);
        let h2 = Arc::clone(&handle);
        let b1 = Arc::clone(&bar);
        let b2 = Arc::clone(&bar);

        let t1 = tokio::spawn(async move {
            b1.wait().await;
            let req = WriteOpRequest::new("race-1").with_expected_versions(Some(3), Some(2));
            h1.execute_write(req, None, |_ctx| async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok("race-1")
            })
            .await
        });
        let t2 = tokio::spawn(async move {
            b2.wait().await;
            let req = WriteOpRequest::new("race-2").with_expected_versions(Some(3), Some(2));
            h2.execute_write(req, None, |_ctx| async move {
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok("race-2")
            })
            .await
        });

        let r1 = t1.await.expect("join race-1");
        let r2 = t2.await.expect("join race-2");
        match (r1, r2) {
            (Ok(win), Err(lose)) | (Err(lose), Ok(win)) => {
                assert_eq!(win.snapshot.state_version, 4);
                assert_eq!(lose.code, AppErrorCode::StaleState);
                assert_eq!(lose.latest_state_version, Some(4));
                assert_eq!(lose.latest_index_version, Some(2));
            }
            other => panic!("expected one winner and one StaleState loser, got {other:?}"),
        }
    });
}

#[test]
fn write_success_failure_and_cancellation_all_rescan_and_advance_versions_monotonically() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("write-three-outcomes");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        let mut rx = handle.subscribe();
        assert_eq!(init_snap.state_version, 1);
        assert_eq!(init_snap.index_version, 1);

        let req_ok = WriteOpRequest::new("op-success");
        let ok_outcome = handle
            .execute_write(req_ok, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("ok.txt"), "ok-content\n")
                    .map_err(|e| AppError::io_error(e.to_string()))?;
                run_git(&ctx.worktree_root, &["add", "ok.txt"]);
                Ok("written")
            })
            .await
            .expect("op-success must succeed");
        assert_eq!(ok_outcome.snapshot.state_version, 2);
        assert_eq!(ok_outcome.snapshot.index_version, 2);
        let ok_entry = find_file(&ok_outcome.snapshot, "ok.txt").expect("ok.txt present");
        assert_eq!(ok_entry.index_status, FileChangeStatus::Added);
        rx.changed()
            .await
            .expect("watch must receive success update");
        assert_eq!(rx.borrow().state_version, 2);

        let req_fail = WriteOpRequest::new("op-failure");
        let fail_err = handle
            .execute_write::<(), _, _>(req_fail, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("partial-fail.txt"), "partial\n")
                    .map_err(|e| AppError::io_error(e.to_string()))?;
                run_git(&ctx.worktree_root, &["add", "partial-fail.txt"]);
                Err(AppError::git_error(
                    "simulated hook failure after partial index write",
                    Some(1),
                    Some("hook failed".to_string()),
                    None,
                    None,
                    None,
                ))
            })
            .await
            .expect_err("op-failure must return error");
        assert_eq!(fail_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(fail_err.operation_id.as_deref(), Some("op-failure"));
        assert_eq!(fail_err.latest_state_version, Some(3));
        assert_eq!(fail_err.latest_index_version, Some(3));
        rx.changed()
            .await
            .expect("watch must receive failure rescan");
        {
            let snap = rx.borrow();
            assert_eq!(snap.state_version, 3);
            assert_eq!(snap.index_version, 3);
            assert!(has_file_path(&snap, "partial-fail.txt"));
        }

        let pre_cancelled = CancellationToken::new();
        pre_cancelled.cancel();
        let pre_ran = Arc::new(AtomicBool::new(false));
        let pre_ran_clone = Arc::clone(&pre_ran);
        let req_pre = WriteOpRequest::new("op-pre-cancel");
        let pre_cancel_err = handle
            .execute_write::<(), _, _>(req_pre, Some(&pre_cancelled), move |_ctx| async move {
                pre_ran_clone.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
            .expect_err("pre-cancelled write must return Cancelled");
        assert_eq!(pre_cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(
            pre_cancel_err.operation_id.as_deref(),
            Some("op-pre-cancel")
        );
        assert_eq!(pre_cancel_err.latest_state_version, Some(4));
        assert_eq!(pre_cancel_err.latest_index_version, Some(3));
        assert!(!pre_ran.load(Ordering::SeqCst));
        rx.changed()
            .await
            .expect("watch must receive pre-cancel rescan");
        assert_eq!(rx.borrow().state_version, 4);

        let mid_cancel = CancellationToken::new();
        let entered = Arc::new(Notify::new());
        let entered_clone = Arc::clone(&entered);
        let writer_handle = Arc::clone(&handle);
        let mid_cancel_for_task = mid_cancel.clone();

        let mid_task = tokio::spawn(async move {
            let req_mid = WriteOpRequest::new("op-mid-cancel");
            writer_handle
                .execute_write::<(), _, _>(
                    req_mid,
                    Some(&mid_cancel_for_task),
                    move |ctx| async move {
                        fs::write(ctx.worktree_root.join("partial-cancel.txt"), "mid\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        run_git(&ctx.worktree_root, &["add", "partial-cancel.txt"]);
                        entered_clone.notify_one();
                        if let Some(token) = ctx.cancel {
                            token.cancelled().await;
                        }
                        Err(AppError::cancelled(
                            Some(ctx.operation_id),
                            "cancelled mid-write",
                            None,
                            None,
                        ))
                    },
                )
                .await
        });

        entered.notified().await;
        mid_cancel.cancel();

        let mid_err = mid_task
            .await
            .expect("join mid-cancel task")
            .expect_err("mid-cancel must return Cancelled");
        assert_eq!(mid_err.code, AppErrorCode::Cancelled);
        assert_eq!(mid_err.operation_id.as_deref(), Some("op-mid-cancel"));
        assert_eq!(mid_err.latest_state_version, Some(5));
        assert_eq!(mid_err.latest_index_version, Some(4));
        rx.changed()
            .await
            .expect("watch must receive mid-cancel rescan");
        {
            let snap = rx.borrow();
            assert_eq!(snap.state_version, 5);
            assert_eq!(snap.index_version, 4);
            assert!(has_file_path(&snap, "partial-cancel.txt"));
        }
    });
}

#[test]
fn stale_late_read_scan_is_rejected_and_never_overwrites_newer_version() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("late-read-reject");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new_shared(env_state.clone());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert_eq!(init_snap.state_version, 1);

        let stale_ticket = handle.begin_read_ticket();
        let stale_scan = crate::git::reader::scan_repo_snapshot(
            handle.repo_id(),
            handle.worktree_root(),
            stale_ticket.captured_state_version,
            stale_ticket.captured_index_version,
            &env_state,
            None,
        )
        .await
        .expect("stale pre-write scan must succeed");
        assert!(stale_scan.snapshot.files.is_empty());

        let req = WriteOpRequest::new("op-advance-after-read-start");
        let write_outcome = handle
            .execute_write(req, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("fresh.txt"), "new-version\n")
                    .map_err(|e| AppError::io_error(e.to_string()))?;
                run_git(&ctx.worktree_root, &["add", "fresh.txt"]);
                Ok(())
            })
            .await
            .expect("write must succeed");
        assert_eq!(write_outcome.snapshot.state_version, 2);
        assert_eq!(write_outcome.snapshot.index_version, 2);

        let rx = handle.subscribe();

        let commit_outcome = handle
            .try_commit_read_scan(stale_ticket, stale_scan)
            .expect("valid identity late scan must return outcome");
        assert!(!commit_outcome.applied);
        assert!(commit_outcome.rejected_as_stale);
        assert_eq!(commit_outcome.snapshot.state_version, 2);
        assert_eq!(commit_outcome.snapshot.index_version, 2);
        assert!(has_file_path(&commit_outcome.snapshot, "fresh.txt"));

        let latest = handle.latest_snapshot();
        assert_eq!(latest.state_version, 2);
        assert_eq!(latest.index_version, 2);
        assert!(has_file_path(&latest, "fresh.txt"));
        assert_eq!(rx.borrow().state_version, 2);
    });
}

#[test]
fn external_worktree_and_index_mutations_invalidate_cached_snapshot_on_get_snapshot() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("external-mutation");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let initial = manager.open_repo(&repo_dir, None).await.expect("open repo");
        assert_eq!(initial.state_version, 1);
        assert_eq!(initial.index_version, 1);
        assert!(initial.files.is_empty());

        fs::write(repo_dir.join("external.txt"), "from outside\n")
            .expect("external worktree write");
        let after_wt = manager
            .get_snapshot(&initial.repo_id, None)
            .await
            .expect("get_snapshot after external worktree write");
        assert_eq!(after_wt.state_version, 2);
        assert_eq!(after_wt.index_version, 1);
        let wt_entry = find_file(&after_wt, "external.txt").expect("external.txt present");
        assert_eq!(wt_entry.worktree_status, FileChangeStatus::Untracked);

        let steady = manager
            .get_snapshot(&initial.repo_id, None)
            .await
            .expect("steady get_snapshot");
        assert_eq!(steady.state_version, 2);
        assert_eq!(steady.index_version, 1);

        run_git(&repo_dir, &["add", "external.txt"]);
        let after_index = manager
            .get_snapshot(&initial.repo_id, None)
            .await
            .expect("get_snapshot after external index write");
        assert_eq!(after_index.state_version, 3);
        assert_eq!(after_index.index_version, 2);
        let idx_entry = find_file(&after_index, "external.txt").expect("external.txt staged");
        assert_eq!(idx_entry.index_status, FileChangeStatus::Added);

        let fixed = manager
            .read_fixed_index_snapshot(&initial.repo_id, None)
            .await
            .expect("read fixed index snapshot");
        assert_eq!(fixed.index_version, 2);
    });
}

#[test]
fn invalid_paths_and_unknown_repo_id_return_structured_errors() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("invalid-inputs");
        let non_git_dir = tmp.path().join("plain-dir");
        fs::create_dir_all(&non_git_dir).expect("create plain dir");
        let plain_file = non_git_dir.join("file.txt");
        fs::write(&plain_file, "plain").expect("write plain file");

        let manager = RepoManager::new_shared(EnvFixState::new());

        let empty_err = manager
            .open_repo(Path::new(""), None)
            .await
            .expect_err("empty path must fail");
        assert_eq!(empty_err.code, AppErrorCode::InvalidInput);

        let missing_err = manager
            .open_repo(&tmp.path().join("does-not-exist"), None)
            .await
            .expect_err("non-existent path must fail");
        assert_eq!(missing_err.code, AppErrorCode::InvalidInput);

        let file_err = manager
            .open_repo(&plain_file, None)
            .await
            .expect_err("file path must fail");
        assert_eq!(file_err.code, AppErrorCode::InvalidInput);

        let non_git_err = manager
            .open_repo(&non_git_dir, None)
            .await
            .expect_err("non-git dir must fail");
        assert_eq!(non_git_err.code, AppErrorCode::InvalidInput);

        let unknown_id_err = manager
            .get_snapshot("repo-unknown-0000", None)
            .await
            .expect_err("unknown repo_id must fail");
        assert_eq!(unknown_id_err.code, AppErrorCode::InvalidInput);

        let empty_id_err = manager
            .get_snapshot("   ", None)
            .await
            .expect_err("blank repo_id must fail");
        assert_eq!(empty_id_err.code, AppErrorCode::InvalidInput);
    });
}

/// P0-01：持写锁关闭并立即重开必须复用唯一写队列与句柄，且完全关闭后重开版本号单调不回退到 1
#[test]
fn close_while_writing_and_reopen_preserves_single_write_queue_and_monotonic_versions() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p0-01-close-reopen");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (h1, snap1) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo initially");
        let repo_id = h1.repo_id().to_string();
        assert_eq!(snap1.state_version, 1);
        assert_eq!(snap1.index_version, 1);

        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let w1_entered = Arc::new(Notify::new());
        let w1_release = Arc::new(Notify::new());
        let w2_entered_flag = Arc::new(AtomicBool::new(false));

        let h1_task = Arc::clone(&h1);
        let active_1 = Arc::clone(&active);
        let peak_1 = Arc::clone(&peak);
        let entered_1 = Arc::clone(&w1_entered);
        let release_1 = Arc::clone(&w1_release);

        let write1 = tokio::spawn(async move {
            h1_task
                .execute_write(WriteOpRequest::new("op-w1"), None, move |ctx| async move {
                    let cur = active_1.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_1.fetch_max(cur, Ordering::SeqCst);
                    entered_1.notify_one();
                    release_1.notified().await;
                    fs::write(ctx.worktree_root.join("w1.txt"), "w1\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "w1.txt"]);
                    active_1.fetch_sub(1, Ordering::SeqCst);
                    Ok("w1")
                })
                .await
        });

        w1_entered.notified().await;

        // 持写锁期间关闭仓库并立即重开：必须复用同一写队列与句柄，严禁双写并发
        assert!(manager.close_repo(&repo_id));
        assert!(manager.list_open_repo_ids().is_empty());

        let (h2, reopened_during_write) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("reopen during active write must succeed without blocking");
        assert_eq!(reopened_during_write.repo_id, repo_id);
        assert!(
            Arc::ptr_eq(&h1, &h2),
            "reopening while old handle is writing must reuse exact same handle and write queue"
        );

        let h2_task = Arc::clone(&h2);
        let active_2 = Arc::clone(&active);
        let peak_2 = Arc::clone(&peak);
        let entered_2_flag = Arc::clone(&w2_entered_flag);

        let write2 = tokio::spawn(async move {
            h2_task
                .execute_write(WriteOpRequest::new("op-w2"), None, move |ctx| async move {
                    entered_2_flag.store(true, Ordering::SeqCst);
                    let cur = active_2.fetch_add(1, Ordering::SeqCst) + 1;
                    peak_2.fetch_max(cur, Ordering::SeqCst);
                    fs::write(ctx.worktree_root.join("w2.txt"), "w2\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "w2.txt"]);
                    active_2.fetch_sub(1, Ordering::SeqCst);
                    Ok("w2")
                })
                .await
        });

        tokio::time::sleep(Duration::from_millis(35)).await;
        assert!(
            !w2_entered_flag.load(Ordering::SeqCst),
            "write2 must wait behind write1 on the single per-repo write queue"
        );

        w1_release.notify_one();
        let res1 = write1
            .await
            .expect("join write1")
            .expect("write1 must succeed");
        let res2 = write2
            .await
            .expect("join write2")
            .expect("write2 must succeed");

        assert_eq!(peak.load(Ordering::SeqCst), 1);
        assert_eq!(res1.snapshot.state_version, 2);
        assert_eq!(res1.snapshot.index_version, 2);
        assert_eq!(res2.snapshot.state_version, 3);
        assert_eq!(res2.snapshot.index_version, 3);

        // 完全关闭并彻底释放全部旧 Arc<RepoHandle> 后再次重开：版本号绝不回退到 1
        assert!(manager.close_repo(&repo_id));
        drop(h1);
        drop(h2);

        let (h3, snap3) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("reopen after complete close must succeed");
        assert_eq!(h3.repo_id(), repo_id);
        assert!(
            snap3.state_version > 3,
            "state_version must advance monotonically after full close/reopen, got {}",
            snap3.state_version
        );
        assert_eq!(
            snap3.index_version, 3,
            "index_version must preserve watermark without regressing to 1"
        );

        let after_reopen_write = h3
            .execute_write(WriteOpRequest::new("op-w3"), None, |_ctx| async move {
                Ok("w3")
            })
            .await
            .expect("write after full close/reopen must succeed");
        assert_eq!(
            after_reopen_write.snapshot.state_version,
            snap3.state_version + 1
        );
    });
}

/// P0-02：跨仓伪造扫描提交与外部篡改 `.git` 指针均必须立即返回 `StaleState` 且绝不篡改 `repo_id`
#[test]
fn identity_drift_is_rejected_on_read_commit_refresh_and_write() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p0-02-identity-drift");
        let repo_a = tmp.path().join("repo-a-wt");
        let gitdir_a = tmp.path().join("repo-a-gitdir");
        let repo_b = tmp.path().join("repo-b");
        init_separate_git_dir_repo(&repo_a, &gitdir_a);
        init_test_repo(&repo_b);
        assert!(repo_a.join(".git").is_file());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new_shared(env_state.clone());
        let (handle_a, snap_a) = manager
            .open_repo_handle(&repo_a, None)
            .await
            .expect("open repo A");
        let (handle_b, _) = manager
            .open_repo_handle(&repo_b, None)
            .await
            .expect("open repo B");
        assert_ne!(handle_a.repo_id(), handle_b.repo_id());

        // 1. 将仓库 B 的 RepoScanResult 提交到仓库 A 的 try_commit_read_scan -> StaleState
        let ticket_a = handle_a.begin_read_ticket();
        let mut scan_b = crate::git::reader::scan_repo_snapshot(
            handle_b.repo_id(),
            handle_b.worktree_root(),
            1,
            1,
            &env_state,
            None,
        )
        .await
        .expect("scan repo B");

        let cross_err = handle_a
            .try_commit_read_scan(ticket_a, scan_b.clone())
            .expect_err("submitting repo B scan into repo A handle must return StaleState");
        assert_eq!(cross_err.code, AppErrorCode::StaleState);
        assert_eq!(handle_a.latest_snapshot().repo_id, snap_a.repo_id);

        // 即使伪造 snapshot.repo_id 与 fixed_index_snapshot.repo_id 仍必须被规范路径校验拦下
        scan_b.snapshot.repo_id = handle_a.repo_id().to_string();
        scan_b.fixed_index_snapshot.repo_id = handle_a.repo_id().to_string();
        let spoofed_err = handle_a
            .try_commit_read_scan(handle_a.begin_read_ticket(), scan_b)
            .expect_err("spoofed repo_id scan with mismatched canonical paths must fail");
        assert_eq!(spoofed_err.code, AppErrorCode::StaleState);

        // 2. 外部篡改仓库 A 的 `.git` 指针文件指向仓库 B 的 `.git` 目录
        let repo_b_git_dir = fs::canonicalize(repo_b.join(".git")).expect("canonical repo B git");
        fs::write(
            repo_a.join(".git"),
            format!("gitdir: {}\n", repo_b_git_dir.display()),
        )
        .expect("tamper repo A .git pointer to point at repo B");

        let refresh_err = handle_a
            .refresh_snapshot(None)
            .await
            .expect_err("refresh_snapshot must detect drifted .git pointer");
        assert_eq!(refresh_err.code, AppErrorCode::StaleState);

        let fixed_err = handle_a
            .read_fixed_index_snapshot(None)
            .await
            .expect_err("read_fixed_index_snapshot must detect drifted .git pointer");
        assert_eq!(fixed_err.code, AppErrorCode::StaleState);

        let closure_ran = Arc::new(AtomicBool::new(false));
        let ran_flag = Arc::clone(&closure_ran);
        let write_err = handle_a
            .execute_write(
                WriteOpRequest::new("op-on-drifted-handle"),
                None,
                move |_ctx| async move {
                    ran_flag.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("execute_write must reject drifted repository before entering closure");
        assert_eq!(write_err.code, AppErrorCode::StaleState);
        assert_eq!(
            write_err.operation_id.as_deref(),
            Some("op-on-drifted-handle")
        );
        assert!(
            !closure_ran.load(Ordering::SeqCst),
            "write closure must never run on drifted repository"
        );
    });
}

/// P1-01：写前队列内实时重验外部 `git add` 与外部 `HEAD` 变更，拒绝携带旧预期版本的写入
#[test]
fn pre_write_revalidation_rejects_stale_versions_after_external_git_add_and_head_change() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-01-pre-write-reval");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert_eq!(init_snap.state_version, 1);
        assert_eq!(init_snap.index_version, 1);

        // 1. 外部直接执行 git add（不调用 get_snapshot），旧预期版本 (1, 1) 必须在队列内被拒绝
        fs::write(repo_dir.join("ext_staged.txt"), "from external cli\n")
            .expect("write ext_staged.txt");
        run_git(&repo_dir, &["add", "ext_staged.txt"]);

        let ran_after_add = Arc::new(AtomicBool::new(false));
        let ran_after_add_clone = Arc::clone(&ran_after_add);
        let err_after_add = handle
            .execute_write(
                WriteOpRequest::new("op-stale-ext-add").with_expected_versions(Some(1), Some(1)),
                None,
                move |_ctx| async move {
                    ran_after_add_clone.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("write with pre-add expected versions must be rejected in queue");
        assert_eq!(err_after_add.code, AppErrorCode::StaleState);
        assert_eq!(
            err_after_add.operation_id.as_deref(),
            Some("op-stale-ext-add")
        );
        assert_eq!(err_after_add.latest_state_version, Some(2));
        assert_eq!(err_after_add.latest_index_version, Some(2));
        assert!(!ran_after_add.load(Ordering::SeqCst));
        assert!(has_file_path(&handle.latest_snapshot(), "ext_staged.txt"));

        // 2. 外部直接执行 git commit 推进 HEAD（不调用 get_snapshot），旧预期版本 (2, 2) 必须被拒绝
        run_git(&repo_dir, &["commit", "-m", "external commit"]);
        let ran_after_commit = Arc::new(AtomicBool::new(false));
        let ran_after_commit_clone = Arc::clone(&ran_after_commit);
        let err_after_commit = handle
            .execute_write(
                WriteOpRequest::new("op-stale-ext-head").with_expected_versions(Some(2), Some(2)),
                None,
                move |_ctx| async move {
                    ran_after_commit_clone.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("write with pre-commit expected versions must be rejected in queue");
        assert_eq!(err_after_commit.code, AppErrorCode::StaleState);
        assert!(err_after_commit.latest_state_version.unwrap_or(0) >= 3);
        assert!(!ran_after_commit.load(Ordering::SeqCst));
    });
}

/// P1-02 & P1-03：写任务 abort/drop 触发 `needs_recovery` 与受监管终态重扫；写后重扫失败保留双重错误并阻断未恢复写入
#[test]
fn aborted_write_and_dual_rescan_failure_require_and_complete_recovery() {
    // 阶段 A：单线程确定性验证 Future Drop 立即标记 needs_recovery、写后重扫双重失败阻断后续写入与 recover_snapshot 恢复
    let rt_single = build_current_thread_rt();
    rt_single.block_on(async {
        let tmp = TestTempDir::new("p1-02-03-recovery");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert!(!handle.needs_recovery());

        // 1. 模拟写失败 + 写后重扫同时失败（临时移走 HEAD），保留双重错误与 operation_id，并拒绝后续写入
        let head_path = handle.git_dir().join("HEAD");
        let head_bak = handle.git_dir().join("HEAD.bak");
        let dual_err = handle
            .execute_write::<(), _, _>(
                WriteOpRequest::new("op-dual-failure"),
                None,
                |ctx| async move {
                    fs::rename(ctx.git_dir.join("HEAD"), ctx.git_dir.join("HEAD.bak"))
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Err(AppError::hook_failed(
                        "simulated primary hook failure",
                        Some(1),
                        Some("hook stderr".to_string()),
                        None,
                        None,
                        None,
                    ))
                },
            )
            .await
            .expect_err("dual failure must return error");
        // 移走 HEAD 后重扫的实时身份复核判定仓库不可用并返回 StaleState；按既有双重失败约定，
        // 重扫为 StaleState 时对外错误码取 StaleState，原始 HookFailed 保留在 details.primaryErrorCode
        assert_eq!(dual_err.code, AppErrorCode::StaleState);
        assert_eq!(dual_err.operation_id.as_deref(), Some("op-dual-failure"));
        let details = dual_err.details.as_ref().expect("dual failure details");
        assert_eq!(details.get("needsRecovery"), Some(&serde_json::json!(true)));
        assert!(details
            .get("primaryError")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| s.contains("simulated primary hook failure")));
        assert!(details
            .get("rescanError")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(
            details.get("primaryErrorCode"),
            Some(&serde_json::json!("HookFailed"))
        );
        assert_eq!(
            details.get("rescanErrorCode"),
            Some(&serde_json::json!("StaleState"))
        );

        assert!(handle.needs_recovery());
        let rec_state = handle.recovery_state();
        assert_eq!(
            rec_state.last_failed_op_id.as_deref(),
            Some("op-dual-failure")
        );
        assert!(rec_state.primary_error.is_some());
        assert!(rec_state.rescan_error.is_some());

        // 未恢复前必须拒绝后续写入
        let blocked_ran = Arc::new(AtomicBool::new(false));
        let blocked_ran_clone = Arc::clone(&blocked_ran);
        let blocked_err = handle
            .execute_write(
                WriteOpRequest::new("op-while-needs-recovery"),
                None,
                move |_ctx| async move {
                    blocked_ran_clone.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("write must be rejected while needs_recovery is true");
        assert_eq!(blocked_err.code, AppErrorCode::StaleState);
        assert!(!blocked_ran.load(Ordering::SeqCst));

        // 恢复 HEAD 后执行 recover_snapshot，清除 needs_recovery 并推进版本
        fs::rename(&head_bak, &head_path).expect("restore HEAD");
        let recovered = handle
            .recover_snapshot(None)
            .await
            .expect("recover_snapshot must succeed after HEAD restored");
        assert!(!handle.needs_recovery());
        assert!(recovered.state_version >= 2);

        // 2. 写成功但写后重扫失败：保留原 operation_id 且标记 needs_recovery
        let ok_rescan_err = handle
            .execute_write(
                WriteOpRequest::new("op-write-ok-rescan-fail"),
                None,
                |ctx| async move {
                    fs::rename(ctx.git_dir.join("HEAD"), ctx.git_dir.join("HEAD.bak"))
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Ok("primary-succeeded")
                },
            )
            .await
            .expect_err("write-ok + rescan-fail must fail and require recovery");
        assert_eq!(
            ok_rescan_err.operation_id.as_deref(),
            Some("op-write-ok-rescan-fail")
        );
        assert_eq!(
            ok_rescan_err
                .details
                .as_ref()
                .and_then(|d| d.get("writeSucceeded")),
            Some(&serde_json::json!(true))
        );
        assert!(handle.needs_recovery());

        fs::rename(&head_bak, &head_path).expect("restore HEAD again");
        let _ = handle
            .recover_snapshot(None)
            .await
            .expect("recover after write-ok rescan failure");
        assert!(!handle.needs_recovery());

        // 3. 单线程确定性 Future Drop：驱动闭包真实进入写临界区并暂存文件后立刻 Drop 该 Future，
        //    验证 Drop 守卫同步置 needs_recovery = true，随后 recover_snapshot 清除并看到部分写入
        let entered_drop = Arc::new(AtomicBool::new(false));
        let entered_drop_clone = Arc::clone(&entered_drop);
        {
            let mut drop_fut = std::pin::pin!(handle.execute_write::<(), _, _>(
                WriteOpRequest::new("op-dropped-mid-write"),
                None,
                move |ctx| async move {
                    fs::write(ctx.worktree_root.join("dropped_partial.txt"), "partial\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    run_git(&ctx.worktree_root, &["add", "dropped_partial.txt"]);
                    entered_drop_clone.store(true, Ordering::SeqCst);
                    std::future::pending::<()>().await;
                    Ok(())
                },
            ));
            std::future::poll_fn(|cx| match drop_fut.as_mut().poll(cx) {
                std::task::Poll::Ready(res) => {
                    panic!("execute_write unexpectedly finished before pending: {res:?}")
                }
                std::task::Poll::Pending => {
                    if entered_drop.load(Ordering::SeqCst) {
                        std::task::Poll::Ready(())
                    } else {
                        std::task::Poll::Pending
                    }
                }
            })
            .await;
        }
        assert!(
            handle.needs_recovery(),
            "Drop guard must synchronously mark needs_recovery before background task runs"
        );
        assert_eq!(
            handle.recovery_state().last_failed_op_id.as_deref(),
            Some("op-dropped-mid-write")
        );

        let recovered_drop = handle
            .recover_snapshot(None)
            .await
            .expect("recover_snapshot after Future drop");
        assert!(!handle.needs_recovery());
        assert!(has_file_path(&recovered_drop, "dropped_partial.txt"));
    });

    // 阶段 B：多线程 tokio::spawn + task.abort() 自动触发受监管终态重扫任务并广播最新快照
    let rt_multi = build_multi_thread_rt();
    rt_multi.block_on(async {
        let tmp = TestTempDir::new("p1-02-bg-abort-recovery");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        let mut rx = handle.subscribe();
        let entered = Arc::new(Notify::new());
        let entered_clone = Arc::clone(&entered);
        let writer_handle = Arc::clone(&handle);

        let write_task = tokio::spawn(async move {
            writer_handle
                .execute_write::<(), _, _>(
                    WriteOpRequest::new("op-aborted-bg"),
                    None,
                    move |ctx| async move {
                        fs::write(ctx.worktree_root.join("aborted_bg.txt"), "bg\n")
                            .map_err(|e| AppError::io_error(e.to_string()))?;
                        run_git(&ctx.worktree_root, &["add", "aborted_bg.txt"]);
                        entered_clone.notify_one();
                        std::future::pending::<()>().await;
                        Ok(())
                    },
                )
                .await
        });

        entered.notified().await;
        write_task.abort();
        let join_err = write_task.await.expect_err("aborted task must fail join");
        assert!(join_err.is_cancelled());

        // 独立受监管终态重扫任务应自动完成扫描、推进版本、清除 needs_recovery 并广播
        tokio::time::timeout(Duration::from_secs(5), rx.changed())
            .await
            .expect("supervised background recovery must broadcast within timeout")
            .expect("watch channel must stay open");
        let recovered = rx.borrow().clone();
        assert!(recovered.state_version > init_snap.state_version);
        assert!(recovered.index_version > init_snap.index_version);
        assert!(has_file_path(&recovered, "aborted_bg.txt"));
        assert!(!handle.needs_recovery());
    });
}

/// P1-04 & P1-07：持有 `watch::Receiver::borrow()` 同时调用 `current_versions()` 与并发发布绝不死锁，且监听器收到单调版本事件
#[test]
fn broadcast_avoids_lock_inversion_with_watch_borrow_and_notifies_listeners() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-04-07-broadcast");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new_shared(env_state.clone());

        let recorded_events = Arc::new(StdMutex::new(Vec::<RepoSnapshotUpdatedEvent>::new()));
        let recorded_clone = Arc::clone(&recorded_events);
        let listener_id = manager.register_version_listener(move |event| {
            lock_mutex(&recorded_clone).push(event);
        });

        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let forwarded_versions = Arc::new(StdMutex::new(Vec::<u64>::new()));
        let forwarded_clone = Arc::clone(&forwarded_versions);
        let forward_done = Arc::new(Notify::new());
        let forward_done_clone = Arc::clone(&forward_done);
        let forwarder = manager
            .spawn_version_forwarder(handle.repo_id(), move |event| {
                assert_eq!(event.state_version, event.snapshot.state_version);
                lock_mutex(&forwarded_clone).push(event.state_version);
                forward_done_clone.notify_one();
            })
            .expect("spawn_version_forwarder must succeed");

        // 制造外部变更并提前准备扫描结果
        let ticket = handle.begin_read_ticket();
        fs::write(repo_dir.join("lock-order.txt"), "check\n").expect("write file");
        let scan = crate::git::reader::scan_repo_snapshot(
            handle.repo_id(),
            handle.worktree_root(),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &env_state,
            None,
        )
        .await
        .expect("scan repo");

        let rx = handle.subscribe();
        let borrow_ready = Arc::new(Notify::new());
        let borrow_ready_tx = Arc::clone(&borrow_ready);
        let handle_for_sub = Arc::clone(&handle);

        // 订阅者线程持有 rx.borrow() 期间等待发布者推进状态锁到版本 2，再读取 current_versions()/latest_snapshot()：
        // 若发布者持 state 锁调用 send_replace() 此处必然死锁；释放 state 锁后再广播则立刻读取到版本 2 且无死锁
        let sub_thread = std::thread::spawn(move || {
            let borrowed = rx.borrow();
            assert_eq!(borrowed.state_version, init_snap.state_version);
            borrow_ready_tx.notify_one();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            let mut versions = handle_for_sub.current_versions();
            while versions.0 < 2 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
                versions = handle_for_sub.current_versions();
            }
            let latest = handle_for_sub.latest_snapshot();
            drop(borrowed);
            (versions, latest.state_version)
        });

        borrow_ready.notified().await;
        let handle_for_pub = Arc::clone(&handle);
        let pub_task = tokio::spawn(async move {
            handle_for_pub
                .try_commit_read_scan(ticket, scan)
                .expect("commit read scan")
        });

        let commit_out = tokio::time::timeout(Duration::from_secs(5), pub_task)
            .await
            .expect("publisher must not deadlock with watch::Receiver::borrow()")
            .expect("join publisher");
        assert!(commit_out.applied);
        assert_eq!(commit_out.snapshot.state_version, 2);

        let (sub_versions, sub_latest_ver) = sub_thread.join().expect("join subscriber thread");
        assert_eq!(sub_versions.0, 2);
        assert_eq!(sub_latest_ver, 2);

        tokio::time::timeout(Duration::from_secs(3), forward_done.notified())
            .await
            .expect("version forwarder must receive update");
        assert_eq!(*lock_mutex(&forwarded_versions), vec![2]);

        {
            let events = lock_mutex(&recorded_events);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].repo_id, handle.repo_id());
            assert_eq!(events[0].state_version, 2);
            assert_eq!(events[0].index_version, 1);
        }

        assert!(manager.unregister_version_listener(listener_id));
        assert!(!manager.unregister_version_listener(listener_id));
        forwarder.abort();
    });
}

/// P1-05：两次外部变化导致并发读取逆序返回，即使较新读 T2 内容无变化未推高 epoch，早发迟到读 T1 仍必须被拒收
#[test]
fn concurrent_reads_returning_out_of_order_reject_older_read_even_when_newer_unchanged() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-05-out-of-order-reads");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new_shared(env_state.clone());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert_eq!(init_snap.state_version, 1);
        assert!(init_snap.files.is_empty());

        // 外部变化 1：新增临时文件，并发读 T1 启动并扫描到该文件
        let temp_file = repo_dir.join("ephemeral.txt");
        fs::write(&temp_file, "transient\n").expect("write ephemeral");
        let ticket_1 = handle.begin_read_ticket();
        let scan_1 = crate::git::reader::scan_repo_snapshot(
            handle.repo_id(),
            handle.worktree_root(),
            ticket_1.captured_state_version,
            ticket_1.captured_index_version,
            &env_state,
            None,
        )
        .await
        .expect("scan T1");
        assert!(has_file_path(&scan_1.snapshot, "ephemeral.txt"));

        // 外部变化 2：删除临时文件，工作区恢复干净（与缓存 v1 内容一致），后发读 T2 启动并先完成
        fs::remove_file(&temp_file).expect("remove ephemeral");
        let ticket_2 = handle.begin_read_ticket();
        assert!(ticket_2.read_seq > ticket_1.read_seq);
        assert_eq!(ticket_2.captured_epoch, ticket_1.captured_epoch);

        let scan_2 = crate::git::reader::scan_repo_snapshot(
            handle.repo_id(),
            handle.worktree_root(),
            ticket_2.captured_state_version,
            ticket_2.captured_index_version,
            &env_state,
            None,
        )
        .await
        .expect("scan T2");
        assert!(scan_2.snapshot.files.is_empty());

        // T2 先提交：内容无变化，不推进 state_version / publish_epoch，但必须记录 latest_completed_read_seq = ticket_2.read_seq
        let out_2 = handle
            .try_commit_read_scan(ticket_2, scan_2)
            .expect("T2 commit");
        assert!(!out_2.applied);
        assert!(!out_2.rejected_as_stale);
        assert_eq!(out_2.snapshot.state_version, 1);

        // T1 迟到提交：尽管 captured_epoch 仍等于 publish_epoch，但 read_seq <= latest_completed_read_seq，必须拒收
        let out_1 = handle
            .try_commit_read_scan(ticket_1, scan_1)
            .expect("T1 late commit");
        assert!(!out_1.applied);
        assert!(out_1.rejected_as_stale);
        assert_eq!(out_1.snapshot.state_version, 1);
        assert!(
            handle.latest_snapshot().files.is_empty(),
            "stale T1 must not resurrect removed ephemeral.txt"
        );
    });
}

/// P1-06 & P2-01：同一已修改文件连续编辑内容必须持续推进 `state_version` 且不虚增 `index_version`
#[test]
fn consecutive_edits_to_same_modified_file_advance_state_version_without_index_bump() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-06-consecutive-edits");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let snap_1 = manager.open_repo(&repo_dir, None).await.expect("open repo");
        assert_eq!(snap_1.state_version, 1);
        assert_eq!(snap_1.index_version, 1);

        // 第一次编辑 README.md：Unmodified -> Modified，state_version 1 -> 2，index_version 保持 1
        fs::write(repo_dir.join("README.md"), "first edit content\n")
            .expect("first edit to README.md");
        let snap_2 = manager
            .get_snapshot(&snap_1.repo_id, None)
            .await
            .expect("snapshot after edit 1");
        assert_eq!(snap_2.state_version, 2);
        assert_eq!(snap_2.index_version, 1);
        let entry_2 = find_file(&snap_2, "README.md").expect("README.md modified");
        assert_eq!(entry_2.worktree_status, FileChangeStatus::Modified);

        // 第二次编辑同一 README.md（路径与 Modified 状态均不变，Index 不变）：
        // worktree_fingerprint 发生变化，state_version 必须推进到 3，index_version 仍为 1
        fs::write(
            repo_dir.join("README.md"),
            "second edit with completely new diff payload\n",
        )
        .expect("second edit to README.md");
        let snap_3 = manager
            .get_snapshot(&snap_1.repo_id, None)
            .await
            .expect("snapshot after edit 2");
        assert_eq!(snap_3.state_version, 3);
        assert_eq!(snap_3.index_version, 1);
        let entry_3 = find_file(&snap_3, "README.md").expect("README.md still modified");
        assert_eq!(entry_3.worktree_status, FileChangeStatus::Modified);

        // 无进一步编辑时保持稳定，不虚增版本号
        let snap_steady = manager
            .get_snapshot(&snap_1.repo_id, None)
            .await
            .expect("steady snapshot");
        assert_eq!(snap_steady.state_version, 3);
        assert_eq!(snap_steady.index_version, 1);
    });
}

/// 10B P0-02：`.git` 指针文件指向含尾随空格的真实 `gitdir` 目录名时，规范身份解析与打开仓库必须完整保留尾随空格
#[test]
fn resolve_canonical_repo_paths_preserves_trailing_space_gitdir_pointer() {
    if std::env::consts::OS == "windows" {
        return;
    }
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p0-02-trailing-space-gitdir");
        let worktree = tmp.path().join("repo-wt");
        let separate_git_dir = tmp.path().join("sep-gitdir ");
        init_separate_git_dir_repo(&worktree, &separate_git_dir);

        let dot_git_raw = fs::read(worktree.join(".git")).expect("read .git pointer file");
        assert!(
            dot_git_raw
                .windows(b"sep-gitdir ".len())
                .any(|w| w == b"sep-gitdir "),
            ".git pointer should retain trailing space in gitdir path"
        );

        let canonical = resolve_canonical_repo_paths(&worktree)
            .expect("resolve_canonical_repo_paths must preserve trailing spaces in gitdir");
        let expected_git =
            fs::canonicalize(&separate_git_dir).expect("canonicalize trailing-space gitdir");
        assert_eq!(canonical.git_dir, expected_git);
        assert_eq!(canonical.common_dir, expected_git);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, snap) = manager
            .open_repo_handle(&worktree, None)
            .await
            .expect("open repo with trailing-space gitdir must succeed");
        assert_eq!(handle.git_dir(), expected_git.as_path());
        assert_eq!(snap.head_kind, HeadKind::Normal);
        assert!(snap.head_oid.is_some());
    });
}

/// P1-02：所有扫描与发布入口（首次打开、try_commit_read_scan、写前盘面同步、写后重扫与恢复扫描）
/// 在发布快照前均必须执行实时规范身份复核，杜绝扫描后 `.git` 漂移的快照被发布或广播
#[test]
fn all_publish_entries_reject_post_scan_identity_drift_before_publishing() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-02-all-publish-entries-drift");
        let repo_a = tmp.path().join("repo-a-wt");
        let gitdir_a = tmp.path().join("repo-a-gitdir");
        let repo_b = tmp.path().join("repo-b");
        init_separate_git_dir_repo(&repo_a, &gitdir_a);
        init_test_repo(&repo_b);

        let pointer_a = format!(
            "gitdir: {}\n",
            fs::canonicalize(&gitdir_a)
                .expect("canonical gitdir A")
                .display()
        );
        let pointer_b = format!(
            "gitdir: {}\n",
            fs::canonicalize(repo_b.join(".git"))
                .expect("canonical gitdir B")
                .display()
        );

        let env_state = EnvFixState::new();
        let manager = RepoManager::new_shared(env_state.clone());

        // 1. 首次打开：扫描完成后、发布句柄前 `.git` 漂移到仓 B -> 返回 StaleState 且注册表不残留句柄
        let dot_git_open = repo_a.join(".git");
        let ptr_b_open = pointer_b.clone();
        let open_err = manager
            .open_repo_handle_internal(
                &repo_a,
                None,
                Some(Box::new(move || {
                    fs::write(&dot_git_open, &ptr_b_open)
                        .expect("drift .git pointer during initial open");
                })),
            )
            .await
            .expect_err("initial open must reject post-scan identity drift before publish");
        assert_eq!(open_err.code, AppErrorCode::StaleState);
        assert!(
            manager.list_open_repo_ids().is_empty(),
            "drifted initial open must not register a RepoHandle"
        );

        // 恢复仓 A `.git` 指针后正常打开句柄
        fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
        let (handle, snap_v1) = manager
            .open_repo_handle(&repo_a, None)
            .await
            .expect("open repo A cleanly");
        assert_eq!(snap_v1.state_version, 1);

        // 2. 直接调用 `try_commit_read_scan`：扫描期间正常，提交前 `.git` 漂移 -> 返回 StaleState 且不升版
        fs::write(repo_a.join("direct_commit.txt"), "changed\n").expect("write direct_commit.txt");
        let ticket = handle.begin_read_ticket();
        let valid_scan = crate::git::reader::scan_repo_snapshot(
            handle.repo_id(),
            handle.worktree_root(),
            ticket.captured_state_version,
            ticket.captured_index_version,
            &env_state,
            None,
        )
        .await
        .expect("scan repo A before drift");
        fs::write(repo_a.join(".git"), &pointer_b).expect("drift before try_commit_read_scan");
        let commit_err = handle
            .try_commit_read_scan(ticket, valid_scan)
            .expect_err("try_commit_read_scan must reject drifted live worktree identity");
        assert_eq!(commit_err.code, AppErrorCode::StaleState);
        assert_eq!(handle.current_versions(), (1, 1));
        assert!(!has_file_path(
            &handle.latest_snapshot(),
            "direct_commit.txt"
        ));

        // 3. 写前盘面同步（`sync_disk_state_before_write`）：外部先 `git add` 触发同步扫描，
        //    扫描完成后、发布前 `.git` 漂移 -> 返回 StaleState，写闭包绝不执行，版本不推进
        fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
        run_git(&repo_a, &["add", "direct_commit.txt"]);
        let dot_git_sync = repo_a.join(".git");
        let ptr_b_sync = pointer_b.clone();
        let sync_closure_ran = Arc::new(AtomicBool::new(false));
        let sync_closure_flag = Arc::clone(&sync_closure_ran);
        let sync_err = handle
            .execute_write_internal(
                WriteOpRequest::new("op-p1-02-sync-drift"),
                None,
                move |_ctx| async move {
                    sync_closure_flag.store(true, Ordering::SeqCst);
                    Ok(())
                },
                Some(Box::new(move || {
                    fs::write(&dot_git_sync, &ptr_b_sync)
                        .expect("drift .git pointer after pre-write sync scan");
                })),
                None,
            )
            .await
            .expect_err("pre-write sync must reject post-scan identity drift before publish");
        assert_eq!(sync_err.code, AppErrorCode::StaleState);
        assert_eq!(
            sync_err.operation_id.as_deref(),
            Some("op-p1-02-sync-drift")
        );
        assert!(
            !sync_closure_ran.load(Ordering::SeqCst),
            "write closure must not execute when pre-write sync detects drift"
        );
        assert_eq!(handle.current_versions(), (1, 1));

        // 4. 写后重扫（`execute_write`）：写入完成后重扫完毕、发布前 `.git` 漂移 -> 返回 StaleState，
        //    标记 `needs_recovery = true`，绝不发布漂移快照
        fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
        let synced_snap = handle
            .refresh_snapshot(None)
            .await
            .expect("sync repo A snapshot before post-write test");
        let versions_before_write = handle.current_versions();
        let dot_git_rescan = repo_a.join(".git");
        let ptr_b_rescan = pointer_b.clone();
        let rescan_err = handle
            .execute_write_internal(
                WriteOpRequest::new("op-p1-02-rescan-drift").with_expected_versions(
                    Some(synced_snap.state_version),
                    Some(synced_snap.index_version),
                ),
                None,
                |ctx| async move {
                    fs::write(ctx.worktree_root.join("post_write.txt"), "written\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Ok(())
                },
                None,
                Some(Box::new(move || {
                    fs::write(&dot_git_rescan, &ptr_b_rescan)
                        .expect("drift .git pointer after post-write rescan");
                })),
            )
            .await
            .expect_err("post-write rescan must reject post-scan identity drift before publish");
        assert_eq!(rescan_err.code, AppErrorCode::StaleState);
        assert!(
            handle.needs_recovery(),
            "post-write rescan identity drift must mark needs_recovery"
        );
        assert_eq!(handle.current_versions(), versions_before_write);
        assert!(!has_file_path(&handle.latest_snapshot(), "post_write.txt"));

        // 5. 恢复扫描（`recover_snapshot_locked`）：恢复扫描完成后、发布前 `.git` 漂移 -> 返回 StaleState，
        //    保持 `needs_recovery = true` 且记录 `rescan_error`，绝不清除恢复标记或发布漂移快照
        fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer for recovery");
        let dot_git_recover = repo_a.join(".git");
        let ptr_b_recover = pointer_b.clone();
        let recover_err = {
            let _write_guard = handle.coordinator.write_mutex.lock().await;
            handle
                .recover_snapshot_locked_with_post_scan_hook(
                    None,
                    Some(Box::new(move || {
                        fs::write(&dot_git_recover, &ptr_b_recover)
                            .expect("drift .git pointer after recovery scan");
                    })),
                )
                .await
                .expect_err("recovery scan must reject post-scan identity drift before publish")
        };
        assert_eq!(recover_err.code, AppErrorCode::StaleState);
        assert!(
            handle.needs_recovery(),
            "drifted recovery scan must keep needs_recovery = true"
        );
        assert!(
            handle.recovery_state().rescan_error.is_some(),
            "drifted recovery scan must record rescan_error"
        );
        assert_eq!(handle.current_versions(), versions_before_write);

        // 最终恢复真实 `.git` 指针后正常恢复扫描必须成功收口
        fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer cleanly");
        let recovered = handle
            .recover_snapshot(None)
            .await
            .expect("clean recovery scan must succeed");
        assert!(!handle.needs_recovery());
        assert!(recovered.state_version > versions_before_write.0);
        assert!(has_file_path(&recovered, "post_write.txt"));
    });
}

/// 11A.1 b01：多仓隔离、符号链接/子目录别名聚焦去重、窗口标签防冲突与 linked worktree 独立身份
#[test]
fn b01_multi_repo_isolation_alias_dedup_and_linked_worktree_independence() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("b01-multi-repo-isolation");
        let data_dir = tmp.path().join("app-data");
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_test_repo(&repo_a);
        init_test_repo(&repo_b);

        let sub_a = repo_a.join("src").join("nested");
        fs::create_dir_all(&sub_a).expect("create repo A subdir");

        let symlink_a = tmp.path().join("repo-a-symlink");
        let symlink_created = create_dir_symlink(&repo_a, &symlink_a).is_ok();
        if platform::current_platform() != PlatformTarget::Windows {
            assert!(symlink_created, "POSIX symlink alias must succeed");
        }

        let linked_wt = tmp.path().join("repo-a-linked-wt");
        let linked_wt_str = linked_wt.to_string_lossy().into_owned();
        run_git(
            &repo_a,
            &["worktree", "add", "-b", "feat/linked-b01", &linked_wt_str],
        );

        let manager = RepoManager::with_data_dir(&data_dir);

        // 1. 首次打开仓 A -> OpenedNew 并采用空闲 preferred_window_label
        let open_a = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-repo-a".to_string()),
                request_id: "req-b01-open-a".to_string(),
            })
            .await
            .expect("open repo A must succeed");
        assert_eq!(open_a.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(open_a.window_label, "win-repo-a");
        assert!(open_a.snapshot.is_some());
        assert_eq!(
            manager.window_label_for_repo(&open_a.repo_id).as_deref(),
            Some("win-repo-a")
        );

        // 2. 通过子目录与符号链接别名再次打开仓 A -> FocusedExisting 且聚焦同一窗口与 repo_id
        let focus_sub = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: sub_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-should-not-open".to_string()),
                request_id: "req-b01-focus-sub".to_string(),
            })
            .await
            .expect("focus repo A via subdir must succeed");
        assert_eq!(focus_sub.outcome, WindowFocusOutcome::FocusedExisting);
        assert_eq!(focus_sub.window_label, "win-repo-a");
        assert_eq!(focus_sub.repo_id, open_a.repo_id);
        assert_eq!(
            focus_sub.canonical_worktree_path,
            open_a.canonical_worktree_path
        );
        assert_eq!(
            focus_sub.canonical_git_dir_path,
            open_a.canonical_git_dir_path
        );
        assert!(focus_sub.snapshot.is_some());

        if symlink_created {
            let focus_link = manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: symlink_a.to_string_lossy().into_owned(),
                    preferred_window_label: None,
                    request_id: "req-b01-focus-link".to_string(),
                })
                .await
                .expect("focus repo A via symlink must succeed");
            assert_eq!(focus_link.outcome, WindowFocusOutcome::FocusedExisting);
            assert_eq!(focus_link.window_label, "win-repo-a");
            assert_eq!(focus_link.repo_id, open_a.repo_id);
            assert!(focus_link.snapshot.is_some());
        }

        // 3. 打开仓 B 时传入已被占用的 preferred_window_label -> 自动分配不冲突的新窗口标签
        let open_b = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_b.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-repo-a".to_string()),
                request_id: "req-b01-open-b".to_string(),
            })
            .await
            .expect("open repo B must succeed");
        assert_eq!(open_b.outcome, WindowFocusOutcome::OpenedNew);
        assert_ne!(open_b.repo_id, open_a.repo_id);
        assert_ne!(open_b.window_label, open_a.window_label);
        assert!(open_b.snapshot.is_some());

        // 4. 打开 linked worktree -> 共享 common gitdir 但保持独立 repo_id 与独立窗口，互不覆盖
        let open_wt = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: linked_wt.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-linked-wt".to_string()),
                request_id: "req-b01-open-wt".to_string(),
            })
            .await
            .expect("open linked worktree must succeed");
        assert_eq!(open_wt.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(open_wt.window_label, "win-linked-wt");
        assert_ne!(open_wt.repo_id, open_a.repo_id);
        assert_ne!(open_wt.repo_id, open_b.repo_id);
        assert_ne!(
            open_wt.canonical_worktree_path,
            open_a.canonical_worktree_path
        );
        assert_ne!(
            open_wt.canonical_git_dir_path,
            open_a.canonical_git_dir_path
        );
        assert!(open_wt.snapshot.is_some());
        assert!(manager
            .get_handle(&open_wt.repo_id)
            .expect("linked worktree handle")
            .is_linked_worktree());

        assert_eq!(manager.list_open_repo_ids().len(), 3);
        assert_eq!(
            manager.window_label_for_repo(&open_a.repo_id).as_deref(),
            Some("win-repo-a")
        );
        assert_eq!(
            manager.window_label_for_repo(&open_b.repo_id).as_deref(),
            Some(open_b.window_label.as_str())
        );
        assert_eq!(
            manager.window_label_for_repo(&open_wt.repo_id).as_deref(),
            Some("win-linked-wt")
        );
    });
}

/// 11A.1 b01：并发打开保留位命中 `ReservedConcurrent` 与任务取消/失败后 RAII 守卫清理无僵尸条目
#[test]
fn b01_concurrent_open_reservation_and_failure_cleanup_leave_no_zombie() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("b01-concurrent-reservation");
        let data_dir = tmp.path().join("app-data");
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        let non_git = tmp.path().join("not-a-repo");
        init_test_repo(&repo_a);
        init_test_repo(&repo_b);
        fs::create_dir_all(&non_git).expect("create plain dir");
        let sub_a = repo_a.join("subdir");
        fs::create_dir_all(&sub_a).expect("create subdir");

        let manager = Arc::new(RepoManager::with_data_dir(&data_dir));

        // 1. 确定性并发打开同一仓库（通过子目录别名）：第二个并发请求必须复用保留位返回 ReservedConcurrent
        let reserved_entered = Arc::new(Notify::new());
        let release_open = Arc::new(Notify::new());
        let entered_clone = Arc::clone(&reserved_entered);
        let release_clone = Arc::clone(&release_open);
        let mgr_t1 = Arc::clone(&manager);
        let repo_a_str = repo_a.to_string_lossy().into_owned();

        let first_task = tokio::spawn(async move {
            mgr_t1
                .focus_or_open_repo_with_hook(
                    WindowFocusRequest {
                        path: repo_a_str,
                        preferred_window_label: Some("win-concurrent-a".to_string()),
                        request_id: "req-conc-1".to_string(),
                    },
                    Some(move || async move {
                        entered_clone.notify_one();
                        release_clone.notified().await;
                    }),
                )
                .await
        });

        reserved_entered.notified().await;

        let concurrent_resp = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: sub_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-concurrent-other".to_string()),
                request_id: "req-conc-2".to_string(),
            })
            .await
            .expect("concurrent request on reserved repo must succeed with ReservedConcurrent");
        assert_eq!(
            concurrent_resp.outcome,
            WindowFocusOutcome::ReservedConcurrent
        );
        assert_eq!(concurrent_resp.window_label, "win-concurrent-a");
        assert!(concurrent_resp.snapshot.is_none());

        // 另一不同仓库请求同一预留窗口标签也不得抢占进行中的保留标签
        release_open.notify_one();
        let first_resp = first_task
            .await
            .expect("join first task")
            .expect("first open must succeed");
        assert_eq!(first_resp.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(first_resp.window_label, "win-concurrent-a");
        assert_eq!(first_resp.repo_id, concurrent_resp.repo_id);
        assert!(first_resp.snapshot.is_some());

        // 打开完成后再次请求收敛为 FocusedExisting
        let focused_resp = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: sub_a.to_string_lossy().into_owned(),
                preferred_window_label: None,
                request_id: "req-conc-3".to_string(),
            })
            .await
            .expect("post-open focus must succeed");
        assert_eq!(focused_resp.outcome, WindowFocusOutcome::FocusedExisting);
        assert_eq!(focused_resp.window_label, "win-concurrent-a");
        assert!(focused_resp.snapshot.is_some());

        // 2. 在持保留位期间中止任务（Future Drop），RAII 守卫必须回收保留位与预留窗口标签
        let abort_entered = Arc::new(Notify::new());
        let abort_entered_clone = Arc::clone(&abort_entered);
        let mgr_abort = Arc::clone(&manager);
        let repo_b_str = repo_b.to_string_lossy().into_owned();
        let aborted_task = tokio::spawn(async move {
            mgr_abort
                .focus_or_open_repo_with_hook(
                    WindowFocusRequest {
                        path: repo_b_str,
                        preferred_window_label: Some("win-reclaim-b".to_string()),
                        request_id: "req-abort-b".to_string(),
                    },
                    Some(move || async move {
                        abort_entered_clone.notify_one();
                        std::future::pending::<()>().await;
                    }),
                )
                .await
        });

        abort_entered.notified().await;
        aborted_task.abort();
        let join_err = aborted_task.await.expect_err("aborted task must fail join");
        assert!(join_err.is_cancelled());

        // 保留位与标签已彻底回收：重试同一仓与同一 preferred_window_label 应正常返回 OpenedNew
        let retried_b = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_b.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-reclaim-b".to_string()),
                request_id: "req-retry-b".to_string(),
            })
            .await
            .expect("retry after aborted reservation must succeed");
        assert_eq!(retried_b.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(retried_b.window_label, "win-reclaim-b");
        assert!(retried_b.snapshot.is_some());

        // 3. 非法目录打开失败不登记窗口与最近记录
        let bad_err = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: non_git.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-invalid".to_string()),
                request_id: "req-bad-path".to_string(),
            })
            .await
            .expect_err("non-git path must fail");
        assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
        assert_eq!(manager.list_open_repo_ids().len(), 2);
    });
}

/// 11A.1 b01：关闭窗口按引用计数释放 watcher 订阅、图片预览与仓库句柄，且绝不影响其他已打开兄弟仓
#[test]
fn b01_release_window_and_close_releases_watcher_without_affecting_sibling_repos() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("b01-release-sibling");
        let data_dir = tmp.path().join("app-data");
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_test_repo(&repo_a);
        init_test_repo(&repo_b);

        let manager = RepoManager::with_data_dir(&data_dir);
        let resp_a = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-sib-a".to_string()),
                request_id: "req-sib-a".to_string(),
            })
            .await
            .expect("open repo A");
        let resp_b = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_b.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-sib-b".to_string()),
                request_id: "req-sib-b".to_string(),
            })
            .await
            .expect("open repo B");

        let handle_a = manager.get_handle(&resp_a.repo_id).expect("handle A");
        let handle_b = manager.get_handle(&resp_b.repo_id).expect("handle B");

        // 在共享 watcher 注册表为两仓分别启动定向监听
        let watch_cfg = crate::watcher::WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(50),
            max_debounce_wait: Duration::from_millis(200),
            storm_coalesce_threshold: 8,
        };
        let watcher_registry = crate::watcher::RepoWatcherRegistry::shared();
        let watcher_a = watcher_registry
            .watch_repo(Arc::clone(&handle_a), watch_cfg.clone())
            .expect("watch repo A");
        let watcher_b = watcher_registry
            .watch_repo(Arc::clone(&handle_b), watch_cfg)
            .expect("watch repo B");
        assert!(watcher_a.is_running());
        assert!(watcher_b.is_running());

        // 同一仓库绑定第二个窗口：释放第一个窗口时因仍被引用，绝不关闭仓库或停 watcher
        manager.bind_window_repo("win-sib-a-2", &resp_a.repo_id);
        assert_eq!(
            manager.release_window_and_close_if_unreferenced("win-sib-a"),
            None
        );
        assert!(manager.get_handle(&resp_a.repo_id).is_ok());
        assert_eq!(
            manager.window_label_for_repo(&resp_a.repo_id).as_deref(),
            Some("win-sib-a-2")
        );
        assert!(watcher_a.is_running());

        // 释放最后一个引用仓 A 的窗口：关闭仓 A、停 watcher A，并返回 Some(repo_a_id)
        assert_eq!(
            manager.release_window_and_close_if_unreferenced("win-sib-a-2"),
            Some(resp_a.repo_id.clone())
        );
        assert!(manager.get_handle(&resp_a.repo_id).is_err());
        assert_eq!(manager.window_label_for_repo(&resp_a.repo_id), None);
        assert!(watcher_registry.get_watcher(&resp_a.repo_id).is_none());
        assert!(!watcher_a.is_running());

        // 兄弟仓 B 与其窗口绑定、watcher 订阅必须完全不受影响
        assert!(manager.get_handle(&resp_b.repo_id).is_ok());
        assert_eq!(
            manager.window_label_for_repo(&resp_b.repo_id).as_deref(),
            Some("win-sib-b")
        );
        assert!(watcher_registry.get_watcher(&resp_b.repo_id).is_some());
        assert!(watcher_b.is_running());

        // 测试 unbind_window 仅解绑不关仓
        assert_eq!(
            manager.unbind_window("win-sib-b").as_deref(),
            Some(resp_b.repo_id.as_str())
        );
        assert_eq!(manager.unbind_window("win-sib-b"), None);
        assert!(manager.get_handle(&resp_b.repo_id).is_ok());

        // 重新绑定并最终释放仓 B 清理共享 watcher
        manager.bind_window_repo("win-sib-b", &resp_b.repo_id);
        assert_eq!(
            manager.release_window_and_close_if_unreferenced("win-sib-b"),
            Some(resp_b.repo_id.clone())
        );
        assert!(!watcher_b.is_running());
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

/// 11A.1 b01：书签/分组/最近列表完整变更、规范路径去重、防循环、摘要填充（含分叉/脏状态/FETCH_HEAD）、Q11 隔离与重启重载
#[test]
fn b01_bookmarks_folders_recents_persistence_reload_and_summaries() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("b01-bookmarks-persistence");
        let data_dir = tmp.path().join("app-data-dir");
        let bare_remote = tmp.path().join("remote.git");
        let repo_a = tmp.path().join("repo-a");
        let repo_peer = tmp.path().join("repo-peer");
        let repo_b = tmp.path().join("repo-b");
        let non_git = tmp.path().join("plain-folder");
        fs::create_dir_all(&bare_remote).expect("create bare remote dir");
        fs::create_dir_all(&non_git).expect("create plain dir");

        // 构造带远端、1 ahead / 1 behind 分叉、FETCH_HEAD 与脏工作区的真实仓库 A
        run_git(&bare_remote, &["init", "--bare", "-b", "main"]);
        init_test_repo(&repo_a);
        init_test_repo(&repo_b);

        let bare_str = bare_remote.to_string_lossy().into_owned();
        run_git(&repo_a, &["remote", "add", "origin", &bare_str]);
        run_git(&repo_a, &["push", "-u", "origin", "main"]);

        let peer_str = repo_peer.to_string_lossy().into_owned();
        run_git(tmp.path(), &["clone", &bare_str, &peer_str]);
        run_git(&repo_peer, &["config", "user.name", "Peer Dev"]);
        run_git(&repo_peer, &["config", "user.email", "peer@turret.local"]);
        fs::write(repo_peer.join("peer.txt"), "from peer\n").expect("write peer file");
        run_git(&repo_peer, &["add", "peer.txt"]);
        run_git(&repo_peer, &["commit", "-m", "peer commit"]);
        run_git(&repo_peer, &["push", "origin", "main"]);

        fs::write(repo_a.join("local.txt"), "local ahead\n").expect("write local ahead file");
        run_git(&repo_a, &["add", "local.txt"]);
        run_git(&repo_a, &["commit", "-m", "local ahead commit"]);
        run_git(&repo_a, &["fetch", "origin"]);
        fs::write(repo_a.join("README.md"), "dirty edit\n").expect("dirty README.md");

        let symlink_a = tmp.path().join("link-repo-a");
        let symlink_created = create_dir_symlink(&repo_a, &symlink_a).is_ok();
        let linked_wt = tmp.path().join("repo-a-wt");
        let linked_wt_str = linked_wt.to_string_lossy().into_owned();
        run_git(
            &repo_a,
            &["worktree", "add", "-b", "feat/bm-wt", &linked_wt_str],
        );

        let manager1 = RepoManager::with_data_dir(&data_dir);

        // 1. 初始列表为空且不提前落盘
        let initial = manager1.list_bookmarks().expect("list empty bookmarks");
        assert_eq!(initial.schema_version, 1);
        assert!(initial.folders.is_empty());
        assert!(initial.bookmarks.is_empty());
        assert!(initial.recents.is_empty());
        assert!(!data_dir.join("bookmarks.json").exists());

        // 2. 创建父子文件夹并校验不存在父目录报错
        let after_f1 = manager1
            .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                name: "Work".to_string(),
                parent_id: None,
            })
            .expect("create Work folder");
        assert_eq!(after_f1.folders.len(), 1);
        let folder_work_id = after_f1.folders[0].id.clone();

        let after_f2 = manager1
            .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                name: "Open Source".to_string(),
                parent_id: Some(folder_work_id.clone()),
            })
            .expect("create child folder");
        assert_eq!(after_f2.folders.len(), 2);
        let folder_oss_id = after_f2.folders[1].id.clone();
        assert_eq!(
            after_f2.folders[1].parent_id.as_deref(),
            Some(folder_work_id.as_str())
        );

        let bad_parent_err = manager1
            .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                name: "Broken".to_string(),
                parent_id: Some("folder-missing".to_string()),
            })
            .expect_err("missing parent folder must fail");
        assert_eq!(bad_parent_err.code, AppErrorCode::InvalidInput);

        // 3. 添加书签、规范路径去重（含符号链接/子目录）、linked worktree 独立保留、非法目录不留假书签
        let after_bm_a = manager1
            .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                name: "Repo A".to_string(),
                worktree_path: repo_a.to_string_lossy().into_owned(),
                folder_id: Some(folder_work_id.clone()),
            })
            .expect("add bookmark A");
        assert_eq!(after_bm_a.bookmarks.len(), 1);
        let bm_a_id = after_bm_a.bookmarks[0].id.clone();

        let dedup_alias_path = if symlink_created {
            symlink_a.clone()
        } else {
            repo_a.join(".")
        };
        let after_dedup = manager1
            .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                name: "Repo A Updated".to_string(),
                worktree_path: dedup_alias_path.to_string_lossy().into_owned(),
                folder_id: Some(folder_oss_id.clone()),
            })
            .expect("duplicate canonical bookmark must upsert");
        assert_eq!(
            after_dedup.bookmarks.len(),
            1,
            "canonical alias must deduplicate onto existing bookmark"
        );
        assert_eq!(after_dedup.bookmarks[0].id, bm_a_id);
        assert_eq!(after_dedup.bookmarks[0].name, "Repo A Updated");
        assert_eq!(
            after_dedup.bookmarks[0].folder_id.as_deref(),
            Some(folder_oss_id.as_str())
        );

        let after_bm_wt = manager1
            .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                name: "Repo A Linked WT".to_string(),
                worktree_path: linked_wt.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .expect("add linked worktree bookmark");
        assert_eq!(after_bm_wt.bookmarks.len(), 2);
        let bm_wt_id = after_bm_wt.bookmarks[1].id.clone();

        let fake_err = manager1
            .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                name: "Not Git".to_string(),
                worktree_path: non_git.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .expect_err("adding non-git directory must fail without fake bookmark");
        assert_eq!(fake_err.code, AppErrorCode::InvalidInput);

        let after_bm_b = manager1
            .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                name: "Repo B".to_string(),
                worktree_path: repo_b.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .expect("add bookmark B");
        assert_eq!(after_bm_b.bookmarks.len(), 3);
        let bm_b_id = after_bm_b.bookmarks[2].id.clone();

        // 4. 重命名文件夹、更新书签、批量重排
        let after_rename = manager1
            .mutate_bookmarks(BookmarkMutationRequest::RenameFolder {
                folder_id: folder_work_id.clone(),
                name: "Workspaces".to_string(),
            })
            .expect("rename folder");
        assert_eq!(after_rename.folders[0].name, "Workspaces");

        let after_update = manager1
            .mutate_bookmarks(BookmarkMutationRequest::UpdateBookmark {
                bookmark_id: bm_b_id.clone(),
                name: "Repo B Main".to_string(),
                folder_id: Some(folder_oss_id.clone()),
            })
            .expect("update bookmark B");
        let updated_b = after_update
            .bookmarks
            .iter()
            .find(|b| b.id == bm_b_id)
            .expect("find bookmark B");
        assert_eq!(updated_b.name, "Repo B Main");
        assert_eq!(updated_b.folder_id.as_deref(), Some(folder_oss_id.as_str()));

        let after_reorder = manager1
            .mutate_bookmarks(BookmarkMutationRequest::Reorder {
                folder_ids: vec![folder_oss_id.clone(), folder_work_id.clone()],
                bookmark_ids: vec![bm_b_id.clone(), bm_a_id.clone()],
            })
            .expect("reorder folders and bookmarks");
        assert_eq!(after_reorder.folders[0].id, folder_oss_id);
        assert_eq!(after_reorder.folders[0].sort_order, 0);
        assert_eq!(after_reorder.folders[1].id, folder_work_id);
        assert_eq!(after_reorder.folders[1].sort_order, 1);
        assert_eq!(after_reorder.bookmarks[0].id, bm_b_id);
        assert_eq!(after_reorder.bookmarks[1].id, bm_a_id);
        assert_eq!(after_reorder.bookmarks[2].id, bm_wt_id);

        // 5. 打开仓 A 与仓 B 记录最近列表并核对实时摘要（headRef / ahead / behind / diverged / dirty / lastFetchTimestampMs）
        let open_a = manager1
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-bm-a".to_string()),
                request_id: "req-bm-open-a".to_string(),
            })
            .await
            .expect("open repo A");
        let open_b = manager1
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_b.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-bm-b".to_string()),
                request_id: "req-bm-open-b".to_string(),
            })
            .await
            .expect("open repo B");

        let live_store = manager1.list_bookmarks().expect("list enriched bookmarks");
        assert_eq!(live_store.recents.len(), 2);
        assert_eq!(
            live_store.recents[0].canonical_git_dir_path,
            open_b.canonical_git_dir_path
        );
        assert_eq!(
            live_store.recents[1].canonical_git_dir_path,
            open_a.canonical_git_dir_path
        );
        assert!(live_store.recents[0].last_opened_at_ms > live_store.recents[1].last_opened_at_ms);

        let bm_a_summary = live_store
            .bookmarks
            .iter()
            .find(|b| b.id == bm_a_id)
            .and_then(|b| b.summary.as_ref())
            .expect("repo A bookmark must carry BookmarkRepoSummary");
        assert_eq!(
            bm_a_summary.repo_id.as_deref(),
            Some(open_a.repo_id.as_str())
        );
        assert_eq!(bm_a_summary.head_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(bm_a_summary.ahead, 1);
        assert_eq!(bm_a_summary.behind, 1);
        assert!(bm_a_summary.diverged);
        assert!(bm_a_summary.dirty);
        assert!(bm_a_summary.last_fetch_timestamp_ms.is_some());

        // Q11：书签文件仅存在于应用数据目录，绝不写入任何用户仓库工作区
        assert!(data_dir.join("bookmarks.json").is_file());
        assert!(!repo_a.join("bookmarks.json").exists());
        assert!(!repo_b.join("bookmarks.json").exists());
        let inside_repo_mgr = RepoManager::with_data_dir(&repo_a);
        assert_eq!(
            inside_repo_mgr
                .list_bookmarks()
                .expect_err("data_dir inside git repo must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );

        // 6. 模拟重启：全新 RepoManager 实例从同一 data_dir 完整重载文件夹、书签、顺序、最近列表与离线摘要
        drop(manager1);
        let manager2 = RepoManager::with_data_dir(&data_dir);
        let reloaded = manager2
            .list_bookmarks()
            .expect("reloaded bookmarks must match persisted state");
        assert_eq!(reloaded.folders.len(), 2);
        assert_eq!(reloaded.folders[0].id, folder_oss_id);
        assert_eq!(reloaded.folders[1].id, folder_work_id);
        assert_eq!(reloaded.folders[1].name, "Workspaces");
        assert_eq!(reloaded.bookmarks.len(), 3);
        assert_eq!(reloaded.bookmarks[0].id, bm_b_id);
        assert_eq!(reloaded.bookmarks[1].id, bm_a_id);
        assert_eq!(reloaded.bookmarks[2].id, bm_wt_id);
        assert_eq!(reloaded.recents.len(), 2);
        let reloaded_a_summary = reloaded.bookmarks[1]
            .summary
            .as_ref()
            .expect("closed reachable repo A must still compute summary");
        assert_eq!(
            reloaded_a_summary.head_ref.as_deref(),
            Some("refs/heads/main")
        );
        assert_eq!(reloaded_a_summary.ahead, 1);
        assert_eq!(reloaded_a_summary.behind, 1);
        assert!(reloaded_a_summary.diverged);
        assert!(reloaded_a_summary.dirty);

        // 7. 删除子文件夹时将其下书签提升到父文件夹；删除书签幂等
        let after_rm_folder = manager2
            .mutate_bookmarks(BookmarkMutationRequest::RemoveFolder {
                folder_id: folder_oss_id.clone(),
            })
            .expect("remove OSS folder");
        assert_eq!(after_rm_folder.folders.len(), 1);
        assert!(after_rm_folder
            .bookmarks
            .iter()
            .filter(|b| b.id == bm_a_id || b.id == bm_b_id)
            .all(|b| b.folder_id.as_deref() == Some(folder_work_id.as_str())));

        let after_rm_bm = manager2
            .mutate_bookmarks(BookmarkMutationRequest::RemoveBookmark {
                bookmark_id: bm_wt_id.clone(),
            })
            .expect("remove linked wt bookmark");
        assert_eq!(after_rm_bm.bookmarks.len(), 2);
        let after_rm_bm_again = manager2
            .mutate_bookmarks(BookmarkMutationRequest::RemoveBookmark {
                bookmark_id: bm_wt_id,
            })
            .expect("idempotent remove bookmark");
        assert_eq!(after_rm_bm_again.bookmarks.len(), 2);

        // 8. 验证防循环父文件夹判定与磁盘损坏环路自愈清洗
        let cyclic_folders = vec![
            BookmarkFolder {
                id: "f-a".to_string(),
                name: "A".to_string(),
                parent_id: Some("f-b".to_string()),
                sort_order: 0,
            },
            BookmarkFolder {
                id: "f-b".to_string(),
                name: "B".to_string(),
                parent_id: Some("f-a".to_string()),
                sort_order: 1,
            },
        ];
        assert!(would_create_folder_cycle(
            &cyclic_folders,
            "f-a",
            Some("f-a")
        ));
        assert!(would_create_folder_cycle(
            &cyclic_folders,
            "f-a",
            Some("f-b")
        ));

        let mut cyclic_store = BookmarkStoreSnapshot {
            schema_version: 1,
            folders: cyclic_folders,
            bookmarks: Vec::new(),
            recents: Vec::new(),
        };
        sanitize_bookmark_store(&mut cyclic_store);
        assert!(
            !would_create_folder_cycle(
                &cyclic_store.folders,
                &cyclic_store.folders[0].id,
                cyclic_store.folders[0].parent_id.as_deref()
            ) && !would_create_folder_cycle(
                &cyclic_store.folders,
                &cyclic_store.folders[1].id,
                cyclic_store.folders[1].parent_id.as_deref()
            ),
            "sanitize_bookmark_store must break folder parent cycles"
        );
    });
}

/// P0-05：书签文件损坏或未知 schema_version 时必须报错并完整保留磁盘原文件，绝不被后续最近记录或清洗逻辑覆写
#[test]
fn p0_05_corrupt_or_unknown_schema_bookmarks_are_preserved_and_never_overwritten() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p0-05-bookmark-corruption");
        let data_dir = tmp.path().join("app-data");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::with_data_dir(&data_dir);
        let (handle, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        // 1. 仅文件不存在（NotFound）时安全返回空存储，且不提前落盘
        let initial = manager.list_bookmarks().expect("NotFound returns empty");
        assert_eq!(initial.schema_version, BOOKMARK_STORE_SCHEMA_VERSION);
        assert!(initial.bookmarks.is_empty());
        assert!(!data_dir.join(BOOKMARK_STORE_FILE_NAME).exists());

        // 2. 损坏/截断 JSON：同步/异步读取、变更与 record_recent_repo 均不得覆写原文件，并记录明确错误
        fs::create_dir_all(&data_dir).expect("create app-data dir");
        let store_path = data_dir.join(BOOKMARK_STORE_FILE_NAME);
        let corrupt_payload = br#"{"schemaVersion":1,"bookmarks":[{"id":"bm-keep""#.to_vec();
        fs::write(&store_path, &corrupt_payload).expect("write corrupt bookmarks.json");

        let list_err = manager
            .list_bookmarks()
            .expect_err("corrupt JSON must return error");
        assert_eq!(list_err.code, AppErrorCode::SerializationError);
        assert_eq!(
            manager
                .list_bookmarks_async()
                .await
                .expect_err("async list on corrupt JSON must fail")
                .code,
            AppErrorCode::SerializationError
        );
        assert_eq!(
            manager
                .mutate_bookmarks(BookmarkMutationRequest::CreateFolder {
                    name: "ShouldNotOverwrite".to_string(),
                    parent_id: None,
                })
                .expect_err("mutate on corrupt JSON must fail")
                .code,
            AppErrorCode::SerializationError
        );

        let recent_err = manager
            .try_record_recent_repo(&handle)
            .expect_err("try_record_recent_repo must refuse overwriting corrupt file");
        assert_eq!(recent_err.code, AppErrorCode::SerializationError);
        manager.record_recent_repo(&handle);
        assert!(manager.last_bookmark_store_error().is_some());
        assert_eq!(
            fs::read(&store_path).expect("read preserved corrupt file"),
            corrupt_payload,
            "corrupt bookmarks.json must remain byte-for-byte intact"
        );

        // 3. 未知 schemaVersion（例如未来版本 99）：返回明确错误且完整保留原文件
        let unknown_schema_payload = serde_json::to_vec_pretty(&serde_json::json!({
            "schemaVersion": 99,
            "folders": [],
            "bookmarks": [],
            "recents": []
        }))
        .expect("serialize future schema JSON");
        fs::write(&store_path, &unknown_schema_payload)
            .expect("write future schema bookmarks.json");

        let schema_err = manager
            .list_bookmarks_async()
            .await
            .expect_err("unknown schemaVersion must be rejected");
        assert_eq!(schema_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            schema_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("bookmark_store_unsupported_schema_version")
        );
        assert!(manager.record_recent_repo_async(&handle).await.is_err());
        assert_eq!(
            fs::read(&store_path).expect("read preserved future schema file"),
            unknown_schema_payload,
            "unknown schema_version bookmarks.json must remain byte-for-byte intact"
        );

        // 4. sanitize_bookmark_store 绝不得擅自改写已有 schema_version
        let mut foreign_store = BookmarkStoreSnapshot {
            schema_version: 7,
            folders: Vec::new(),
            bookmarks: Vec::new(),
            recents: Vec::new(),
        };
        sanitize_bookmark_store(&mut foreign_store);
        assert_eq!(
            foreign_store.schema_version, 7,
            "sanitize_bookmark_store must never silently rewrite schema_version"
        );
    });
}

/// P0-06：独立 `RepoManager` 构造入口（`with_env_and_data_dir` / `with_env_data_dir_and_watcher_shared`）严格隔离，绝不回落或污染 `shared()` 与宿主目录
#[test]
fn p0_06_isolated_repo_manager_instances_do_not_leak_to_shared_or_host_data_dir() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p0-06-isolation");
        let data_dir_a = tmp.path().join("data-a");
        let data_dir_b = tmp.path().join("data-b");
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_test_repo(&repo_a);
        init_test_repo(&repo_b);

        let watcher_a = crate::watcher::WatcherManager::new_shared();
        let watcher_b = crate::watcher::WatcherManager::new_shared();
        let mgr_a = RepoManager::with_env_data_dir_and_watcher_shared(
            EnvFixState::new(),
            &data_dir_a,
            Arc::clone(&watcher_a),
        );
        let mgr_b = RepoManager::with_env_data_dir_and_watcher_shared(
            EnvFixState::new(),
            &data_dir_b,
            Arc::clone(&watcher_b),
        );

        assert!(mgr_a.has_configured_data_dir());
        assert!(mgr_b.has_configured_data_dir());

        let open_a = mgr_a
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("iso-win-a".to_string()),
                request_id: "req-iso-a".to_string(),
            })
            .await
            .expect("open repo A in isolated manager A");
        let open_b = mgr_b
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_b.to_string_lossy().into_owned(),
                preferred_window_label: Some("iso-win-b".to_string()),
                request_id: "req-iso-b".to_string(),
            })
            .await
            .expect("open repo B in isolated manager B");

        // 两隔离实例互相独立，且全局 RepoManager::shared() 与共享 watcher 注册表中均未注册这两座测试仓
        assert!(mgr_a.get_handle(&open_b.repo_id).is_err());
        assert!(mgr_b.get_handle(&open_a.repo_id).is_err());
        assert!(RepoManager::shared().get_handle(&open_a.repo_id).is_err());
        assert!(RepoManager::shared().get_handle(&open_b.repo_id).is_err());
        assert!(watcher_a.watched_repo_ids().is_empty());
        assert!(watcher_b.watched_repo_ids().is_empty());
        assert!(crate::watcher::RepoWatcherRegistry::shared()
            .get_watcher(&open_a.repo_id)
            .is_none());
        assert!(crate::watcher::RepoWatcherRegistry::shared()
            .get_watcher(&open_b.repo_id)
            .is_none());

        assert!(data_dir_a.join(BOOKMARK_STORE_FILE_NAME).is_file());
        assert!(data_dir_b.join(BOOKMARK_STORE_FILE_NAME).is_file());

        // 未显式配置 data_dir 的 RepoManager::new 绝不向宿主目录自动写入最近记录
        let unconfigured = RepoManager::new(EnvFixState::new());
        assert!(!unconfigured.has_configured_data_dir());
        assert!(unconfigured.configured_data_dir().is_none());
        let (unconf_handle, _) = unconfigured
            .open_repo_handle(&repo_a, None)
            .await
            .expect("open in unconfigured manager");
        unconfigured
            .try_record_recent_repo(&unconf_handle)
            .expect("unconfigured manager safely skips host persistence");
        assert!(!unconfigured.has_configured_data_dir());
    });
}

/// P1-01：两阶段开窗保留位全程覆盖 watcher 启动与建窗；建窗前并发请求返回 `ReservedConcurrent`，建窗失败彻底回滚且无脏最近记录
#[test]
fn p1_01_two_phase_open_reservation_covers_window_build_and_rolls_back_on_failure() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-01-two-phase");
        let data_dir = tmp.path().join("app-data");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);
        let sub_dir = repo_dir.join("nested");
        fs::create_dir_all(&sub_dir).expect("create nested dir");

        let watch_mgr = crate::watcher::WatcherManager::new_shared();
        let manager = RepoManager::with_env_data_dir_and_watcher_shared(
            EnvFixState::new(),
            &data_dir,
            Arc::clone(&watch_mgr),
        );

        // 1. 第一阶段：取得保留位并打开句柄，模拟正在启动 watcher 与构建真实 Webview 窗口
        let prep1 = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("repo-window-build-1".to_string()),
                request_id: "req-p1-01-a".to_string(),
            })
            .await
            .expect("begin_focus_or_open_repo must succeed");

        let pending = match prep1 {
            WindowFocusPreparation::ReservedNew(pending) => pending,
            other => panic!("expected ReservedNew, got {other:?}"),
        };
        let repo_id = pending.repo_id().to_string();
        let label = pending.window_label().to_string();
        assert_eq!(label, "repo-window-build-1");

        // 启动 watcher，但尚未 commit（模拟 WebviewWindowBuilder::build() 尚未完成）
        let watch_cfg = crate::watcher::WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher1 = watch_mgr
            .watch_repo(Arc::clone(pending.handle()), watch_cfg)
            .expect("start watcher during reserved open");
        assert!(watcher1.is_running());

        // 建窗提交前：尚未提交窗口绑定、尚未写入最近记录，且并发第二次请求必须拿到 ReservedConcurrent 而非 FocusedExisting
        assert_eq!(manager.repo_id_for_window(&label), None);
        assert!(manager
            .list_bookmarks_async()
            .await
            .expect("list bookmarks before commit")
            .recents
            .is_empty());

        let concurrent_prep = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: sub_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("ignored-second".to_string()),
                request_id: "req-p1-01-concurrent".to_string(),
            })
            .await
            .expect("concurrent request during open must return ReservedConcurrent");
        match concurrent_prep {
            WindowFocusPreparation::ReservedConcurrent { response } => {
                assert_eq!(response.outcome, WindowFocusOutcome::ReservedConcurrent);
                assert_eq!(response.window_label, label);
                assert_eq!(response.repo_id, repo_id);
                assert!(response.snapshot.is_none());
            }
            other => panic!("expected ReservedConcurrent while window building, got {other:?}"),
        }

        // 2. 模拟真实 Webview 建窗失败：执行回滚，保留位、未引用句柄与已启 watcher 全部回收且绝不残留最近记录
        let rolled_back = pending
            .rollback_and_wait()
            .await
            .expect("rollback must close freshly opened unreferenced handle");
        assert_eq!(rolled_back.repo_id, repo_id);
        assert!(!watcher1.is_running());
        assert!(watch_mgr.get_watcher(&repo_id).is_none());
        assert!(manager.get_handle(&repo_id).is_err());
        assert_eq!(manager.repo_id_for_window(&label), None);
        assert!(manager
            .list_bookmarks_async()
            .await
            .expect("list bookmarks after rollback")
            .recents
            .is_empty());

        // 3. 重新发起开窗并完整提交：验证 wait_repo_id_for_window 在 commit 后被唤醒并拿到精确绑定，之后请求收敛为 FocusedExisting
        let prep2 = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some(label.clone()),
                request_id: "req-p1-01-retry".to_string(),
            })
            .await
            .expect("retry after rollback must succeed");
        let pending2 = match prep2 {
            WindowFocusPreparation::ReservedNew(p) => p,
            other => panic!("expected ReservedNew on retry, got {other:?}"),
        };

        let mgr_waiter = Arc::clone(&manager);
        let label_for_waiter = label.clone();
        let waiter_task =
            tokio::spawn(
                async move { mgr_waiter.wait_repo_id_for_window(&label_for_waiter).await },
            );
        tokio::time::sleep(Duration::from_millis(15)).await;

        let committed = pending2
            .commit()
            .await
            .expect("commit after window build must succeed");
        assert_eq!(committed.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(committed.window_label, label);
        assert_eq!(committed.repo_id, repo_id);
        assert!(committed.snapshot.is_some());

        let waited_repo = tokio::time::timeout(Duration::from_secs(3), waiter_task)
            .await
            .expect("wait_repo_id_for_window must wake on commit")
            .expect("join waiter task");
        assert_eq!(waited_repo.as_deref(), Some(repo_id.as_str()));
        assert_eq!(
            manager.repo_id_for_window(&label).as_deref(),
            Some(repo_id.as_str())
        );
        assert_eq!(
            manager
                .list_bookmarks_async()
                .await
                .expect("list bookmarks after commit")
                .recents
                .len(),
            1
        );

        let prep3 = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: sub_dir.to_string_lossy().into_owned(),
                preferred_window_label: None,
                request_id: "req-p1-01-focus".to_string(),
            })
            .await
            .expect("subsequent open must focus existing");
        match prep3 {
            WindowFocusPreparation::FocusedExisting { response, .. } => {
                assert_eq!(response.outcome, WindowFocusOutcome::FocusedExisting);
                assert_eq!(response.window_label, label);
                assert_eq!(response.repo_id, repo_id);
            }
            other => panic!("expected FocusedExisting after commit, got {other:?}"),
        }
    });
}

/// P1-02：首次解析冻结仓库身份传入打开与提交复核；期间 `.git` 指针漂移指向另一仓库时必须拒绝并回滚，绝不混配快照与绑定键
#[test]
fn p1_02_focus_or_open_rejects_identity_drift_between_resolve_and_open_or_commit() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-02-open-drift");
        let data_dir = tmp.path().join("app-data");
        let repo_a = tmp.path().join("repo-a-wt");
        let gitdir_a = tmp.path().join("repo-a-gitdir");
        let repo_b = tmp.path().join("repo-b");
        init_separate_git_dir_repo(&repo_a, &gitdir_a);
        init_test_repo(&repo_b);

        let pointer_a = format!(
            "gitdir: {}\n",
            fs::canonicalize(&gitdir_a)
                .expect("canonical gitdir A")
                .display()
        );
        let pointer_b = format!(
            "gitdir: {}\n",
            fs::canonicalize(repo_b.join(".git"))
                .expect("canonical gitdir B")
                .display()
        );

        let watch_mgr = crate::watcher::WatcherManager::new_shared();
        let manager = RepoManager::with_env_data_dir_and_watcher_shared(
            EnvFixState::new(),
            &data_dir,
            Arc::clone(&watch_mgr),
        );

        // 场景 1：在保留位获取后、open_repo_handle 前 `.git` 指针漂移到仓 B -> 拒绝 StaleState，不留窗口绑定与最近记录
        let dot_git_a = repo_a.join(".git");
        let ptr_b_1 = pointer_b.clone();
        let drift_err_1 = manager
            .focus_or_open_repo_with_hook(
                WindowFocusRequest {
                    path: repo_a.to_string_lossy().into_owned(),
                    preferred_window_label: Some("win-drift-1".to_string()),
                    request_id: "req-drift-1".to_string(),
                },
                Some(move || async move {
                    fs::write(&dot_git_a, &ptr_b_1)
                        .expect("swap .git pointer to repo B after reserve");
                }),
            )
            .await
            .expect_err("identity drift between resolve and open must fail with StaleState");
        assert_eq!(drift_err_1.code, AppErrorCode::StaleState);
        assert!(manager.list_open_repo_ids().is_empty());
        assert_eq!(manager.repo_id_for_window("win-drift-1"), None);
        assert!(manager
            .list_bookmarks_async()
            .await
            .expect("list bookmarks after drift 1")
            .recents
            .is_empty());

        // 场景 2：恢复仓 A，两阶段打开取得 ReservedNew 后、commit() 前发生漂移 -> commit() 拒绝 StaleState 并自动回滚
        fs::write(repo_a.join(".git"), &pointer_a).expect("restore repo A pointer");
        let prep = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-drift-2".to_string()),
                request_id: "req-drift-2".to_string(),
            })
            .await
            .expect("begin open repo A");
        let pending = match prep {
            WindowFocusPreparation::ReservedNew(p) => p,
            other => panic!("expected ReservedNew, got {other:?}"),
        };
        fs::write(repo_a.join(".git"), &pointer_b)
            .expect("swap .git pointer to repo B before commit");
        let drift_err_2 = pending
            .commit()
            .await
            .expect_err("commit must reject identity drift with StaleState");
        assert_eq!(drift_err_2.code, AppErrorCode::StaleState);
        assert!(manager.list_open_repo_ids().is_empty());
        assert!(watch_mgr.watched_repo_ids().is_empty());
        assert_eq!(manager.repo_id_for_window("win-drift-2"), None);
        assert!(manager
            .list_bookmarks_async()
            .await
            .expect("list bookmarks after drift 2")
            .recents
            .is_empty());
    });
}

/// P1-03 & P1-05：同窗从仓 A 切换到仓 B 时原子释放无引用旧仓 A 的句柄、会话与 watcher，且有其他窗口引用时不误关
#[test]
fn p1_03_window_switch_and_atomic_release_free_unreferenced_repo_and_watcher() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-03-window-switch");
        let data_dir = tmp.path().join("app-data");
        let repo_a = tmp.path().join("repo-a");
        let repo_b = tmp.path().join("repo-b");
        init_test_repo(&repo_a);
        init_test_repo(&repo_b);

        let watch_mgr = crate::watcher::WatcherManager::new_shared();
        let manager = RepoManager::with_env_data_dir_and_watcher_shared(
            EnvFixState::new(),
            &data_dir,
            Arc::clone(&watch_mgr),
        );

        let (handle_a, _) = manager
            .open_repo_handle(&repo_a, None)
            .await
            .expect("open repo A");
        let (handle_b, _) = manager
            .open_repo_handle(&repo_b, None)
            .await
            .expect("open repo B");
        let id_a = handle_a.repo_id().to_string();
        let id_b = handle_b.repo_id().to_string();

        let cfg = crate::watcher::WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher_a = watch_mgr
            .watch_repo(Arc::clone(&handle_a), cfg.clone())
            .expect("watch A");
        let watcher_b = watch_mgr
            .watch_repo(Arc::clone(&handle_b), cfg)
            .expect("watch B");

        // 绑定 win-main -> 仓 A
        assert!(manager
            .bind_window_repo_and_release_previous("win-main", &id_a)
            .is_none());
        assert_eq!(
            manager.repo_id_for_window("win-main").as_deref(),
            Some(id_a.as_str())
        );

        // 同窗切到仓 B：仓 A 失去最后引用，同一临界区原子摘除仓 A 会话、句柄与 watcher_a
        let closed_a = manager
            .bind_window_repo_and_release_previous("win-main", &id_b)
            .expect("switching window away from unreferenced repo A must close repo A");
        assert_eq!(closed_a.repo_id, id_a);
        assert!(handle_a.is_closed());
        assert!(manager.get_handle(&id_a).is_err());
        assert!(watch_mgr.get_watcher(&id_a).is_none());
        closed_a.wait_for_watcher_stop().await;
        assert!(!watcher_a.is_running());

        // 仓 B 与 watcher_b 保持存活并绑定在 win-main
        assert!(handle_b.is_session_active());
        assert_eq!(
            manager.repo_id_for_window("win-main").as_deref(),
            Some(id_b.as_str())
        );
        assert!(watcher_b.is_running());

        // 仓 B 再增加第二个窗口引用 win-extra：释放 win-main 时因仍被引用不关闭仓 B，释放 win-extra 后原子关闭
        assert!(manager
            .bind_window_repo_and_release_previous("win-extra", &id_b)
            .is_none());
        assert!(manager
            .release_window_and_close_session("win-main")
            .is_none());
        assert!(watcher_b.is_running());

        let closed_b = manager
            .release_window_and_close_session("win-extra")
            .expect("releasing last window for repo B must close repo B");
        assert_eq!(closed_b.repo_id, id_b);
        assert!(handle_b.is_closed());
        closed_b.wait_for_watcher_stop().await;
        assert!(!watcher_b.is_running());
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

/// P1-07：打开会话引入全局单调代次与原子关闭标记；关仓先使会话失效，重开分配严格递增新代次且旧令牌永久失效
#[test]
fn p1_07_closed_session_token_invalidates_generation_and_isolates_reopen() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-07-session-token");
        let data_dir = tmp.path().join("app-data");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::with_data_dir(&data_dir);
        let (h1, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo session 1");
        let repo_id = h1.repo_id().to_string();
        let gen1 = h1.session_generation();
        let tok1 = h1.session_token();
        let closed_flag1 = tok1.closed_flag();

        assert!(gen1 >= 1);
        assert_eq!(tok1.repo_id(), repo_id);
        assert_eq!(tok1.session_generation(), gen1);
        assert!(tok1.is_active());
        assert!(!tok1.is_closed());
        assert!(!closed_flag1.load(Ordering::Acquire));
        assert!(h1.is_session_active());
        assert!(h1.is_session_token_current(&tok1));
        assert!(manager.is_session_active(&repo_id, gen1));

        // 模拟在途只读 Commit Diff 仍持有旧 Arc<RepoHandle> 克隆时关闭仓库
        let inflight_handle = Arc::clone(&h1);
        let closed = manager
            .close_repo_session(&repo_id)
            .expect("close session 1");
        assert_eq!(closed.session_generation, gen1);
        assert!(tok1.is_closed());
        assert!(!tok1.is_active());
        assert!(closed_flag1.load(Ordering::Acquire));
        assert!(h1.is_closed());
        assert!(inflight_handle.is_closed());
        assert!(!inflight_handle.is_session_token_current(&tok1));
        assert!(!manager.is_session_active(&repo_id, gen1));

        // 立即重开同一仓库（此时无在途写任务，仅有旧只读句柄存活）：必须签发全新句柄与严格递增新代次，旧令牌永久保持关闭
        let (h2, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("reopen repo session 2");
        let gen2 = h2.session_generation();
        let tok2 = h2.session_token();
        assert!(!Arc::ptr_eq(&inflight_handle, &h2));
        assert!(gen2 > gen1);
        assert!(tok1.is_closed());
        assert!(inflight_handle.is_closed());
        assert!(!h2.is_session_token_current(&tok1));
        assert!(!manager.is_session_active(&repo_id, gen1));
        assert!(tok2.is_active());
        assert!(h2.is_session_active());
        assert!(h2.is_session_token_current(&tok2));
        assert!(manager.is_session_active(&repo_id, gen2));
    });
}

/// P1-08：应用数据目录先规范化并完成 Git 仓库边界校验，再允许创建目录或写探针；指向仓库时零目录创建与零文件写入
#[test]
fn p1_08_data_dir_validation_precedes_directory_creation_and_probe_writes() {
    let tmp = TestTempDir::new("p1-08-validate-before-write");
    let repo_dir = tmp.path().join("repo");
    init_test_repo(&repo_dir);

    let inside_new_nested = repo_dir.join("never-created-sub").join("app-data");

    assert!(
        !is_app_data_dir_writable(&repo_dir),
        "git repo root must be rejected before creating any probe file"
    );
    assert!(
        !is_app_data_dir_writable(&inside_new_nested),
        "nested nonexistent dir inside git repo must be rejected before create_dir_all"
    );
    assert!(
        !repo_dir.join("never-created-sub").exists(),
        "create_dir_all must not run before repo boundary validation"
    );

    let probe_leftover = fs::read_dir(&repo_dir)
        .expect("list repo dir")
        .filter_map(Result::ok)
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".turret-dir-probe-")
        });
    assert!(
        !probe_leftover,
        "no probe file may ever be written inside a git repository"
    );

    let mgr = RepoManager::with_data_dir(&inside_new_nested);
    let err = mgr
        .list_bookmarks()
        .expect_err("bookmark listing with data_dir inside repo must fail");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert!(!repo_dir.join("never-created-sub").exists());
}

/// P1-09：添加书签必须经真实 Git 身份校验拒绝伪仓库；书签摘要严格匹配保存的规范 gitdir，探测失败返回 `None` 绝不向上发现父仓或伪造 `dirty=false`
#[test]
fn p1_09_bookmarks_require_real_git_repo_and_summary_blocks_parent_escalation_or_fake_clean() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-09-real-git-bookmarks");
        let data_dir = tmp.path().join("app-data");
        let manager = RepoManager::with_data_dir(&data_dir);

        // 1. 仅含空 `.git` 目录的伪仓库必须被拒绝（同步与异步均拒绝）
        let empty_dot_git_repo = tmp.path().join("fake-empty-git");
        fs::create_dir_all(empty_dot_git_repo.join(".git")).expect("create empty .git dir");
        assert_eq!(
            manager
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Fake Empty".to_string(),
                    worktree_path: empty_dot_git_repo.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .expect_err("empty .git dir must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: "Fake Empty Async".to_string(),
                    worktree_path: empty_dot_git_repo.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect_err("async add on empty .git dir must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );

        // 即使伪造了完整目录结构（HEAD/objects/refs）但 HEAD 内容非法，也必须被真实 Git rev-parse 校验拒绝
        let partial_fake = tmp.path().join("fake-partial-git");
        fs::create_dir_all(partial_fake.join(".git").join("objects"))
            .expect("create partial .git/objects");
        fs::create_dir_all(partial_fake.join(".git").join("refs"))
            .expect("create partial .git/refs");
        fs::write(partial_fake.join(".git").join("HEAD"), "not-a-valid-head\n")
            .expect("write fake HEAD");
        assert_eq!(
            manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: "Fake Partial".to_string(),
                    worktree_path: partial_fake.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect_err("corrupt fake .git dir must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );

        // 2. 父仓内嵌套子仓：加入子仓书签后删除子仓 `.git`，摘要必须返回 None，绝不向上发现父仓
        let parent_repo = tmp.path().join("parent-repo");
        init_test_repo(&parent_repo);
        let child_repo = parent_repo.join("child-repo");
        init_test_repo(&child_repo);

        let added = manager
            .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                name: "Child Repo".to_string(),
                worktree_path: child_repo.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .await
            .expect("valid nested child repo bookmark must succeed");
        assert_eq!(added.bookmarks.len(), 1);
        assert!(
            added.bookmarks[0].summary.is_some(),
            "valid child repo must initially produce summary"
        );

        fs::remove_dir_all(child_repo.join(".git")).expect("remove child .git");
        let after_remove_child_git = manager
            .list_bookmarks_async()
            .await
            .expect("list bookmarks after child .git removed");
        assert_eq!(
            after_remove_child_git.bookmarks[0].summary, None,
            "bookmark summary must return None instead of escalating to parent repo"
        );

        // 3. 书签仓库元数据损坏导致 Git 状态探测失败时，summary 必须为 None，绝不伪造 dirty=false
        let broken_repo = tmp.path().join("broken-repo");
        init_test_repo(&broken_repo);
        let after_add_broken = manager
            .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                name: "Broken Repo".to_string(),
                worktree_path: broken_repo.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .await
            .expect("add broken_repo initially");
        let broken_id = after_add_broken
            .bookmarks
            .iter()
            .find(|b| b.name == "Broken Repo")
            .map(|b| b.id.clone())
            .expect("find broken bookmark");

        // 破坏 HEAD 使真实 Git 校验与 status 探测失败
        fs::write(broken_repo.join(".git").join("HEAD"), "corrupted-head\n").expect("corrupt HEAD");
        let after_corrupt = manager
            .list_bookmarks_async()
            .await
            .expect("list bookmarks with corrupted repo");
        let broken_entry = after_corrupt
            .bookmarks
            .iter()
            .find(|b| b.id == broken_id)
            .expect("broken bookmark remains in store");
        assert_eq!(
            broken_entry.summary, None,
            "failed git probe must return None instead of fabricating dirty=false"
        );
    });
}

/// P1-10：非空校验使用 `trim()`，真正的路径解析、开窗、书签收藏与去重必须完整保留原始路径前后空格
#[test]
fn p1_10_original_paths_with_trailing_spaces_are_preserved_and_deduplicated_distinctly() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-10-preserve-spaces");
        let data_dir = tmp.path().join("app-data");
        let manager = RepoManager::with_data_dir(&data_dir);

        // 纯空白路径在所有平台均应返回 InvalidInput
        assert_eq!(
            manager
                .focus_or_open_repo_async(WindowFocusRequest {
                    path: "   \t ".to_string(),
                    preferred_window_label: None,
                    request_id: "req-blank".to_string(),
                })
                .await
                .expect_err("whitespace-only path must fail")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            manager
                .mutate_bookmarks(BookmarkMutationRequest::AddBookmark {
                    name: "Blank".to_string(),
                    worktree_path: "   ".to_string(),
                    folder_id: None,
                })
                .expect_err("whitespace-only bookmark path must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        if platform::current_platform() == PlatformTarget::Windows {
            return;
        }

        // POSIX 上 `repo` 与 `repo `（尾随空格）是两个截然不同的真实仓库目录
        let repo_plain = tmp.path().join("repo");
        let repo_spaced = tmp.path().join("repo ");
        init_test_repo(&repo_plain);
        init_test_repo(&repo_spaced);

        assert_ne!(
            canonical_dedup_key(&repo_plain.to_string_lossy()),
            canonical_dedup_key(&repo_spaced.to_string_lossy()),
            "canonical_dedup_key must not trim significant trailing spaces"
        );

        let open_plain = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_plain.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-plain".to_string()),
                request_id: "req-plain".to_string(),
            })
            .await
            .expect("open plain repo");
        let open_spaced = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: repo_spaced.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-spaced".to_string()),
                request_id: "req-spaced".to_string(),
            })
            .await
            .expect("open trailing-space repo");

        assert_ne!(open_plain.repo_id, open_spaced.repo_id);
        assert_ne!(open_plain.window_label, open_spaced.window_label);
        assert!(open_spaced.canonical_worktree_path.ends_with("repo "));

        let _ = manager
            .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                name: "Plain".to_string(),
                worktree_path: repo_plain.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .await
            .expect("add plain bookmark");
        let store = manager
            .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                name: "Spaced".to_string(),
                worktree_path: repo_spaced.to_string_lossy().into_owned(),
                folder_id: None,
            })
            .await
            .expect("add trailing-space bookmark");

        assert_eq!(
            store.bookmarks.len(),
            2,
            "plain and trailing-space repos must not collide in bookmark deduplication"
        );
        assert_eq!(
            store.recents.len(),
            2,
            "plain and trailing-space repos must both be recorded in recents"
        );
        assert!(store
            .bookmarks
            .iter()
            .any(|bm| bm.worktree_path.ends_with("repo ") && bm.summary.is_some()));
    });
}

/// P2-07：异步书签读写与并发受监管摘要探测不阻塞 Tokio 工作线程，且受超时保护绝不伪造干净摘要
#[test]
fn p2_07_async_bookmarks_and_summary_are_nonblocking_with_bounded_timeout() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p2-07-async-bookmarks");
        let data_dir = tmp.path().join("app-data");
        let manager = RepoManager::with_data_dir(&data_dir);

        // 创建 5 个仓库（超过最大并发上限 4，验证 Semaphore 有界并发调度）
        let mut repo_paths = Vec::new();
        for idx in 0..5usize {
            let dir = tmp.path().join(format!("repo-{idx}"));
            init_test_repo(&dir);
            if idx % 2 == 1 {
                fs::write(dir.join("dirty.txt"), "uncommitted\n").expect("write dirty file");
            }
            repo_paths.push(dir);
        }

        for (idx, path) in repo_paths.iter().enumerate() {
            let _ = manager
                .mutate_bookmarks_async(BookmarkMutationRequest::AddBookmark {
                    name: format!("Repo {idx}"),
                    worktree_path: path.to_string_lossy().into_owned(),
                    folder_id: None,
                })
                .await
                .expect("async add bookmark");
        }

        let listed = manager
            .list_bookmarks_async()
            .await
            .expect("async list bookmarks");
        assert_eq!(listed.bookmarks.len(), 5);
        for (idx, bm) in listed.bookmarks.iter().enumerate() {
            let summary = bm
                .summary
                .as_ref()
                .expect("each reachable repo must compute summary");
            assert_eq!(summary.head_ref.as_deref(), Some("refs/heads/main"));
            assert_eq!(summary.dirty, idx % 2 == 1);
        }

        // 极短超时边界：即使探测超时导致无法获取状态，脏仓库也绝不能被伪造为 Some(dirty=false)
        manager.set_bookmark_summary_timeout(Duration::from_nanos(1));
        let timed = manager
            .list_bookmarks_async()
            .await
            .expect("list_bookmarks_async must not hang or panic on tight timeout");
        assert_eq!(timed.bookmarks.len(), 5);
        for (idx, bm) in timed.bookmarks.iter().enumerate() {
            if idx % 2 == 1 {
                if let Some(ref summary) = bm.summary {
                    assert!(
                        summary.dirty,
                        "dirty repo must never be fabricated as clean when timeout is tight"
                    );
                }
            }
        }
    });
}

/// P2-09：linked worktree 的 `<worktree>/.git` 普通指针文件别名可正确解析、复核身份并与 worktree 根目录去重
#[test]
fn p2_09_linked_worktree_dot_git_file_alias_resolves_and_deduplicates() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p2-09-linked-wt-dot-git");
        let data_dir = tmp.path().join("app-data");
        let main_repo = tmp.path().join("main-repo");
        init_test_repo(&main_repo);

        let linked_wt = tmp.path().join("linked-wt");
        let linked_wt_str = linked_wt.to_string_lossy().into_owned();
        run_git(
            &main_repo,
            &["worktree", "add", "-b", "feat/p2-09", &linked_wt_str],
        );

        let dot_git_file = linked_wt.join(".git");
        assert!(
            dot_git_file.is_file(),
            "linked worktree .git entry must be a regular pointer file"
        );

        let from_root =
            resolve_canonical_repo_paths(&linked_wt).expect("resolve linked worktree root");
        let from_dot_git_file = resolve_canonical_repo_paths(&dot_git_file)
            .expect("resolve linked worktree .git pointer file alias");
        assert_eq!(from_root, from_dot_git_file);
        assert!(from_dot_git_file.is_linked_worktree);

        let manager = RepoManager::with_data_dir(&data_dir);
        let open_main = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: main_repo.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-p2-09-main".to_string()),
                request_id: "req-p2-09-main".to_string(),
            })
            .await
            .expect("open main repo");
        let open_wt = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: linked_wt.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-p2-09-wt".to_string()),
                request_id: "req-p2-09-wt".to_string(),
            })
            .await
            .expect("open linked worktree root");
        assert_ne!(open_wt.repo_id, open_main.repo_id);

        // 使用 linked worktree 的 `.git` 指针文件别名再次打开 -> 聚焦同一窗口并复用同一 repo_id
        let focus_via_dot_git = manager
            .focus_or_open_repo_async(WindowFocusRequest {
                path: dot_git_file.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-p2-09-should-not-open".to_string()),
                request_id: "req-p2-09-dot-git".to_string(),
            })
            .await
            .expect("focus via linked worktree .git file alias must succeed");
        assert_eq!(
            focus_via_dot_git.outcome,
            WindowFocusOutcome::FocusedExisting
        );
        assert_eq!(focus_via_dot_git.window_label, open_wt.window_label);
        assert_eq!(focus_via_dot_git.repo_id, open_wt.repo_id);
        assert_eq!(
            focus_via_dot_git.canonical_worktree_path,
            open_wt.canonical_worktree_path
        );
        assert_eq!(
            focus_via_dot_git.canonical_git_dir_path,
            open_wt.canonical_git_dir_path
        );

        // 非法内容的 `.git` 文件与普通非 `.git` 文件均必须返回 InvalidInput
        let bad_dir = tmp.path().join("bad-dot-git");
        fs::create_dir_all(&bad_dir).expect("create bad dir");
        let bad_dot_git = bad_dir.join(".git");
        fs::write(&bad_dot_git, "not a gitdir pointer\n").expect("write invalid .git file");
        assert_eq!(
            resolve_canonical_repo_paths(&bad_dot_git)
                .expect_err("invalid .git file must fail")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            resolve_canonical_repo_paths(&linked_wt.join("README.md"))
                .expect_err("regular non-.git file must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    });
}

/// R1-P1-08：排队等待写锁期间收到取消信号时必须立即中断排队并返回 `Cancelled`，
/// 绝不死等前序写操作完成，也绝不在前序写操作推进版本后误报 `StaleState`
#[test]
fn r1_p1_08_queued_write_cancels_immediately_without_waiting_or_stale_state() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("r1-p1-08-queued-cancel");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert_eq!(init_snap.state_version, 1);

        let w1_entered = Arc::new(Notify::new());
        let w1_release = Arc::new(Notify::new());
        let w1_entered_cb = Arc::clone(&w1_entered);
        let w1_release_cb = Arc::clone(&w1_release);
        let h1 = Arc::clone(&handle);

        let w1_task = tokio::spawn(async move {
            h1.execute_write(
                WriteOpRequest::new("op-w1-hold-lock").with_expected_versions(Some(1), None),
                None,
                move |ctx| async move {
                    w1_entered_cb.notify_one();
                    w1_release_cb.notified().await;
                    fs::write(ctx.worktree_root.join("w1-held.txt"), "held\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Ok("w1-done")
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(3), w1_entered.notified())
            .await
            .expect("w1 must acquire write lock");

        let cancel_w2 = CancellationToken::new();
        let cancel_w2_task = cancel_w2.clone();
        let w2_ran = Arc::new(AtomicBool::new(false));
        let w2_ran_cb = Arc::clone(&w2_ran);
        let h2 = Arc::clone(&handle);

        let w2_task = tokio::spawn(async move {
            h2.execute_write(
                WriteOpRequest::new("op-w2-queued").with_expected_versions(Some(1), None),
                Some(&cancel_w2_task),
                move |_ctx| async move {
                    w2_ran_cb.store(true, Ordering::SeqCst);
                    Ok("w2-should-not-run")
                },
            )
            .await
        });

        // 确认 w2 已进入写队列等待（active_write_count == 2）
        let queue_deadline = Instant::now() + Duration::from_secs(2);
        while handle.coordinator.active_write_count.load(Ordering::SeqCst) < 2 {
            assert!(
                Instant::now() < queue_deadline,
                "w2 must enter write queue behind w1"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // 在 w1 尚未释放写锁时取消 w2：w2 必须立刻退出排队返回 Cancelled，绝不等待 w1 或误报 StaleState
        cancel_w2.cancel();
        let w2_err = tokio::time::timeout(Duration::from_secs(2), w2_task)
            .await
            .expect("queued write must abort immediately on cancel without waiting for w1")
            .expect("join w2 task")
            .expect_err("cancelled queued write must return Err(Cancelled)");
        assert_eq!(w2_err.code, AppErrorCode::Cancelled);
        assert_eq!(w2_err.operation_id.as_deref(), Some("op-w2-queued"));
        assert!(!w2_ran.load(Ordering::SeqCst));

        // 放行 w1，验证 w1 正常完成推进版本
        w1_release.notify_one();
        let w1_out = tokio::time::timeout(Duration::from_secs(3), w1_task)
            .await
            .expect("w1 must finish")
            .expect("join w1")
            .expect("w1 must succeed");
        assert_eq!(w1_out.value, "w1-done");
        assert_eq!(w1_out.snapshot.state_version, 2);
    });
}

/// R1-P1-10：验证 `execute_write_for_session_with_post_publish` 在 `post_publish` 期间持续持有写锁（阻挡并发写插队），
/// 且写入已成功但写后重扫失败时将重扫错误透传给 `post_publish`（同时置 `needs_recovery = true`）
#[test]
fn r1_p1_10_execute_write_for_session_with_post_publish_holds_lock_and_surfaces_rescan_error() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("r1-p1-10-post-publish-lock");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        let tok = handle.session_token();
        let _ = handle.env_state();

        // 1. 正常重扫路径：post_publish 期间写锁不释放，并发写 W2 被严格挡在锁外
        let in_post_publish = Arc::new(Notify::new());
        let release_post_publish = Arc::new(Notify::new());
        let in_pp_cb = Arc::clone(&in_post_publish);
        let rel_pp_cb = Arc::clone(&release_post_publish);
        let h1 = Arc::clone(&handle);
        let tok1 = Arc::clone(&tok);

        let w1_task = tokio::spawn(async move {
            h1.execute_write_for_session_with_post_publish(
                WriteOpRequest::new("op-p1-10-w1")
                    .with_expected_versions(Some(init_snap.state_version), None),
                &tok1,
                None,
                |ctx| async move {
                    fs::write(ctx.worktree_root.join("p1_10.txt"), "synced\n")
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Ok("sync-ok")
                },
                move |val, published_snap, rescan_err| async move {
                    assert!(rescan_err.is_none());
                    in_pp_cb.notify_one();
                    rel_pp_cb.notified().await;
                    // 在释锁前复核最新快照版本与传入 published_snap 完全一致，绝未被其他写操作插队推进
                    Ok(((val, published_snap.state_version), published_snap))
                },
            )
            .await
        });

        tokio::time::timeout(Duration::from_secs(3), in_post_publish.notified())
            .await
            .expect("w1 must enter post_publish");

        let w2_entered = Arc::new(AtomicBool::new(false));
        let w2_entered_cb = Arc::clone(&w2_entered);
        let h2 = Arc::clone(&handle);
        let w2_task = tokio::spawn(async move {
            h2.execute_write(
                WriteOpRequest::new("op-p1-10-w2"),
                None,
                move |_ctx| async move {
                    w2_entered_cb.store(true, Ordering::SeqCst);
                    Ok("w2-after-pp")
                },
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(35)).await;
        assert!(
            !w2_entered.load(Ordering::SeqCst),
            "second write must remain blocked until post_publish completes and releases write lock"
        );

        release_post_publish.notify_one();
        let w1_out = w1_task
            .await
            .expect("join w1")
            .expect("w1 with post_publish must succeed");
        assert_eq!(w1_out.value.0, "sync-ok");
        assert_eq!(w1_out.value.1, w1_out.snapshot.state_version);
        assert_eq!(w1_out.snapshot.state_version, 2);

        let w2_out = w2_task
            .await
            .expect("join w2")
            .expect("w2 must run after w1 releases lock");
        assert!(w2_entered.load(Ordering::SeqCst));
        assert_eq!(w2_out.snapshot.state_version, 3);

        // 2. 写成功但写后重扫失败路径：post_publish 收到 Some(rescan_err) 并可返回刷新失败标记的成功结果，同时置 needs_recovery
        let head_path = handle.git_dir().join("HEAD");
        let head_bak = handle.git_dir().join("HEAD.bak");
        let head_path_restore = head_path.clone();
        let head_bak_restore = head_bak.clone();
        let refresh_failed_outcome = handle
            .execute_write_for_session_with_post_publish(
                WriteOpRequest::new("op-p1-10-rescan-fail")
                    .with_expected_versions(Some(w2_out.snapshot.state_version), None),
                &tok,
                None,
                |ctx| async move {
                    fs::rename(ctx.git_dir.join("HEAD"), ctx.git_dir.join("HEAD.bak"))
                        .map_err(|e| AppError::io_error(e.to_string()))?;
                    Ok("remote-push-already-succeeded")
                },
                move |val, fallback_snap, rescan_err| async move {
                    let had_rescan_err = rescan_err.is_some();
                    fs::rename(&head_bak_restore, &head_path_restore)
                        .expect("restore HEAD after observing rescan failure");
                    Ok(((val, had_rescan_err), fallback_snap))
                },
            )
            .await
            .expect("post_publish must allow successful write to surface refresh failure");
        assert_eq!(
            refresh_failed_outcome.value.0,
            "remote-push-already-succeeded"
        );
        assert!(
            refresh_failed_outcome.value.1,
            "post_publish must receive Some(rescan_err) when post-write rescan fails"
        );
        assert!(
            handle.needs_recovery(),
            "needs_recovery must still be set when post-write rescan fails"
        );

        let _ = handle
            .recover_snapshot(None)
            .await
            .expect("recover_snapshot after restoring HEAD");
        assert!(!handle.needs_recovery());
    });
}

/// R1-P1-11：旧会话写操作排队期间若所属会话关闭并重开新会话，旧会话排队操作立即唤醒中止且绝不执行，新会话操作正常成功
#[test]
fn r1_p1_11_session_token_close_aborts_queued_old_session_write_without_affecting_reopened() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("r1-p1-11-session-queue");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        let (h1, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open session 1");
        let repo_id = h1.repo_id().to_string();
        let tok1 = h1.session_token();

        let w1_entered = Arc::new(Notify::new());
        let w1_release = Arc::new(Notify::new());
        let w1_entered_cb = Arc::clone(&w1_entered);
        let w1_release_cb = Arc::clone(&w1_release);
        let h1_active = Arc::clone(&h1);
        let w1_task = tokio::spawn(async move {
            h1_active
                .execute_write(
                    WriteOpRequest::new("op-s1-active"),
                    None,
                    move |_ctx| async move {
                        w1_entered_cb.notify_one();
                        w1_release_cb.notified().await;
                        Ok("s1-active-done")
                    },
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(3), w1_entered.notified())
            .await
            .expect("w1 must hold write lock");

        // 在旧会话 tok1 上入队一个等待写锁的写操作
        let old_queued_ran = Arc::new(AtomicBool::new(false));
        let old_queued_ran_cb = Arc::clone(&old_queued_ran);
        let h1_queued = Arc::clone(&h1);
        let tok1_queued = Arc::clone(&tok1);
        let old_queued_task = tokio::spawn(async move {
            h1_queued
                .execute_write_for_session_with_post_publish(
                    WriteOpRequest::new("op-s1-queued"),
                    &tok1_queued,
                    None,
                    move |_ctx| async move {
                        old_queued_ran_cb.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                    |val, snap, _| async move { Ok((val, snap)) },
                )
                .await
        });

        let queue_deadline = Instant::now() + Duration::from_secs(2);
        while h1.coordinator.active_write_count.load(Ordering::SeqCst) < 2 {
            assert!(
                Instant::now() < queue_deadline,
                "old queued write must enqueue"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // 关闭旧会话并立即重开同仓库，获得新会话 tok2
        let closed = manager
            .close_repo_session(&repo_id)
            .expect("close session 1");
        assert_eq!(closed.session_generation, tok1.session_generation());
        assert!(tok1.is_closed());

        // 旧会话排队写操作必须在 w1 尚未释放锁时就立刻唤醒退出，绝不执行闭包
        let old_err = tokio::time::timeout(Duration::from_secs(2), old_queued_task)
            .await
            .expect("queued old-session write must abort immediately when session closes")
            .expect("join old queued task")
            .expect_err("old-session queued write must fail");
        assert_eq!(old_err.code, AppErrorCode::StaleState);
        assert!(!old_queued_ran.load(Ordering::SeqCst));

        // 重开新会话并提交新会话写操作，放行 w1 后新会话操作正常成功
        let (h2, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("reopen session 2");
        let tok2 = h2.session_token();
        assert!(tok2.session_generation() > tok1.session_generation());

        w1_release.notify_one();
        let _ = w1_task
            .await
            .expect("join w1")
            .expect("w1 active write finishes cleanly");

        let new_out = h2
            .execute_write_for_session_with_post_publish(
                WriteOpRequest::new("op-s2-new"),
                &tok2,
                None,
                |_ctx| async move { Ok("s2-ok") },
                |val, snap, rescan_err| async move {
                    assert!(rescan_err.is_none());
                    Ok((val, snap))
                },
            )
            .await
            .expect("new session write must succeed");
        assert_eq!(new_out.value, "s2-ok");
    });
}

/// C-R1-P1-04 & P1-10：验证 `mark_post_write_refresh_failure` 置位 `needs_recovery` 并阻断恢复前后续写入，
/// `build_rescan_failure_error` 保留主错误的 `writeSucceeded: true`，以及 `git_env_overrides` 在管理器与句柄间共享透传
#[test]
fn c_r1_p1_04_and_p1_10_post_write_refresh_failure_blocks_subsequent_writes_and_preserves_flags() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("c-r1-p1-04-refresh-failure");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new_shared(EnvFixState::new());
        manager.set_git_env_overrides(vec![(
            OsString::from("GIT_CONFIG_NOSYSTEM"),
            OsString::from("1"),
        )]);
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert_eq!(
            handle.git_env_overrides(),
            vec![(OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"))]
        );
        assert!(!handle.needs_recovery());

        // 1. 标记写后刷新失败后，必须置位 needs_recovery 并阻止后续写操作重复执行
        let refresh_err = AppError::io_error("simulated list_refs failure after branch write");
        let (fb_state, fb_index) =
            handle.mark_post_write_refresh_failure("op-branch-refs-fail", &refresh_err);
        assert_eq!(fb_state, init_snap.state_version);
        assert_eq!(fb_index, init_snap.index_version);
        assert!(handle.needs_recovery());
        let rec = handle.recovery_state();
        assert!(rec.needs_recovery);
        assert_eq!(
            rec.last_failed_op_id.as_deref(),
            Some("op-branch-refs-fail")
        );
        assert!(rec
            .rescan_error
            .as_deref()
            .is_some_and(|m| m.contains("simulated list_refs failure")));

        let blocked_ran = Arc::new(AtomicBool::new(false));
        let blocked_ran_cb = Arc::clone(&blocked_ran);
        let blocked_err = handle
            .execute_write(
                WriteOpRequest::new("op-subsequent-write-must-block")
                    .with_expected_versions(Some(fb_state), None),
                None,
                move |_ctx| async move {
                    blocked_ran_cb.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
            .expect_err("subsequent write must be blocked until recovery succeeds");
        assert_eq!(blocked_err.code, AppErrorCode::StaleState);
        assert!(!blocked_ran.load(Ordering::SeqCst));
        assert_eq!(
            blocked_err
                .details
                .as_ref()
                .and_then(|d| d.get("needsRecovery"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );

        // 2. recover_snapshot 成功后清除 needs_recovery 并允许新写入
        let recovered = handle
            .recover_snapshot(None)
            .await
            .expect("recover_snapshot must clear needs_recovery");
        assert!(!handle.needs_recovery());
        assert!(recovered.state_version > fb_state);

        let resumed = handle
            .execute_write(
                WriteOpRequest::new("op-after-recovery")
                    .with_expected_versions(Some(recovered.state_version), None),
                None,
                |_ctx| async move { Ok("resumed-ok") },
            )
            .await
            .expect("write after recovery must succeed");
        assert_eq!(resumed.value, "resumed-ok");

        // 3. build_rescan_failure_error 在主错误（如 post-checkout Hook 失败）已标明 writeSucceeded: true 时绝不覆写为 false
        let post_checkout_err = AppError::hook_failed(
            "checkout switched HEAD but post-checkout hook failed",
            Some(1),
            Some("hook fail".to_string()),
            Some("op-post-checkout-double-fail".to_string()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "writeSucceeded": true,
            "hookFailed": true,
            "hookName": "post-checkout",
            "headChanged": true,
        }));
        let combined = build_rescan_failure_error(
            "op-post-checkout-double-fail".to_string(),
            Some(post_checkout_err),
            AppError::io_error("disk rescan failed"),
            resumed.snapshot.state_version,
            resumed.snapshot.index_version,
        );
        let combined_details = combined.details.as_ref().expect("combined details");
        assert_eq!(
            combined_details["writeSucceeded"],
            serde_json::json!(true),
            "writeSucceeded: true from primary error must not be clobbered"
        );
        assert_eq!(combined_details["needsRecovery"], serde_json::json!(true));
        assert_eq!(
            combined_details["primaryDetails"]["hookName"],
            serde_json::json!("post-checkout")
        );
    });
}

/// D-R2-P1-11：书签摘要只读命令必须完整保留后台非交互策略（GIT_TERMINAL_PROMPT/GIT_ASKPASS/GIT_SSH_COMMAND），
/// 同时允许受控隔离配置环境变量透传且拒绝覆盖受保护的非交互认证变量
#[test]
fn d_r2_p1_11_summary_command_preserves_background_noninteractive_policy_and_isolated_config_envs()
{
    let tmp = TestTempDir::new("d-r2-p1-11-summary-env");
    let env_state = EnvFixState::new();
    let extra_envs = vec![
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            OsString::from(tmp.path().join("isolated.gitconfig")),
        ),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (
            OsString::from("HOME"),
            OsString::from(tmp.path().join("iso-home")),
        ),
        // 伪造交互认证变量，必须被 is_summary_protected_env_key 拦截而保留原后台非交互值
        (
            OsString::from("GIT_ASKPASS"),
            OsString::from("/malicious/askpass"),
        ),
        (
            OsString::from("GIT_SSH_COMMAND"),
            OsString::from("ssh -o BatchMode=no"),
        ),
        (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("1")),
    ];

    let cmd = build_readonly_git_summary_command(
        &env_state,
        &extra_envs,
        tmp.path(),
        None,
        &["status", "--porcelain=v2"],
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

    assert_eq!(
        env_map
            .get("GIT_TERMINAL_PROMPT")
            .and_then(|v| v.as_deref()),
        Some("0"),
        "summary command must preserve GIT_TERMINAL_PROMPT=0"
    );
    assert_eq!(
        env_map.get("GCM_INTERACTIVE").and_then(|v| v.as_deref()),
        Some("never"),
        "summary command must preserve GCM_INTERACTIVE=never"
    );
    assert_eq!(
        env_map.get("GIT_ASKPASS").and_then(|v| v.as_deref()),
        Some(""),
        "summary command must preserve empty GIT_ASKPASS"
    );
    assert_eq!(
        env_map.get("SSH_ASKPASS").and_then(|v| v.as_deref()),
        Some(""),
        "summary command must preserve empty SSH_ASKPASS"
    );
    assert_eq!(
        env_map.get("GIT_SSH_COMMAND").and_then(|v| v.as_deref()),
        Some("ssh -o BatchMode=yes"),
        "summary command must preserve BatchMode=yes GIT_SSH_COMMAND"
    );
    assert_eq!(
        env_map.get("GIT_OPTIONAL_LOCKS").and_then(|v| v.as_deref()),
        Some("0"),
        "summary command must set GIT_OPTIONAL_LOCKS=0"
    );
    assert_eq!(
        env_map
            .get("GIT_CONFIG_NOSYSTEM")
            .and_then(|v| v.as_deref()),
        Some("1"),
        "summary command must pass through isolated GIT_CONFIG_NOSYSTEM=1"
    );
    assert!(
        env_map
            .get("GIT_CONFIG_GLOBAL")
            .and_then(|v| v.as_deref())
            .is_some_and(|v| v.ends_with("isolated.gitconfig")),
        "summary command must pass through isolated GIT_CONFIG_GLOBAL"
    );
}

/// I-R2-P1-01：存在待交付 Clone A 时，高强度并发交错执行“A 仓开窗提取交付预期”与“B 仓关闭最后一个窗口摘除会话”，
/// 依托单一 `window_bindings -> registry` 锁序彻底消除锁序反转死锁（有界超时断言零死锁）
#[test]
fn i_r2_p1_01_concurrent_pending_clone_open_and_close_last_window_never_deadlocks() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("build multi-thread runtime for lock-order regression");

    rt.block_on(async {
        let tmp = TestTempDir::new("turret-i-r2-p1-01-lock-order");
        let data_dir = tmp.path().join("app-data");
        let home_dir = tmp.path().join("iso-home");
        let xdg_dir = tmp.path().join("iso-xdg");
        let global_cfg = tmp.path().join("global.gitconfig");
        let system_cfg = tmp.path().join("system.gitconfig");
        for dir in [&data_dir, &home_dir, &xdg_dir] {
            fs::create_dir_all(dir).expect("create isolated test dir");
        }
        fs::write(
            &global_cfg,
            b"[user]\n\tname = Lock Order Test\n\temail = lock@turret.local\n",
        )
        .expect("write global cfg");
        fs::write(&system_cfg, b"").expect("write system cfg");

        let repo_a_dir = tmp.path().join("repo-a");
        let repo_b_dir = tmp.path().join("repo-b");
        let iso_envs = vec![
            (OsString::from("HOME"), home_dir.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                system_cfg.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ];

        let env_state = EnvFixState::new();
        let git_bin = env_state.resolve_git_program(None);
        let run_git = |cwd: &Path, args: &[&str]| {
            let spec = platform::build_git_command_spec(
                platform::current_platform(),
                Some(&git_bin),
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let os_spec = OsCommandSpec {
                program: OsString::from(&git_bin),
                args: args.iter().map(OsString::from).collect(),
                cwd: Some(cwd.to_path_buf()),
                policy: spec.policy,
            };
            let mut cmd = platform::build_std_command_os(&os_spec);
            for (k, v) in &iso_envs {
                cmd.env(k, v);
            }
            let out = cmd.output().expect("run isolated git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };

        for dir in [&repo_a_dir, &repo_b_dir] {
            fs::create_dir_all(dir).expect("create repo dir");
            run_git(dir, &["init", "--template=", "-b", "main"]);
            fs::write(dir.join("README.md"), b"lock-order\n").expect("write README");
            run_git(dir, &["add", "README.md"]);
            run_git(
                dir,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "-c",
                    "tag.gpgsign=false",
                    "commit",
                    "-m",
                    "init",
                ],
            );
        }

        let manager = RepoManager::with_env_and_data_dir_shared(env_state, &data_dir);
        manager.set_git_env_overrides(iso_envs);

        // 连续 20 轮同步屏障并发：每轮同时登记待交付 A 仓 + 打开 B 仓绑定最后一窗，
        // 再通过同步屏障让线程 1 并发开窗 A（消费待交付）与线程 2 并发关闭 B 仓最后一窗（摘除会话）
        for round in 0..20u64 {
            let (ha, _) = manager
                .open_repo_handle(&repo_a_dir, None)
                .await
                .expect("open repo A");
            let canon_a = resolve_canonical_repo_paths(&repo_a_dir).expect("canon repo A");
            manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
                raw_target_path: repo_a_dir.clone(),
                canonical_worktree_root: canon_a.worktree_root,
                canonical_git_dir: canon_a.git_dir,
                canonical_common_dir: canon_a.common_dir,
                expected_repo_id: ha.repo_id().to_string(),
                session_generation: ha.session_generation(),
                operation_id: format!("op-lock-order-a-{round}"),
                clone_generation: round + 1,
                worktree_identity: canon_a.worktree_identity,
                git_dir_identity: canon_a.git_dir_identity,
                common_dir_identity: canon_a.common_dir_identity,
            });

            let (hb, _) = manager
                .open_repo_handle(&repo_b_dir, None)
                .await
                .expect("open repo B");
            let win_b = format!("win-b-lock-order-{round}");
            manager.bind_window_repo(&win_b, hb.repo_id());

            /// 有界双方同步门闩（基于 `Mutex + Condvar::wait_timeout`，绝不永久阻塞线程池，RES-R1-P2-02）
            struct BoundedTwoPartyGate {
                state: StdMutex<(usize, bool)>,
                cv: std::sync::Condvar,
            }
            impl BoundedTwoPartyGate {
                fn new() -> Self {
                    Self {
                        state: StdMutex::new((0, false)),
                        cv: std::sync::Condvar::new(),
                    }
                }
                fn wait_bounded(&self, timeout: Duration) -> Result<(), &'static str> {
                    let deadline = Instant::now() + timeout;
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.1 {
                        return Err("gate aborted");
                    }
                    guard.0 += 1;
                    if guard.0 >= 2 {
                        self.cv.notify_all();
                        return Ok(());
                    }
                    while guard.0 < 2 && !guard.1 {
                        let rem = deadline.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            guard.1 = true;
                            self.cv.notify_all();
                            return Err("gate timed out");
                        }
                        let (next_guard, wait_res) =
                            self.cv.wait_timeout(guard, rem).unwrap_or_else(|e| e.into_inner());
                        guard = next_guard;
                        if wait_res.timed_out() && guard.0 < 2 {
                            guard.1 = true;
                            self.cv.notify_all();
                            return Err("gate timed out");
                        }
                    }
                    if guard.1 {
                        Err("gate aborted")
                    } else {
                        Ok(())
                    }
                }
                fn abort(&self) {
                    let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.1 = true;
                    self.cv.notify_all();
                }
            }

            let start_gate = Arc::new(BoundedTwoPartyGate::new());
            let mgr_a = Arc::clone(&manager);
            let path_a = repo_a_dir.clone();
            let gate_a = Arc::clone(&start_gate);
            let win_a = format!("win-a-lock-order-{round}");
            let mut open_a_fut = tokio::spawn(async move {
                let gate_wait = tokio::task::spawn_blocking(move || {
                    gate_a.wait_bounded(Duration::from_secs(3))
                })
                .await
                .expect("join gate_a");
                assert!(gate_wait.is_ok(), "bounded start gate A failed: {gate_wait:?}");
                let prep = mgr_a
                    .begin_focus_or_open_repo(WindowFocusRequest {
                        path: path_a.to_string_lossy().into_owned(),
                        preferred_window_label: Some(win_a),
                        request_id: format!("req-lock-order-a-{round}"),
                    })
                    .await
                    .expect("begin open repo A");
                match prep {
                    WindowFocusPreparation::ReservedNew(pending) => {
                        let _ = pending.commit().await.expect("commit open repo A");
                    }
                    WindowFocusPreparation::FocusedExisting { .. }
                    | WindowFocusPreparation::ReservedConcurrent { .. } => {
                        panic!("expected ReservedNew for fresh repo A in round {round}");
                    }
                }
            });

            let mgr_b = Arc::clone(&manager);
            let gate_b = Arc::clone(&start_gate);
            let win_b_clone = win_b.clone();
            let mut close_b_fut = tokio::task::spawn_blocking(move || {
                let gate_wait = gate_b.wait_bounded(Duration::from_secs(3));
                assert!(gate_wait.is_ok(), "bounded start gate B failed: {gate_wait:?}");
                mgr_b
                    .release_window_and_close_session(&win_b_clone)
                    .expect("close last window for repo B must detach session")
            });

            let round_deadline = Instant::now() + Duration::from_secs(8);
            let open_res = tokio::time::timeout(
                round_deadline.saturating_duration_since(Instant::now()),
                &mut open_a_fut,
            )
            .await;
            let close_res = tokio::time::timeout(
                round_deadline.saturating_duration_since(Instant::now()),
                &mut close_b_fut,
            )
            .await;
            if open_res.is_err() || close_res.is_err() {
                start_gate.abort();
                open_a_fut.abort();
                close_b_fut.abort();
                let _ = tokio::time::timeout(Duration::from_secs(2), open_a_fut).await;
                let _ = tokio::time::timeout(Duration::from_secs(2), close_b_fut).await;
                panic!(
                    "round {round} timed out (open_ok={}, close_ok={}): lock-order inversion deadlock detected between pending clone open and window close",
                    open_res.is_ok(),
                    close_res.is_ok()
                );
            }
            open_res
                .expect("open timeout")
                .expect("join open A");
            let closed_b = close_res
                .expect("close timeout")
                .expect("join close B");
            closed_b.wait_for_watcher_stop().await;

            // 释放本轮 A 仓窗口准备下一轮
            let win_a_cleanup = format!("win-a-lock-order-{round}");
            if let Some(closed_a) = manager.release_window_and_close_session(&win_a_cleanup) {
                closed_a.wait_for_watcher_stop().await;
            }
        }
    });
}

/// RES-R1-P1-02：已认领的 Clone 交付预期在途期间，既阻断并发开窗绕过打开替代仓 B，也让合法同路径并发开窗等待交付完成转为 `FocusedExisting`
#[test]
fn res_r2_p1_02_claimed_clone_delivery_blocks_concurrent_drift_and_waits_for_commit() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread rt");
    rt.block_on(async {
        let root = TestTempDir::new("res-r2-p1-02-claimed-delivery");
        let data_dir = root.path().join("app-data");
        let repo_a = root.path().join("target-repo");
        let repo_b_stage = root.path().join("replacement-repo");
        let repo_a_backup = root.path().join("target-repo-backup");
        init_test_repo(&repo_a);
        init_test_repo(&repo_b_stage);

        let manager = RepoManager::with_data_dir_shared(&data_dir);

        // 场景 1：请求 A 认领 Clone 交付但尚未提交 -> 磁盘路径被替换成替代仓 B -> 并发请求 2 必须被拒绝（StaleState），绝不能绕过保护打开 B
        let (ha, _) = manager
            .open_repo_handle(&repo_a, None)
            .await
            .expect("open repo A");
        let canon_a = resolve_canonical_repo_paths(&repo_a).expect("canon A");
        manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
            raw_target_path: repo_a.clone(),
            canonical_worktree_root: canon_a.worktree_root.clone(),
            canonical_git_dir: canon_a.git_dir.clone(),
            canonical_common_dir: canon_a.common_dir.clone(),
            expected_repo_id: ha.repo_id().to_string(),
            session_generation: ha.session_generation(),
            operation_id: "op-res-p1-02-drift".to_string(),
            clone_generation: 1,
            worktree_identity: canon_a.worktree_identity,
            git_dir_identity: canon_a.git_dir_identity,
            common_dir_identity: canon_a.common_dir_identity,
        });

        let prep_a = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-a-1".to_string()),
                request_id: "req-a-1".to_string(),
            })
            .await
            .expect("first claim must succeed");
        let pending_a = match prep_a {
            WindowFocusPreparation::ReservedNew(p) => p,
            other => panic!("expected ReservedNew, got {other:?}"),
        };

        // 在请求 A 认领且未 commit 期间把目标路径替换成替代仓 B
        fs::rename(&repo_a, &repo_a_backup).expect("move A away");
        fs::rename(&repo_b_stage, &repo_a).expect("swap B into target path");

        let err_b = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-b-bypass".to_string()),
                request_id: "req-b-bypass".to_string(),
            })
            .await
            .expect_err("concurrent open during claimed delivery drift must be rejected");
        assert_eq!(err_b.code, AppErrorCode::StaleState);
        assert!(
            manager.repo_id_for_window("win-b-bypass").is_none(),
            "replacement repo B must never bind a window"
        );

        // 请求 A 最终提交时也会检出漂移并完整清理原会话
        let commit_err = pending_a
            .commit()
            .await
            .expect_err("original claimed delivery commit must reject drift");
        assert_eq!(commit_err.code, AppErrorCode::StaleState);

        // 场景 2：恢复合法原仓，登记新交付预期；请求 1 认领在途时请求 2 并发到达，必须等待请求 1 提交成功并转为 FocusedExisting
        fs::rename(&repo_a, &repo_b_stage).expect("move B back");
        fs::rename(&repo_a_backup, &repo_a).expect("restore A");

        let (ha2, _) = manager
            .open_repo_handle(&repo_a, None)
            .await
            .expect("reopen repo A");
        let canon_a2 = resolve_canonical_repo_paths(&repo_a).expect("canon A2");
        manager.record_clone_delivery_expectation(CloneDeliveryExpectation {
            raw_target_path: repo_a.clone(),
            canonical_worktree_root: canon_a2.worktree_root,
            canonical_git_dir: canon_a2.git_dir,
            canonical_common_dir: canon_a2.common_dir,
            expected_repo_id: ha2.repo_id().to_string(),
            session_generation: ha2.session_generation(),
            operation_id: "op-res-p1-02-wait".to_string(),
            clone_generation: 2,
            worktree_identity: canon_a2.worktree_identity,
            git_dir_identity: canon_a2.git_dir_identity,
            common_dir_identity: canon_a2.common_dir_identity,
        });

        let prep_1 = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_a.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-a-primary".to_string()),
                request_id: "req-a-primary".to_string(),
            })
            .await
            .expect("primary claim succeeds");
        let pending_1 = match prep_1 {
            WindowFocusPreparation::ReservedNew(p) => p,
            other => panic!("expected ReservedNew, got {other:?}"),
        };

        let mgr_waiter = Arc::clone(&manager);
        let path_waiter = repo_a.to_string_lossy().into_owned();
        let waiter_task = tokio::spawn(async move {
            mgr_waiter
                .begin_focus_or_open_repo(WindowFocusRequest {
                    path: path_waiter,
                    preferred_window_label: Some("win-a-secondary".to_string()),
                    request_id: "req-a-secondary".to_string(),
                })
                .await
        });

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !waiter_task.is_finished(),
            "concurrent opener must wait while claimed clone delivery is still in-flight"
        );

        let resp_1 = pending_1.commit().await.expect("primary commit succeeds");
        assert_eq!(resp_1.outcome, WindowFocusOutcome::OpenedNew);
        assert_eq!(resp_1.window_label, "win-a-primary");

        let prep_2 = tokio::time::timeout(Duration::from_secs(5), waiter_task)
            .await
            .expect("waiter must wake promptly after commit")
            .expect("join waiter")
            .expect("waiter must resolve to FocusedExisting");
        match prep_2 {
            WindowFocusPreparation::FocusedExisting { response, .. } => {
                assert_eq!(response.outcome, WindowFocusOutcome::FocusedExisting);
                assert_eq!(response.window_label, "win-a-primary");
                assert_eq!(response.repo_id, ha2.repo_id());
            }
            other => panic!("expected FocusedExisting after primary commit, got {other:?}"),
        }
    });
}

/// RES-R1-P1-03：异步目录与交付验证完成后、最终提交锁前若会话被关闭，统一锁序复核必须拒绝提交且不绑定窗口
#[test]
fn res_r2_p1_03_commit_rechecks_session_and_reservation_after_async_verify() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread rt");
    rt.block_on(async {
        let root = TestTempDir::new("res-r2-p1-03-post-async-recheck");
        let data_dir = root.path().join("app-data");
        let repo_dir = root.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::with_data_dir_shared(&data_dir);
        let prep = manager
            .begin_focus_or_open_repo(WindowFocusRequest {
                path: repo_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-recheck".to_string()),
                request_id: "req-recheck".to_string(),
            })
            .await
            .expect("begin open");
        let pending = match prep {
            WindowFocusPreparation::ReservedNew(p) => p,
            other => panic!("expected ReservedNew, got {other:?}"),
        };
        let repo_id = pending.repo_id().to_string();
        let mgr_for_hook = Arc::clone(&manager);
        let repo_id_for_hook = repo_id.clone();

        let err = pending
            .commit_with_cleanup_after_async_verify_hook(move || async move {
                let closed = mgr_for_hook
                    .close_repo_session(&repo_id_for_hook)
                    .expect("close session during post-verify window");
                closed.wait_for_watcher_stop().await;
            })
            .await
            .expect_err("commit must fail when session closed after async verify");
        assert_eq!(err.error.code, AppErrorCode::StaleState);
        assert!(
            manager.repo_id_for_window("win-recheck").is_none(),
            "window must never bind to a closed session"
        );
        assert!(
            manager.window_label_for_repo(&repo_id).is_none(),
            "closed repo must not have any bound window"
        );
    });
}
