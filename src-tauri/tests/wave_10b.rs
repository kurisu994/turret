//! 波次 10B 跨模块集成测试：验证仓库管理器 (10B.1)、Git 只读扫描引擎 (10B.2)、IPC 接线与原生系统凭据 (10B.4)

mod support;

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier as StdBarrier, Mutex};
use std::time::{Duration, Instant};

use support::fixtures::FixtureRepo;
use tokio::sync::{Barrier, Notify};
use turret_lib::ai::keychain::{
    map_keychain_error, normalize_account_name, sanitize_keychain_diagnostic, KeychainBackend,
    KeychainBackendError, KeychainManager, OsKeychainBackend, SecretAccountMetadata, SecretString,
    DEFAULT_SECRET_CACHE_TTL, KEYCHAIN_METADATA_FILE_NAME, KEYCHAIN_SERVICE,
};
use turret_lib::env_fix::{CancellationToken, EnvFixState};
use turret_lib::git::reader::{self, RawDiffBasis, RepoScanResult, EMPTY_TREE_OID};
use turret_lib::ipc::{
    AppError, AppErrorCode, FileChangeStatus, HeadKind, RepoOperationKind, RepoSnapshot,
};
use turret_lib::platform::{strip_inherited_git_env, ExclusiveTempDir};
use turret_lib::repo_manager::{RepoManager, WriteOpRequest, REPO_SNAPSHOT_UPDATED_EVENT};
use turret_lib::{commands, create_tauri_builder, dispatch_ipc_smoke, execute_ipc_smoke_report};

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

fn run_fixture_git_ok(repo: &FixtureRepo, args: &[&str]) -> std::process::Output {
    let output = repo
        .git_command(args)
        .output()
        .expect("execute fixture git command");
    assert!(
        output.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn run_isolated_git_ok(
    worktree_root: &Path,
    empty_gitconfig: &Path,
    env_state: &EnvFixState,
    args: &[&str],
) -> std::process::Output {
    let git_bin = env_state.resolve_git_program(None);
    let mut cmd = std::process::Command::new(git_bin);
    strip_inherited_git_env(&mut cmd);
    let output = cmd
        .current_dir(worktree_root)
        .env("GIT_CONFIG_GLOBAL", empty_gitconfig)
        .env("GIT_CONFIG_SYSTEM", empty_gitconfig)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Turret Test")
        .env("GIT_AUTHOR_EMAIL", "test@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret Test")
        .env("GIT_COMMITTER_EMAIL", "test@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .args(args)
        .output()
        .expect("execute isolated git command");
    assert!(
        output.status.success(),
        "isolated git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

async fn scan_ok(id: &str, path: &Path, state_ver: u64, env: &EnvFixState) -> RepoScanResult {
    reader::scan_repo_snapshot(id, path, state_ver, 1, env, None)
        .await
        .expect("readonly scan_repo_snapshot should succeed")
}

/// 在不修改进程全局工作目录的前提下，基于当前目录构造指向目标目录的相对路径别名
fn build_relative_path_from_cwd(target: &Path) -> PathBuf {
    let cwd = fs::canonicalize(std::env::current_dir().expect("read current_dir"))
        .expect("canonicalize current_dir");
    let canon_target = fs::canonicalize(target).expect("canonicalize target path");

    let cwd_comps: Vec<Component<'_>> = cwd.components().collect();
    let tgt_comps: Vec<Component<'_>> = canon_target.components().collect();

    let mut common = 0usize;
    while common < cwd_comps.len()
        && common < tgt_comps.len()
        && cwd_comps[common] == tgt_comps[common]
    {
        common += 1;
    }

    // 跨盘符（如 Windows 不同盘根）时回退为含 `..` 的绝对别名路径
    if common == 0 {
        return canon_target.join("src").join("..");
    }

    let mut rel = PathBuf::new();
    for _ in common..cwd_comps.len() {
        rel.push("..");
    }
    for comp in &tgt_comps[common..] {
        rel.push(comp.as_os_str());
    }
    if rel.as_os_str().is_empty() {
        rel.push(".");
    }
    rel
}

/// 在运行时识别 POSIX 宿主并创建目录符号链接（零平台 `#[cfg]`）
fn create_dir_symlink_if_posix(target: &Path, link: &Path) -> bool {
    if !matches!(std::env::consts::OS, "macos" | "linux") {
        return false;
    }
    let status = std::process::Command::new("ln")
        .arg("-s")
        .arg(target)
        .arg(link)
        .status();
    matches!(status, Ok(code) if code.success())
}

fn has_file(snapshot: &RepoSnapshot, path: &str) -> bool {
    snapshot.files.iter().any(|entry| entry.repo_path == path)
}

#[test]
fn wave_10b_repo_manager_alias_convergence_write_isolation_and_readonly_concurrency() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new_shared(EnvFixState::new());

        // 1. 路径别名（根、子目录、父级导航、相对路径、可选 POSIX 符号链接）并发打开收敛同一句柄
        let repo = FixtureRepo::normal_repo(10_201);
        let subdir = repo.path().join("src");
        let parent_alias = subdir.join("..");
        let rel_alias = build_relative_path_from_cwd(repo.path());
        let mut aliases = vec![repo.path().to_path_buf(), subdir, parent_alias, rel_alias];

        let symlink_path = repo.root_dir().join("alias-symlink");
        if create_dir_symlink_if_posix(repo.path(), &symlink_path) {
            aliases.push(symlink_path);
        }

        let start_barrier = Arc::new(Barrier::new(aliases.len()));
        let mut open_tasks = Vec::with_capacity(aliases.len());
        for alias in aliases {
            let mgr = Arc::clone(&manager);
            let barrier = Arc::clone(&start_barrier);
            open_tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                mgr.open_repo_handle(&alias, None).await
            }));
        }

        let mut opened_handles = Vec::with_capacity(open_tasks.len());
        for task in open_tasks {
            let (handle, snap) = task
                .await
                .expect("join concurrent open task")
                .expect("open repo alias should succeed");
            assert_eq!(snap.repo_id, handle.repo_id());
            opened_handles.push(handle);
        }

        let first = &opened_handles[0];
        for other in &opened_handles[1..] {
            assert_eq!(other.repo_id(), first.repo_id());
            assert!(Arc::ptr_eq(first, other));
        }

        // linked worktree 应以独立 git_dir 注册为不同 repo_id
        let linked = FixtureRepo::linked_worktree(10_202);
        let (main_handle, _) = manager
            .open_repo_handle(linked.main_repo_path(), None)
            .await
            .expect("open main repo of linked worktree");
        let (wt_handle, _) = manager
            .open_repo_handle(linked.worktree_path(), None)
            .await
            .expect("open linked worktree");
        assert!(!main_handle.is_linked_worktree());
        assert!(wt_handle.is_linked_worktree());
        assert_ne!(main_handle.repo_id(), wt_handle.repo_id());

        // 2. 同仓多写严格串行（活跃写峰值 == 1）
        let repo_a = FixtureRepo::normal_repo(10_203);
        let repo_b = FixtureRepo::normal_repo(10_204);
        let (handle_a, _) = manager
            .open_repo_handle(repo_a.path(), None)
            .await
            .expect("open repo A");
        let (handle_b, _) = manager
            .open_repo_handle(repo_b.path(), None)
            .await
            .expect("open repo B");

        let active_writes = Arc::new(AtomicUsize::new(0));
        let peak_writes = Arc::new(AtomicUsize::new(0));
        let serial_barrier = Arc::new(Barrier::new(4));
        let mut serial_tasks = Vec::with_capacity(4);
        for idx in 0..4usize {
            let handle = Arc::clone(&handle_a);
            let active = Arc::clone(&active_writes);
            let peak = Arc::clone(&peak_writes);
            let barrier = Arc::clone(&serial_barrier);
            serial_tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let req = WriteOpRequest::new(format!("serial-op-{idx}"));
                handle
                    .execute_write(req, None, move |_ctx| async move {
                        let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(cur, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok(idx)
                    })
                    .await
            }));
        }

        let mut prev_versions = Vec::with_capacity(4);
        for task in serial_tasks {
            let outcome = task
                .await
                .expect("join serial write task")
                .expect("serial write should succeed");
            prev_versions.push(outcome.snapshot.state_version);
        }
        assert_eq!(peak_writes.load(Ordering::SeqCst), 1);
        prev_versions.sort_unstable();
        prev_versions.dedup();
        assert_eq!(prev_versions.len(), 4);

        // 3. 跨仓写操作并发互不阻塞
        let cross_barrier = Arc::new(Barrier::new(2));
        let ha_cross = Arc::clone(&handle_a);
        let hb_cross = Arc::clone(&handle_b);
        let b1 = Arc::clone(&cross_barrier);
        let b2 = Arc::clone(&cross_barrier);

        let task_a = tokio::spawn(async move {
            let req = WriteOpRequest::new("cross-a");
            ha_cross
                .execute_write(req, None, move |_ctx| async move {
                    b1.wait().await;
                    Ok(())
                })
                .await
        });
        let task_b = tokio::spawn(async move {
            let req = WriteOpRequest::new("cross-b");
            hb_cross
                .execute_write(req, None, move |_ctx| async move {
                    b2.wait().await;
                    Ok(())
                })
                .await
        });

        let res_a = tokio::time::timeout(Duration::from_secs(5), task_a)
            .await
            .expect("cross-repo write A must not block on repo B")
            .expect("join write A");
        let res_b = tokio::time::timeout(Duration::from_secs(5), task_b)
            .await
            .expect("cross-repo write B must not block on repo A")
            .expect("join write B");
        assert!(res_a.is_ok());
        assert!(res_b.is_ok());

        // 4. 持写锁期间 AI 上下文 / 语法高亮纯读任务零阻塞
        let write_entered = Arc::new(Notify::new());
        let release_write = Arc::new(Notify::new());
        let entered_tx = Arc::clone(&write_entered);
        let release_rx = Arc::clone(&release_write);
        let ha_hold = Arc::clone(&handle_a);

        let holder_task = tokio::spawn(async move {
            let req = WriteOpRequest::new("hold-write-lock");
            ha_hold
                .execute_write(req, None, move |_ctx| async move {
                    entered_tx.notify_one();
                    release_rx.notified().await;
                    Ok(())
                })
                .await
        });

        write_entered.notified().await;

        let fixed = tokio::time::timeout(
            Duration::from_secs(3),
            handle_a.read_fixed_index_snapshot(None),
        )
        .await
        .expect("fixed index readonly read must not block on write lock")
        .expect("read_fixed_index_snapshot should succeed");
        assert_eq!(fixed.repo_id, handle_a.repo_id());

        let readonly_val = tokio::time::timeout(
            Duration::from_secs(3),
            handle_a.run_readonly_task(None, |ctx| async move {
                assert_eq!(ctx.snapshot.repo_id, ctx.fixed_index_snapshot.repo_id);
                Ok(ctx.worktree_root.join("README.md").is_file())
            }),
        )
        .await
        .expect("AI / highlight readonly task must not block on write lock")
        .expect("readonly task should succeed");
        assert!(readonly_val);

        release_write.notify_one();
        holder_task
            .await
            .expect("join lock holder")
            .expect("holder write should finish cleanly");
    });
}

#[test]
fn wave_10b_repo_manager_lock_stale_terminal_rescan_and_late_read_rejection() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let repo = FixtureRepo::normal_repo(10_205);
        let empty_cfg = repo.root_dir().join("isolated-empty.gitconfig");
        fs::write(&empty_cfg, b"").expect("create isolated gitconfig");

        let (handle, initial_snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        assert_eq!(initial_snap.state_version, 1);
        assert_eq!(initial_snap.index_version, 1);
        assert!(!handle.needs_recovery());

        let mut subscriber = handle.subscribe();

        // 1. 外部 index.lock 返回 ExternalLock 且原样保留锁文件；删锁后重试成功
        let lock_path = handle.git_dir().join("index.lock");
        let lock_sentinel = b"external-git-lock-holder-10b\n";
        fs::write(&lock_path, lock_sentinel).expect("create external index.lock");

        let lock_req = WriteOpRequest::new("op-locked");
        let lock_err = handle
            .execute_write(lock_req, None, |_ctx| async { Ok(()) })
            .await
            .expect_err("write must be blocked by external index.lock");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert!(lock_err.retryable);
        let actual_lock = fs::read(&lock_path).expect("lock must remain untouched");
        assert_eq!(actual_lock, lock_sentinel);

        fs::remove_file(&lock_path).expect("remove external index.lock");
        let unlock_req = WriteOpRequest::new("op-after-unlock");
        let after_unlock = handle
            .execute_write(unlock_req, None, |_ctx| async { Ok(()) })
            .await
            .expect("write should succeed after lock removal");
        assert_eq!(after_unlock.snapshot.state_version, 2);

        // 2. 过期写请求返回 StaleState 并携带最新版本号
        let (cur_state, cur_index) = handle.current_versions();
        let stale_state_req = WriteOpRequest::new("op-stale-state")
            .with_expected_versions(Some(cur_state - 1), Some(cur_index));
        let stale_state_err = handle
            .execute_write(stale_state_req, None, |_ctx| async { Ok(()) })
            .await
            .expect_err("stale state_version must be rejected");
        assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_state_err.latest_state_version, Some(cur_state));
        assert_eq!(stale_state_err.latest_index_version, Some(cur_index));

        let stale_index_req = WriteOpRequest::new("op-stale-index")
            .with_expected_versions(Some(cur_state), Some(cur_index + 10));
        let stale_index_err = handle
            .execute_write(stale_index_req, None, |_ctx| async { Ok(()) })
            .await
            .expect_err("stale index_version must be rejected");
        assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_index_err.latest_state_version, Some(cur_state));
        assert_eq!(stale_index_err.latest_index_version, Some(cur_index));

        // 3. 写失败终态强制重读并推进 state_version / index_version，且广播新快照（严格隔离 Git 配置）
        let (before_fail_state, before_fail_index) = handle.current_versions();
        let fail_req = WriteOpRequest::new("op-fail-partial");
        let cfg_for_closure = empty_cfg.clone();
        let fail_err = handle
            .execute_write(fail_req, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("fail_partial.txt"), b"partial\n")
                    .expect("write fail_partial.txt");
                run_isolated_git_ok(
                    &ctx.worktree_root,
                    &cfg_for_closure,
                    &ctx.env_state,
                    &["add", "fail_partial.txt"],
                );
                Err::<(), AppError>(AppError::hook_failed(
                    "simulated hook rejection",
                    Some(1),
                    Some("hook failed".to_string()),
                    Some(ctx.operation_id),
                    None,
                    None,
                ))
            })
            .await
            .expect_err("simulated write failure must propagate");
        assert_eq!(fail_err.code, AppErrorCode::HookFailed);
        assert_eq!(fail_err.latest_state_version, Some(before_fail_state + 1));
        assert_eq!(fail_err.latest_index_version, Some(before_fail_index + 1));
        assert!(has_file(&handle.latest_snapshot(), "fail_partial.txt"));
        assert!(subscriber.has_changed().expect("watch subscriber active"));
        let broadcasted = subscriber.borrow_and_update().clone();
        assert_eq!(broadcasted.state_version, before_fail_state + 1);

        // 4. 写前取消与写中取消终态均强制重读且单调递增版本
        let (before_pre_cancel, _) = handle.current_versions();
        let pre_cancel = CancellationToken::new();
        pre_cancel.cancel();
        let pre_req = WriteOpRequest::new("op-pre-cancel");
        let pre_cancel_err = handle
            .execute_write(pre_req, Some(&pre_cancel), |_ctx| async { Ok(()) })
            .await
            .expect_err("pre-cancelled write must return Cancelled");
        assert_eq!(pre_cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(
            pre_cancel_err.latest_state_version,
            Some(before_pre_cancel + 1)
        );

        let (before_mid_cancel, _) = handle.current_versions();
        let mid_cancel = CancellationToken::new();
        let mid_req = WriteOpRequest::new("op-mid-cancel");
        let mid_cancel_err = handle
            .execute_write(mid_req, Some(&mid_cancel), |ctx| async move {
                fs::write(ctx.worktree_root.join("mid_cancel.txt"), b"mid\n")
                    .expect("write mid_cancel.txt");
                if let Some(tok) = ctx.cancel.as_ref() {
                    tok.cancel();
                }
                Err::<(), AppError>(AppError::cancelled(
                    Some(ctx.operation_id),
                    "cancelled mid-flight",
                    None,
                    None,
                ))
            })
            .await
            .expect_err("mid-cancelled write must return Cancelled");
        assert_eq!(mid_cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(
            mid_cancel_err.latest_state_version,
            Some(before_mid_cancel + 1)
        );
        assert!(has_file(&handle.latest_snapshot(), "mid_cancel.txt"));

        // 5. 迟到旧读被代际与 read_seq 守卫自动拒收，绝不覆写已发布的新版本
        let stale_ticket = handle.begin_read_ticket();
        assert!(stale_ticket.read_seq > 0);
        let stale_scan = reader::scan_repo_snapshot(
            handle.repo_id(),
            handle.worktree_root(),
            stale_ticket.captured_state_version,
            stale_ticket.captured_index_version,
            &env_state,
            None,
        )
        .await
        .expect("capture stale read scan");

        let newer_req = WriteOpRequest::new("op-advance-after-read");
        let newer_outcome = handle
            .execute_write(newer_req, None, |ctx| async move {
                fs::write(ctx.worktree_root.join("newer_write.txt"), b"fresh\n")
                    .expect("write newer_write.txt");
                Ok(())
            })
            .await
            .expect("write after ticket capture should succeed");

        let commit_outcome = handle
            .try_commit_read_scan(stale_ticket, stale_scan)
            .expect("same-repo stale scan should return Ok(rejected) rather than identity error");
        assert!(!commit_outcome.applied);
        assert!(commit_outcome.rejected_as_stale);
        assert_eq!(commit_outcome.snapshot, newer_outcome.snapshot);
        assert_eq!(handle.latest_snapshot(), newer_outcome.snapshot);
        assert!(has_file(&handle.latest_snapshot(), "newer_write.txt"));

        // recover_snapshot 在健康仓上也可安全执行并保持版本单调
        let recovered = handle
            .recover_snapshot(None)
            .await
            .expect("recover_snapshot should succeed");
        assert!(recovered.state_version >= newer_outcome.snapshot.state_version);
        assert!(!handle.needs_recovery());
    });
}

#[test]
fn wave_10b_repo_manager_close_reopen_single_queue_and_identity_drift() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();
        let manager = RepoManager::new_shared(env_state.clone());

        // 1. P0-01：持写锁期间关闭并立即重开同一物理仓，必须共享同一写队列（活跃写峰值 == 1）且版本单调不回退
        let repo = FixtureRepo::normal_repo(10_230);
        let (handle1, snap1) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo first time");
        assert_eq!(snap1.state_version, 1);
        let repo_id = handle1.repo_id().to_string();

        let active_writes = Arc::new(AtomicUsize::new(0));
        let peak_writes = Arc::new(AtomicUsize::new(0));
        let w1_entered = Arc::new(Notify::new());
        let w1_release = Arc::new(Notify::new());

        let h1 = Arc::clone(&handle1);
        let a1 = Arc::clone(&active_writes);
        let p1 = Arc::clone(&peak_writes);
        let entered_tx = Arc::clone(&w1_entered);
        let release_rx = Arc::clone(&w1_release);

        let w1_task = tokio::spawn(async move {
            h1.execute_write(
                WriteOpRequest::new("w1-before-close"),
                None,
                move |ctx| async move {
                    let cur = a1.fetch_add(1, Ordering::SeqCst) + 1;
                    p1.fetch_max(cur, Ordering::SeqCst);
                    fs::write(ctx.worktree_root.join("w1_hold.txt"), b"w1\n")
                        .expect("write w1_hold.txt");
                    entered_tx.notify_one();
                    release_rx.notified().await;
                    a1.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
        });

        w1_entered.notified().await;

        // 持锁期间关闭并立即重开同一物理仓库
        let _ = manager.close_repo(&repo_id);
        let (handle2, reopen_snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("reopen repo while W1 holds write lock");
        assert_eq!(handle2.repo_id(), repo_id);
        assert!(reopen_snap.state_version >= snap1.state_version);

        let w2_started = Arc::new(AtomicBool::new(false));
        let h2 = Arc::clone(&handle2);
        let a2 = Arc::clone(&active_writes);
        let p2 = Arc::clone(&peak_writes);
        let s2 = Arc::clone(&w2_started);

        let w2_task = tokio::spawn(async move {
            h2.execute_write(
                WriteOpRequest::new("w2-after-reopen"),
                None,
                move |ctx| async move {
                    s2.store(true, Ordering::SeqCst);
                    let cur = a2.fetch_add(1, Ordering::SeqCst) + 1;
                    p2.fetch_max(cur, Ordering::SeqCst);
                    fs::write(ctx.worktree_root.join("w2_after_reopen.txt"), b"w2\n")
                        .expect("write w2_after_reopen.txt");
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    a2.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .await
        });

        // W1 尚未释放锁时，W2 绝不能并发进入写闭包
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !w2_started.load(Ordering::SeqCst),
            "W2 entered write closure concurrently with W1 after close+reopen"
        );

        w1_release.notify_one();

        let w1_out = w1_task.await.expect("join w1").expect("w1 should succeed");
        let w2_out = w2_task.await.expect("join w2").expect("w2 should succeed");

        assert_eq!(peak_writes.load(Ordering::SeqCst), 1);
        assert!(w2_out.snapshot.state_version > w1_out.snapshot.state_version);

        // 完全释放外部句柄并关闭后再次重开，版本水位绝不回退到 1
        let version_before_full_close = w2_out.snapshot.state_version;
        let index_before_full_close = w2_out.snapshot.index_version;
        drop(handle1);
        drop(handle2);
        let _ = manager.close_repo(&repo_id);

        let (_handle3, snap_after_full_close) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("reopen after full close");
        assert!(snap_after_full_close.state_version >= version_before_full_close);
        assert!(snap_after_full_close.index_version >= index_before_full_close);

        // 2. P0-02：跨仓 try_commit_read_scan 与 .git 指针篡改身份漂移均必须返回 StaleState
        let linked_a = FixtureRepo::linked_worktree(10_231);
        let linked_b = FixtureRepo::linked_worktree(10_232);
        let (handle_a, _) = manager
            .open_repo_handle(linked_a.worktree_path(), None)
            .await
            .expect("open linked worktree A");

        // 跨仓 RepoScanResult 提交到 A 句柄必须被身份校验拦截为 StaleState
        let ticket_a = handle_a.begin_read_ticket();
        let foreign_scan =
            scan_ok(handle_a.repo_id(), linked_b.worktree_path(), 2, &env_state).await;
        let cross_err = handle_a
            .try_commit_read_scan(ticket_a, foreign_scan)
            .expect_err("foreign RepoScanResult must be rejected as StaleState");
        assert_eq!(cross_err.code, AppErrorCode::StaleState);

        // 外部篡改 A 工作树的 `.git` 指针文件指向 B 的独立 gitdir
        let foreign_dot_git =
            fs::read(linked_b.worktree_path().join(".git")).expect("read B .git pointer");
        fs::write(linked_a.worktree_path().join(".git"), &foreign_dot_git)
            .expect("tamper A .git pointer to point to B");

        let refresh_drift_err = handle_a
            .refresh_snapshot(None)
            .await
            .expect_err("refresh after .git pointer tampering must return StaleState");
        assert_eq!(refresh_drift_err.code, AppErrorCode::StaleState);

        let write_drift_err = handle_a
            .execute_write(WriteOpRequest::new("op-drift-write"), None, |_ctx| async {
                Ok(())
            })
            .await
            .expect_err("write after .git pointer tampering must return StaleState");
        assert_eq!(write_drift_err.code, AppErrorCode::StaleState);
    });
}

#[test]
fn wave_10b_git_reader_status_ignored_index_immutability_and_raw_diff_fallback() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();

        // 1. 两列状态、半选、未跟踪、新增/删除/重命名与 FixedIndexSnapshot（含 entries / snapshot_id）
        let partial_repo = FixtureRepo::partial_staged(10_210);
        let partial_path = partial_repo.path();
        let partial_scan = scan_ok("repo-partial", partial_path, 1, &env_state).await;

        let find_entry = |path: &str| {
            partial_scan
                .snapshot
                .files
                .iter()
                .find(|entry| entry.repo_path == path)
                .expect("expected status entry")
        };

        let partial_entry = find_entry("partial.txt");
        assert_eq!(partial_entry.index_status, FileChangeStatus::Modified);
        assert_eq!(partial_entry.worktree_status, FileChangeStatus::Modified);
        assert!(reader::is_partially_staged(partial_entry));

        let untracked_entry = find_entry("untracked_file.txt");
        assert_eq!(untracked_entry.index_status, FileChangeStatus::Untracked);
        assert_eq!(untracked_entry.worktree_status, FileChangeStatus::Untracked);
        assert!(!reader::is_partially_staged(untracked_entry));

        let added_entry = find_entry("added_file.txt");
        assert_eq!(added_entry.index_status, FileChangeStatus::Added);
        assert_eq!(added_entry.worktree_status, FileChangeStatus::Unmodified);

        let deleted_entry = find_entry("deleted_file.txt");
        assert_eq!(deleted_entry.index_status, FileChangeStatus::Deleted);
        assert_eq!(deleted_entry.worktree_status, FileChangeStatus::Unmodified);

        let renamed_entry = find_entry("new_rename.txt");
        assert_eq!(renamed_entry.index_status, FileChangeStatus::Renamed);
        assert_eq!(renamed_entry.old_path.as_deref(), Some("old_rename.txt"));

        assert_eq!(
            partial_scan.fixed_index_snapshot.files,
            partial_scan.snapshot.files
        );
        assert_eq!(
            partial_scan.fixed_index_snapshot.index_fingerprint,
            partial_scan.index_fingerprint
        );
        assert!(!partial_scan.fixed_index_snapshot.snapshot_id.is_empty());
        assert!(!partial_scan.fixed_index_snapshot.entries.is_empty());

        // 2. 冲突条目（UU 等）识别与计数
        let conflict_repo = FixtureRepo::merge_conflict(10_211);
        let cp = conflict_repo.path();
        let conflict_scan = scan_ok("repo-conflict", cp, 1, &env_state).await;
        let conflict_snap = &conflict_scan.snapshot;
        assert_eq!(conflict_snap.operation_kind, RepoOperationKind::Merging);
        assert_eq!(conflict_snap.conflict_count, 2);
        let expected_conflicts = vec!["a_conflict.txt".to_string(), "z_conflict.txt".to_string()];
        assert_eq!(conflict_snap.conflicted_paths, expected_conflicts);
        for entry in &conflict_snap.files {
            if entry.repo_path == "a_conflict.txt" || entry.repo_path == "z_conflict.txt" {
                assert!(entry.is_conflicted);
                assert_eq!(entry.index_status, FileChangeStatus::Conflicted);
                assert_eq!(entry.worktree_status, FileChangeStatus::Conflicted);
                assert!(!reader::is_partially_staged(entry));
            }
        }

        // 3. 已追踪且匹配 .gitignore 的文件修改不漏报 + 忽略大目录无噪声 + 重复纯读不改 .git/index
        let ignored_repo = FixtureRepo::normal_repo(10_212);
        ignored_repo
            .try_write_repo_file("tracked.log", b"tracked log v1\n")
            .expect("write tracked.log");
        run_fixture_git_ok(&ignored_repo, &["add", "tracked.log"]);
        run_fixture_git_ok(&ignored_repo, &["commit", "-m", "chore: track log file"]);

        ignored_repo
            .try_write_repo_file(".gitignore", b"*.log\nnode_modules/\n")
            .expect("write .gitignore");
        run_fixture_git_ok(&ignored_repo, &["add", ".gitignore"]);
        run_fixture_git_ok(&ignored_repo, &["commit", "-m", "chore: add gitignore"]);

        // 修改已被追踪但同时命中 *.log 忽略规则的文件
        ignored_repo
            .try_write_repo_file("tracked.log", b"tracked log v2 modified\n")
            .expect("modify tracked.log");
        // 构造未追踪且被忽略的目录文件噪声
        for idx in 0..20usize {
            let rel = format!("node_modules/pkg_{idx:02}/index.js");
            ignored_repo
                .try_write_repo_file(&rel, b"module.exports = 1;\n")
                .expect("write ignored node_modules file");
        }

        let git_dir = ignored_repo.path().join(".git");
        let index_path = git_dir.join("index");
        let before_index_bytes = fs::read(&index_path).expect("read index before");
        let before_index_mtime = fs::metadata(&index_path)
            .expect("stat index before")
            .modified()
            .expect("read index mtime");
        let before_fp = reader::compute_index_fingerprint(&git_dir).unwrap();

        let ip = ignored_repo.path();
        for round in 1..=3u64 {
            let scan = scan_ok("repo-ignored", ip, round, &env_state).await;
            let tracked_log = scan
                .snapshot
                .files
                .iter()
                .find(|entry| entry.repo_path == "tracked.log")
                .expect("tracked file matching .gitignore must not be missed");
            assert_eq!(tracked_log.worktree_status, FileChangeStatus::Modified);
            let has_noise = scan
                .snapshot
                .files
                .iter()
                .any(|entry| entry.repo_path.starts_with("node_modules/"));
            assert!(!has_noise);
        }

        let after_index_bytes = fs::read(&index_path).expect("read index after");
        let after_index_mtime = fs::metadata(&index_path)
            .expect("stat index after")
            .modified()
            .expect("read index mtime after");
        let after_fp = reader::compute_index_fingerprint(&git_dir).unwrap();
        assert_eq!(after_index_bytes, before_index_bytes);
        assert_eq!(after_index_mtime, before_index_mtime);
        assert_eq!(after_fp, before_fp);

        // 4. read_raw_diff：Unborn 空仓 Staged Diff、正常仓 Staged/Unstaged 与 LFS / 坏 Filter 只读兜底
        assert_eq!(EMPTY_TREE_OID, "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        let unborn_repo = FixtureRepo::empty_unborn(10_213);
        unborn_repo
            .try_write_repo_file("hello.txt", b"first unborn line\n")
            .expect("write unborn hello.txt");
        run_fixture_git_ok(&unborn_repo, &["add", "hello.txt"]);

        let unborn_diff = reader::read_raw_diff(
            unborn_repo.path(),
            RawDiffBasis::Staged,
            Some("hello.txt"),
            HeadKind::Unborn,
            &env_state,
            None,
        )
        .await
        .expect("read_raw_diff on unborn repo");
        let unborn_diff_text = String::from_utf8_lossy(&unborn_diff.raw_bytes);
        assert!(!unborn_diff.fallback.used_filter_fallback);
        assert!(unborn_diff_text.contains("+first unborn line"));

        let staged_partial = reader::read_raw_diff(
            partial_repo.path(),
            RawDiffBasis::Staged,
            Some("partial.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        )
        .await
        .expect("read staged diff on partial.txt");
        let staged_text = String::from_utf8_lossy(&staged_partial.raw_bytes);
        assert!(staged_text.contains("+version B"));
        assert!(!staged_text.contains("version C"));

        let unstaged_partial = reader::read_raw_diff(
            partial_repo.path(),
            RawDiffBasis::Unstaged,
            Some("partial.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        )
        .await
        .expect("read unstaged diff on partial.txt");
        let unstaged_text = String::from_utf8_lossy(&unstaged_partial.raw_bytes);
        assert!(unstaged_text.contains("-version B"));
        assert!(unstaged_text.contains("+version C"));

        // LFS 指针 + 失效 clean/smudge filter 只读兜底（工作区与 .git/index 必须完全不变）
        let lfs_repo = FixtureRepo::normal_repo(10_215);
        lfs_repo
            .try_write_repo_file(".gitattributes", b"*.bin filter=brokenlfs\n")
            .expect("write .gitattributes");
        let lfs_v1 = concat!(
            "version https://git-lfs.github.com/spec/v1\n",
            "oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n",
            "size 12345\n",
        );
        lfs_repo
            .try_write_repo_file("model.bin", lfs_v1.as_bytes())
            .expect("write model.bin v1");
        run_fixture_git_ok(&lfs_repo, &["add", ".gitattributes", "model.bin"]);
        run_fixture_git_ok(&lfs_repo, &["commit", "-m", "chore: commit lfs pointer"]);

        let lfs_v2 = concat!(
            "version https://git-lfs.github.com/spec/v1\n",
            "oid sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08\n",
            "size 67890\n",
        );
        lfs_repo
            .try_write_repo_file("model.bin", lfs_v2.as_bytes())
            .expect("write model.bin v2");

        run_fixture_git_ok(
            &lfs_repo,
            &[
                "config",
                "--local",
                "filter.brokenlfs.clean",
                "nonexistent-turret-filter-bin-404",
            ],
        );
        run_fixture_git_ok(
            &lfs_repo,
            &[
                "config",
                "--local",
                "filter.brokenlfs.smudge",
                "nonexistent-turret-filter-bin-404",
            ],
        );
        run_fixture_git_ok(
            &lfs_repo,
            &["config", "--local", "filter.brokenlfs.required", "true"],
        );

        let lfs_wt = lfs_repo.path().join("model.bin");
        let lfs_idx = lfs_repo.path().join(".git").join("index");
        let before_lfs_wt = fs::read(&lfs_wt).expect("read model before");
        let before_lfs_idx = fs::read(&lfs_idx).expect("read index before");
        let before_lfs_mtime = fs::metadata(&lfs_idx)
            .expect("stat lfs index before")
            .modified()
            .expect("read lfs index mtime");

        let lfs_diff = reader::read_raw_diff(
            lfs_repo.path(),
            RawDiffBasis::Unstaged,
            Some("model.bin"),
            HeadKind::Normal,
            &env_state,
            None,
        )
        .await
        .expect("read_raw_diff should recover via readonly filter fallback");

        assert!(lfs_diff.fallback.used_filter_fallback);
        assert!(lfs_diff.fallback.detected_lfs_pointer);
        let filters = &lfs_diff.fallback.detected_attributes_filters;
        assert!(filters.iter().any(|name| name == "brokenlfs"));
        assert!(lfs_diff.fallback.reason.is_some());
        let lfs_diff_text = String::from_utf8_lossy(&lfs_diff.raw_bytes);
        assert!(lfs_diff_text.contains("size 67890"));

        let after_lfs_wt = fs::read(&lfs_wt).expect("read model after");
        let after_lfs_idx = fs::read(&lfs_idx).expect("read index after");
        let after_lfs_mtime = fs::metadata(&lfs_idx)
            .expect("stat lfs index after")
            .modified()
            .expect("read lfs index mtime after");
        assert_eq!(after_lfs_wt, before_lfs_wt);
        assert_eq!(after_lfs_idx, before_lfs_idx);
        assert_eq!(after_lfs_mtime, before_lfs_mtime);
    });
}

#[test]
fn wave_10b_git_reader_p0_04_mtime_overwrite_fixed_snapshot_and_faulty_filter_open() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let env_state = EnvFixState::new();

        // 1. P0-04：相同内容覆写触发工作树文件 mtime 变化后，read_raw_diff(Unstaged) 绝不刷新 .git/index
        let mtime_repo = FixtureRepo::normal_repo(10_235);
        let readme_path = mtime_repo.path().join("README.md");
        let original_readme = fs::read(&readme_path).expect("read README.md");
        std::thread::sleep(Duration::from_millis(50));
        fs::write(&readme_path, &original_readme).expect("rewrite README.md with identical bytes");

        let git_dir = mtime_repo.path().join(".git");
        let index_path = git_dir.join("index");
        let before_bytes = fs::read(&index_path).expect("read index before unstaged diff");
        let before_mtime = fs::metadata(&index_path)
            .expect("stat index before")
            .modified()
            .expect("read index mtime before");
        let before_fp = reader::compute_index_fingerprint(&git_dir).unwrap();

        let full_unstaged = reader::read_raw_diff(
            mtime_repo.path(),
            RawDiffBasis::Unstaged,
            None,
            HeadKind::Normal,
            &env_state,
            None,
        )
        .await
        .expect("full unstaged diff after mtime-only rewrite");
        assert!(full_unstaged.raw_bytes.is_empty());

        let single_unstaged = reader::read_raw_diff(
            mtime_repo.path(),
            RawDiffBasis::Unstaged,
            Some("README.md"),
            HeadKind::Normal,
            &env_state,
            None,
        )
        .await
        .expect("single-file unstaged diff after mtime-only rewrite");
        assert!(single_unstaged.raw_bytes.is_empty());

        let after_bytes = fs::read(&index_path).expect("read index after unstaged diff");
        let after_mtime = fs::metadata(&index_path)
            .expect("stat index after")
            .modified()
            .expect("read index mtime after");
        let after_fp = reader::compute_index_fingerprint(&git_dir).unwrap();
        assert_eq!(after_bytes, before_bytes);
        assert_eq!(after_mtime, before_mtime);
        assert_eq!(after_fp, before_fp);

        // IndexFingerprint::content_equals 忽略仅 mtime 变化
        let mut fake_mtime_fp = before_fp.clone();
        fake_mtime_fp.modified_nanos = before_fp.modified_nanos.map(|n| n.saturating_add(9_999));
        assert!(before_fp.content_equals(&fake_mtime_fp));

        // 2. P1-10：FixedIndexSnapshot 固定内容与 read_raw_diff_for_fixed_snapshot 实仓验证
        let fixed_repo = FixtureRepo::normal_repo(10_236);
        fixed_repo
            .try_write_repo_file("README.md", b"# Fixed Snapshot Version B\n")
            .expect("write version B");
        run_fixture_git_ok(&fixed_repo, &["add", "README.md"]);

        let scan_b = scan_ok("repo-fixed-b", fixed_repo.path(), 1, &env_state).await;
        let fixed_b = scan_b.fixed_index_snapshot;
        assert!(!fixed_b.snapshot_id.is_empty());
        assert!(fixed_b
            .entries
            .iter()
            .any(|e| e.repo_path == "README.md" && !e.blob_oid.is_empty()));

        // Index 尚未变动前：基于固定快照读取 Staged Diff 必须返回 Version B
        let staged_before_mutate = reader::read_raw_diff_for_fixed_snapshot(
            &fixed_b,
            RawDiffBasis::Staged,
            Some("README.md"),
            &env_state,
            None,
        )
        .await
        .expect("read_raw_diff_for_fixed_snapshot before index mutation");
        let staged_before_text = String::from_utf8_lossy(&staged_before_mutate.raw_bytes);
        assert!(staged_before_text.contains("Fixed Snapshot Version B"));

        // 外部改写 Index 为 Version C
        fixed_repo
            .try_write_repo_file("README.md", b"# Mutated Index Version C\n")
            .expect("write version C");
        run_fixture_git_ok(&fixed_repo, &["add", "README.md"]);

        // 外部改写 Index 后：基于旧固定快照读取 Staged 单文件，绝不可静默返回新 Index 的 Version C
        let staged_after_mutate = reader::read_raw_diff_for_fixed_snapshot(
            &fixed_b,
            RawDiffBasis::Staged,
            Some("README.md"),
            &env_state,
            None,
        )
        .await;
        match staged_after_mutate {
            Ok(diff) => {
                let text = String::from_utf8_lossy(&diff.raw_bytes);
                assert!(
                    text.contains("Fixed Snapshot Version B"),
                    "fixed snapshot diff must reflect frozen version B, got: {text}"
                );
                assert!(
                    !text.contains("Mutated Index Version C"),
                    "fixed snapshot diff must never leak mutated version C, got: {text}"
                );
            }
            Err(err) => {
                assert_eq!(err.code, AppErrorCode::StaleState);
            }
        }

        // 外部改写 Index 后：全仓 Unstaged 固定快照读取无法保证一致性，必须返回 StaleState
        let unstaged_after_mutate = reader::read_raw_diff_for_fixed_snapshot(
            &fixed_b,
            RawDiffBasis::Unstaged,
            None,
            &env_state,
            None,
        )
        .await
        .expect_err("full-repo unstaged fixed snapshot diff after index change must fail stale");
        assert_eq!(unstaged_after_mutate.code, AppErrorCode::StaleState);

        // 3. P1-11：gitraw: 字面文件名与原始非 UTF-8 字节编码无碰撞且双向无损可逆
        let encoded_literal = reader::encode_repo_path_bytes(b"gitraw:ff");
        let encoded_raw = reader::encode_repo_path_bytes(&[0xff]);
        assert_ne!(encoded_literal, encoded_raw);
        assert_eq!(
            reader::decode_repo_path_bytes(&encoded_literal).expect("decode literal gitraw path"),
            b"gitraw:ff"
        );
        assert_eq!(
            reader::decode_repo_path_bytes(&encoded_raw).expect("decode raw non-utf8 path"),
            vec![0xff]
        );

        // 4. P1-15：必需 Filter 故障仓库调用 commands::repo_open 与 scan_repo_snapshot 必须受控降级成功
        let broken_filter_repo = FixtureRepo::normal_repo(10_237);
        broken_filter_repo
            .try_write_repo_file(".gitattributes", b"*.bin filter=brokenreq\n")
            .expect("write .gitattributes");
        broken_filter_repo
            .try_write_repo_file("artifact.bin", b"artifact payload v1\n")
            .expect("write artifact.bin v1");
        run_fixture_git_ok(
            &broken_filter_repo,
            &["add", ".gitattributes", "artifact.bin"],
        );
        run_fixture_git_ok(
            &broken_filter_repo,
            &["commit", "-m", "chore: commit filtered artifact"],
        );

        std::thread::sleep(Duration::from_millis(20));
        broken_filter_repo
            .try_write_repo_file("artifact.bin", b"artifact payload v2\n")
            .expect("modify artifact.bin");
        run_fixture_git_ok(
            &broken_filter_repo,
            &[
                "config",
                "--local",
                "filter.brokenreq.clean",
                "nonexistent-turret-req-filter-404",
            ],
        );
        run_fixture_git_ok(
            &broken_filter_repo,
            &[
                "config",
                "--local",
                "filter.brokenreq.smudge",
                "nonexistent-turret-req-filter-404",
            ],
        );
        run_fixture_git_ok(
            &broken_filter_repo,
            &["config", "--local", "filter.brokenreq.required", "true"],
        );

        let open_path_str = broken_filter_repo.path().to_string_lossy().into_owned();
        let opened_snap = commands::repo_open(open_path_str)
            .await
            .expect("commands::repo_open must succeed on faulty required-filter repo");
        assert!(opened_snap.repo_id.starts_with("repo-"));
        assert!(has_file(&opened_snap, "artifact.bin"));

        let degraded_scan = scan_ok(
            &opened_snap.repo_id,
            broken_filter_repo.path(),
            1,
            &env_state,
        )
        .await;
        assert!(degraded_scan.status_filter_degraded);
        assert!(degraded_scan.status_degraded_reason.is_some());
        assert!(has_file(&degraded_scan.snapshot, "artifact.bin"));

        let _ = RepoManager::shared().close_repo(&opened_snap.repo_id);
    });
}

#[test]
fn wave_10b_lib_ipc_wiring_external_write_invalidation_and_smoke_report() {
    let _builder = create_tauri_builder();
    assert_eq!(REPO_SNAPSHOT_UPDATED_EVENT, "turret:repo-snapshot-updated");

    let rt = build_current_thread_rt();
    rt.block_on(async {
        let repo = FixtureRepo::normal_repo(10_220);
        let repo_path_str = repo.path().to_string_lossy().into_owned();

        // 1. 直接通过 commands::repo_open 与 dispatch_ipc_smoke 打开临时仓并拉取快照
        let snap1 = commands::repo_open(repo_path_str.clone())
            .await
            .expect("commands::repo_open should succeed");
        assert!(snap1.repo_id.starts_with("repo-"));
        assert_eq!(snap1.state_version, 1);
        assert_eq!(snap1.index_version, 1);
        assert_eq!(snap1.head_kind, HeadKind::Normal);

        let smoke_open_val = dispatch_ipc_smoke(
            "repo_open",
            serde_json::json!({ "path": repo_path_str }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_open should succeed");
        let smoke_open_snap: RepoSnapshot =
            serde_json::from_value(smoke_open_val).expect("deserialize repo_open snapshot");
        assert_eq!(smoke_open_snap.repo_id, snap1.repo_id);
        assert_eq!(smoke_open_snap.state_version, snap1.state_version);

        let smoke_get_val = dispatch_ipc_smoke(
            "repo_get_snapshot",
            serde_json::json!({ "repoId": snap1.repo_id }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_get_snapshot should succeed");
        let smoke_get_snap: RepoSnapshot =
            serde_json::from_value(smoke_get_val).expect("deserialize repo_get_snapshot");
        assert_eq!(smoke_get_snap.state_version, snap1.state_version);
        assert_eq!(smoke_get_snap.index_version, snap1.index_version);

        // 2. 外部写入工作区后重读：旧快照失效且 state_version 递增（index_version 不变）
        repo.try_write_repo_file("external_wt.txt", b"written outside turret\n")
            .expect("write external_wt.txt");
        let snap2 = commands::repo_get_snapshot(snap1.repo_id.clone())
            .await
            .expect("repo_get_snapshot after external worktree write");
        assert!(snap2.state_version > snap1.state_version);
        assert_eq!(snap2.index_version, snap1.index_version);
        assert!(has_file(&snap2, "external_wt.txt"));

        // 3. 外部修改 .git/index 后重读：state_version 与 index_version 同步递增
        run_fixture_git_ok(&repo, &["add", "external_wt.txt"]);
        let snap3_val = dispatch_ipc_smoke(
            "repo_get_snapshot",
            serde_json::json!({ "repoId": snap1.repo_id }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_get_snapshot after external git add");
        let snap3: RepoSnapshot =
            serde_json::from_value(snap3_val).expect("deserialize post-index snapshot");
        assert!(snap3.state_version > snap2.state_version);
        assert!(snap3.index_version > snap2.index_version);
        let staged_entry = snap3
            .files
            .iter()
            .find(|entry| entry.repo_path == "external_wt.txt")
            .expect("external_wt.txt should appear as staged");
        assert_eq!(staged_entry.index_status, FileChangeStatus::Added);

        assert!(RepoManager::shared().close_repo(&snap1.repo_id));

        // 4. 验证 execute_ipc_smoke_report 保持全绿且已接线命令对未注册仓返回 InvalidInput
        let data_dir = ExclusiveTempDir::new_or_panic("turret-10b-ipc-smoke-data");
        let report = execute_ipc_smoke_report(
            Ok(data_dir.path().to_path_buf()),
            Some("main".to_string()),
            "wave-10b-integration",
        )
        .await
        .expect("execute_ipc_smoke_report must stay green");
        assert!(report.passed);
        assert_eq!(report.registered_command_count, 36);
        assert_eq!(report.repo_commit_error_code, AppErrorCode::InvalidInput);
        assert_eq!(report.ai_generate_error_code, AppErrorCode::InvalidInput);
    });
}

#[derive(Default)]
struct IntegrationMockState {
    entries: HashMap<(String, String), SecretString>,
    forced_get_error: Option<KeychainBackendError>,
    forced_set_error: Option<KeychainBackendError>,
    on_get_enter: Option<Arc<StdBarrier>>,
    on_get_resume: Option<Arc<StdBarrier>>,
    on_set_enter: Option<Arc<StdBarrier>>,
    on_set_resume: Option<Arc<StdBarrier>>,
}

struct IntegrationMockKeychain {
    state: Mutex<IntegrationMockState>,
    get_calls: AtomicUsize,
    set_calls: AtomicUsize,
    delete_calls: AtomicUsize,
}

impl IntegrationMockKeychain {
    fn new() -> Self {
        Self {
            state: Mutex::new(IntegrationMockState::default()),
            get_calls: AtomicUsize::new(0),
            set_calls: AtomicUsize::new(0),
            delete_calls: AtomicUsize::new(0),
        }
    }

    fn seed_entry(&self, service: &str, account: &str, secret: &str) {
        let mut guard = self.state.lock().expect("lock mock");
        let key = (service.to_string(), account.to_string());
        guard.entries.insert(key, SecretString::new(secret));
    }

    fn has_entry(&self, service: &str, account: &str) -> bool {
        let guard = self.state.lock().expect("lock mock");
        guard
            .entries
            .contains_key(&(service.to_string(), account.to_string()))
    }

    fn set_forced_get_error(&self, err: Option<KeychainBackendError>) {
        let mut guard = self.state.lock().expect("lock mock");
        guard.forced_get_error = err;
    }

    fn set_forced_set_error(&self, err: Option<KeychainBackendError>) {
        let mut guard = self.state.lock().expect("lock mock");
        guard.forced_set_error = err;
    }

    fn set_get_barriers(&self, enter: Arc<StdBarrier>, resume: Arc<StdBarrier>) {
        let mut guard = self.state.lock().expect("lock mock");
        guard.on_get_enter = Some(enter);
        guard.on_get_resume = Some(resume);
    }

    fn set_set_barriers(&self, enter: Arc<StdBarrier>, resume: Arc<StdBarrier>) {
        let mut guard = self.state.lock().expect("lock mock");
        guard.on_set_enter = Some(enter);
        guard.on_set_resume = Some(resume);
    }

    fn get_calls(&self) -> usize {
        self.get_calls.load(Ordering::SeqCst)
    }

    fn set_calls(&self) -> usize {
        self.set_calls.load(Ordering::SeqCst)
    }

    fn delete_calls(&self) -> usize {
        self.delete_calls.load(Ordering::SeqCst)
    }
}

impl KeychainBackend for IntegrationMockKeychain {
    fn set_secret(
        &self,
        service: &str,
        account: &str,
        secret: &SecretString,
    ) -> Result<(), KeychainBackendError> {
        self.set_calls.fetch_add(1, Ordering::SeqCst);
        let (enter, resume) = {
            let mut guard = self.state.lock().expect("lock mock keychain");
            (guard.on_set_enter.take(), guard.on_set_resume.take())
        };
        if let Some(b) = enter {
            b.wait();
        }
        if let Some(b) = resume {
            b.wait();
        }
        let mut guard = self.state.lock().expect("lock mock keychain");
        if let Some(err) = guard.forced_set_error.clone() {
            return Err(err);
        }
        let key = (service.to_string(), account.to_string());
        guard.entries.insert(key, secret.clone());
        Ok(())
    }

    fn get_secret(
        &self,
        service: &str,
        account: &str,
    ) -> Result<SecretString, KeychainBackendError> {
        self.get_calls.fetch_add(1, Ordering::SeqCst);
        let (enter, resume, result) = {
            let mut guard = self.state.lock().expect("lock mock keychain");
            let enter = guard.on_get_enter.take();
            let resume = guard.on_get_resume.take();
            let res = if let Some(err) = guard.forced_get_error.clone() {
                Err(err)
            } else {
                let key = (service.to_string(), account.to_string());
                guard
                    .entries
                    .get(&key)
                    .cloned()
                    .ok_or(KeychainBackendError::NotFound)
            };
            (enter, resume, res)
        };
        if let Some(b) = enter {
            b.wait();
        }
        if let Some(b) = resume {
            b.wait();
        }
        result
    }

    fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
        self.delete_calls.fetch_add(1, Ordering::SeqCst);
        let mut guard = self.state.lock().expect("lock mock keychain");
        let key = (service.to_string(), account.to_string());
        match guard.entries.remove(&key) {
            Some(_) => Ok(()),
            None => Err(KeychainBackendError::NotFound),
        }
    }
}

#[test]
fn wave_10b_keychain_native_ffi_security_normalization_concurrency_and_sanitization() {
    assert_eq!(KEYCHAIN_SERVICE, "cn.turret.desktop.ai");
    assert_eq!(DEFAULT_SECRET_CACHE_TTL, Duration::from_secs(300));
    assert_eq!(normalize_account_name("  OpenAI  ").unwrap(), "openai");
    assert_eq!(normalize_account_name("OPENAI").unwrap(), "openai");
    let bad_acct_err = normalize_account_name("bad\0acct").unwrap_err();
    assert_eq!(bad_acct_err.code, AppErrorCode::InvalidInput);

    // 1. P0-03 & P1-26a 反向安全断言：零子进程凭据执行、零 argv/env 传递、零 keychain.rs 平台 #[cfg]
    let os_backend = OsKeychainBackend::new();
    let os_backend_debug = format!("{os_backend:?}");
    assert!(os_backend_debug.contains("in-process-native-ffi"));
    assert!(!os_backend_debug.contains("powershell"));
    assert!(!os_backend_debug.contains("/usr/bin/security"));

    let keychain_src = include_str!("../src/ai/keychain.rs");
    let prod_src = keychain_src
        .split("\n#[cfg(test)]\nmod tests")
        .next()
        .expect("extract keychain.rs production section");
    for forbidden in [
        "std::process::Command",
        "Command::new",
        "powershell.exe",
        "/usr/bin/security",
        "secret-tool",
        "TrailingArg",
        "SecretDelivery",
        "OsKeychainCommandSpec",
        "build_windows_powershell_script",
    ] {
        assert!(
            !prod_src.contains(forbidden),
            "keychain.rs production source must not contain subprocess artifact {forbidden:?}"
        );
    }
    for forbidden_cfg in [
        concat!("#[", "cfg(target_os"),
        concat!("#[", "cfg(windows"),
        concat!("#[", "cfg(unix"),
    ] {
        assert!(
            !keychain_src.contains(forbidden_cfg),
            "keychain.rs must keep zero platform cfg branches, found {forbidden_cfg:?}"
        );
    }
    for required_native_call in [
        "os_keychain_set_secret",
        "os_keychain_get_secret",
        "os_keychain_delete_secret",
    ] {
        assert!(
            prod_src.contains(required_native_call),
            "keychain.rs must invoke native platform FFI wrapper {required_native_call:?}"
        );
    }

    // 2. 启动零密钥读取 + 大小写统一规范化 + TTL 缓存与全表到期清理
    let backend = Arc::new(IntegrationMockKeychain::new());
    backend.seed_entry(KEYCHAIN_SERVICE, "openai", "sk-wave10b-initial-0001");
    backend.seed_entry(KEYCHAIN_SERVICE, "anthropic", "sk-wave10b-anth-0001");
    let manager = KeychainManager::with_backend(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    );
    assert_eq!(manager.service(), KEYCHAIN_SERVICE);

    manager.seed_configured_accounts(["  OpenAI  ".to_string(), "Anthropic".to_string()]);
    assert!(manager.is_configured("openai").unwrap());
    assert!(manager.has_secret_configured("OPENAI").unwrap());
    assert!(manager.is_configured("anthropic").unwrap());
    // 严格零密钥读取：未配置账号状态查询必须仅读非敏感元数据，保持 0 次 get_secret()
    assert!(!manager.is_configured("gemini").unwrap());
    assert!(!manager.has_secret_configured("gemini").unwrap());
    assert_eq!(backend.get_calls(), 0);

    let t0 = Instant::now();
    let first = manager
        .read_api_key_for_generation_at("OpenAI", t0)
        .expect("first generation read should succeed");
    assert_eq!(first.expose_secret(), "sk-wave10b-initial-0001");
    assert_eq!(format!("{first:?}"), "[REDACTED]");
    assert_eq!(format!("{first}"), "[REDACTED]");
    assert_eq!(backend.get_calls(), 1);

    let _ = manager
        .read_api_key_for_generation_at("Anthropic", t0 + Duration::from_secs(100))
        .expect("cache anthropic");
    assert_eq!(manager.cached_account_count(), 2);

    // 同账号大小写变体在 TTL 内命中缓存
    backend.seed_entry(KEYCHAIN_SERVICE, "openai", "sk-wave10b-rotated-0002");
    let cached = manager
        .read_api_key_for_generation_at("OPENAI", t0 + Duration::from_secs(299))
        .expect("within TTL must hit cache");
    assert_eq!(cached.expose_secret(), "sk-wave10b-initial-0001");
    assert_eq!(backend.get_calls(), 2);

    // P2-05：达到 openai TTL 时 purge_expired_at 立即清理过期条目并挥发清零
    let purged = manager.purge_expired_at(t0 + Duration::from_secs(300));
    assert_eq!(purged, 1);
    assert_eq!(manager.cached_account_count(), 1);

    let refreshed = manager
        .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(300))
        .expect("past TTL must re-read backend");
    assert_eq!(refreshed.expose_secret(), "sk-wave10b-rotated-0002");
    assert_eq!(backend.get_calls(), 3);

    // P2-06：拒绝含控制字符或空白的密钥
    for bad in ["", "   ", "sk-nul\0bad", "sk-lf\n", "sk-cr\r"] {
        let err = manager
            .set_api_key("openai", SecretString::new(bad))
            .expect_err("control char or blank secret must be rejected");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }
    assert_eq!(backend.set_calls(), 0);

    // P1-26e：缓存 OpenAI 后用小写 openai 清除必然命中并彻底失效
    manager
        .set_api_key("OpenAI", SecretString::new("sk-wave10b-updated-0003"))
        .expect("set_api_key should succeed");
    assert_eq!(backend.set_calls(), 1);
    let after_set = manager
        .read_api_key_for_generation_at("OpenAI", t0 + Duration::from_secs(310))
        .expect("read after set should see new key");
    assert_eq!(after_set.expose_secret(), "sk-wave10b-updated-0003");
    assert_eq!(backend.get_calls(), 4);

    manager
        .clear_api_key("openai")
        .expect("clear key via lowercase");
    manager
        .clear_api_key("OPENAI")
        .expect("clear missing key must be idempotent");
    assert_eq!(backend.delete_calls(), 2);
    assert!(!manager.is_configured("OpenAI").unwrap());
    assert!(!manager.is_configured("openai").unwrap());

    let missing_err = manager
        .read_api_key_for_generation_at("OpenAI", t0 + Duration::from_secs(330))
        .expect_err("cleared key must return AuthFailed");
    assert_eq!(missing_err.code, AppErrorCode::AuthFailed);

    // 3. P1-26d：受控错误分类、Debug/Display 零明文泄漏与引号/空白脱敏
    let secret_opaque = "opaqueExampleIntegration99";
    let secret_spaced = "spaced secret integration 42";
    let secret_sk = "sk-wave10b-denied-secret9999";
    let denied_detail =
        format!("TURRET_KC_SECRET=\"{secret_opaque}\" -w \"{secret_spaced}\" Bearer {secret_sk}");
    let raw_err = KeychainBackendError::AccessDenied(denied_detail);
    assert!(!format!("{raw_err:?}").contains(secret_opaque));
    assert!(!format!("{raw_err:?}").contains(secret_spaced));
    assert!(!format!("{raw_err}").contains(secret_sk));

    backend.set_forced_get_error(Some(raw_err));
    let denied_err = manager
        .read_api_key_for_generation_at("openai", t0 + Duration::from_secs(340))
        .expect_err("AccessDenied must map to AuthFailed");
    assert_eq!(denied_err.code, AppErrorCode::AuthFailed);
    assert!(denied_err.retryable);
    let denied_json = serde_json::to_string(&denied_err).unwrap();
    assert!(!denied_json.contains(secret_opaque));
    assert!(!denied_json.contains(secret_spaced));
    assert!(!denied_json.contains(secret_sk));
    assert!(denied_json.contains("category=AccessDenied"));
    backend.set_forced_get_error(None);

    let raw_custom = "custom-non-sk-raw-secret-10b";
    let set_denied_detail = format!("TURRET_KC_SECRET='{raw_custom}' -w \"{raw_custom}\" denied");
    backend.set_forced_set_error(Some(KeychainBackendError::AccessDenied(set_denied_detail)));
    let set_denied_err = manager
        .set_api_key("openai", SecretString::new(raw_custom))
        .expect_err("set AccessDenied must map to AuthFailed");
    assert_eq!(set_denied_err.code, AppErrorCode::AuthFailed);
    let set_denied_json = serde_json::to_string(&set_denied_err).unwrap();
    assert!(!set_denied_json.contains(raw_custom));
    assert!(set_denied_json.contains("category=AccessDenied"));
    backend.set_forced_set_error(None);

    // 验证受控状态码通过 map_keychain_error 正常保留
    let coded_err = map_keychain_error(
        KeychainBackendError::AccessDenied("os_status=-25308".to_string()),
        "读取 API 密钥失败",
    );
    assert!(serde_json::to_string(&coded_err)
        .unwrap()
        .contains("category=AccessDenied, status=-25308"));

    // 验证 sanitize_keychain_diagnostic 覆盖引号、转义引号、空白与 -w
    for (input, forbidden) in [
        ("TURRET_KC_SECRET=\"opaqueExample\"", "opaqueExample"),
        ("TURRET_KC_SECRET='spaced opaque val'", "spaced opaque val"),
        (
            "TURRET_KC_SECRET=\\\"escaped\\\\\\\"quote val\\\"",
            "quote val",
        ),
        (
            "security add-generic-password -w \"flag spaced secret\" -s svc",
            "flag spaced secret",
        ),
    ] {
        let sanitized = sanitize_keychain_diagnostic(input, &[]);
        assert!(!sanitized.contains(forbidden));
        assert!(sanitized.contains("[REDACTED]"));
    }

    // 4. P1-26c 并发首次读合并（singleflight）
    let sf_backend = Arc::new(IntegrationMockKeychain::new());
    sf_backend.seed_entry(KEYCHAIN_SERVICE, "openai", "sk-singleflight-10b");
    let sf_enter = Arc::new(StdBarrier::new(2));
    let sf_resume = Arc::new(StdBarrier::new(2));
    sf_backend.set_get_barriers(Arc::clone(&sf_enter), Arc::clone(&sf_resume));

    let sf_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&sf_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));

    let sf_m0 = Arc::clone(&sf_manager);
    let t_lead = std::thread::spawn(move || {
        sf_m0
            .read_api_key_for_generation_at("openai", t0)
            .expect("leader read")
    });
    sf_enter.wait();

    let mut followers = Vec::new();
    for _ in 0..3 {
        let m = Arc::clone(&sf_manager);
        followers.push(std::thread::spawn(move || {
            m.read_api_key_for_generation_at("OpenAI", t0)
                .expect("follower read")
        }));
    }
    std::thread::sleep(Duration::from_millis(60));
    sf_resume.wait();

    assert_eq!(
        t_lead.join().unwrap().expose_secret(),
        "sk-singleflight-10b"
    );
    for f in followers {
        assert_eq!(f.join().unwrap().expose_secret(), "sk-singleflight-10b");
    }
    assert_eq!(sf_backend.get_calls(), 1);

    // 5. P1-26b 清除后绝不返回旧密钥 + 换钥后自动重读新密钥
    let clear_backend = Arc::new(IntegrationMockKeychain::new());
    clear_backend.seed_entry(KEYCHAIN_SERVICE, "openai", "sk-stale-must-not-return");
    let c_enter = Arc::new(StdBarrier::new(2));
    let c_resume = Arc::new(StdBarrier::new(2));
    clear_backend.set_get_barriers(Arc::clone(&c_enter), Arc::clone(&c_resume));

    let clear_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&clear_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));
    let cm = Arc::clone(&clear_manager);
    let c_reader = std::thread::spawn(move || cm.read_api_key_for_generation_at("openai", t0));
    c_enter.wait();
    clear_manager
        .clear_api_key("OpenAI")
        .expect("clear concurrent with read");
    c_resume.wait();

    let stale_err = c_reader
        .join()
        .unwrap()
        .expect_err("cleared account must NEVER return old secret");
    assert_eq!(stale_err.code, AppErrorCode::AuthFailed);
    assert_eq!(clear_manager.cached_account_count(), 0);

    let replace_backend = Arc::new(IntegrationMockKeychain::new());
    replace_backend.seed_entry(KEYCHAIN_SERVICE, "openai", "sk-old-before-replace");
    let r_enter = Arc::new(StdBarrier::new(2));
    let r_resume = Arc::new(StdBarrier::new(2));
    replace_backend.set_get_barriers(Arc::clone(&r_enter), Arc::clone(&r_resume));

    let replace_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&replace_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));
    let rm = Arc::clone(&replace_manager);
    let r_reader = std::thread::spawn(move || {
        rm.read_api_key_for_generation_at("openai", t0)
            .expect("read concurrent with set_api_key should re-read fresh key")
    });
    r_enter.wait();
    replace_manager
        .set_api_key("OpenAI", SecretString::new("sk-new-after-replace"))
        .expect("replace key concurrent with read");
    r_resume.wait();

    let replaced = r_reader.join().unwrap();
    assert_eq!(replaced.expose_secret(), "sk-new-after-replace");
    assert_eq!(replace_backend.get_calls(), 2);

    // 6. P1-26c 按账号串行化 set / clear（迟到 set 不得覆盖后发 clear 的状态）
    let ser_backend = Arc::new(IntegrationMockKeychain::new());
    let s_enter = Arc::new(StdBarrier::new(2));
    let s_resume = Arc::new(StdBarrier::new(2));
    ser_backend.set_set_barriers(Arc::clone(&s_enter), Arc::clone(&s_resume));

    let ser_manager = Arc::new(KeychainManager::with_backend(
        Arc::clone(&ser_backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
    ));

    let sm_set = Arc::clone(&ser_manager);
    let set_t = std::thread::spawn(move || {
        sm_set
            .set_api_key("OpenAI", SecretString::new("sk-serial-write-10b"))
            .expect("serialized set")
    });
    s_enter.wait();

    let sm_clear = Arc::clone(&ser_manager);
    let clear_t =
        std::thread::spawn(move || sm_clear.clear_api_key("openai").expect("serialized clear"));
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(ser_backend.delete_calls(), 0);
    s_resume.wait();

    set_t.join().unwrap();
    clear_t.join().unwrap();
    assert!(!ser_backend.has_entry(KEYCHAIN_SERVICE, "openai"));
    assert!(!ser_manager.is_configured("openai").unwrap());
}

#[test]
fn wave_10b_keychain_metadata_restart_zero_read_and_endpoint_binding_guard() {
    let app_data = ExclusiveTempDir::new("turret-10b-kc-meta").expect("create isolated meta dir");
    let meta_path = app_data.path().join(KEYCHAIN_METADATA_FILE_NAME);
    let backend = Arc::new(IntegrationMockKeychain::new());
    let raw_secret = "sk-wave10b-private-bound-key-7788";
    let private_endpoint = "https://corp-ai.internal.example/v1/";
    let expected_fp = "https://corp-ai.internal.example/v1/chat/completions";

    // 1. 首次写入绑定私有端点的密钥，磁盘仅写入非敏感元数据（零明文密钥）
    {
        let first = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            app_data.path(),
        );
        let fp = first
            .set_api_key_for_endpoint("default", SecretString::new(raw_secret), private_endpoint)
            .expect("save secret bound to private endpoint");
        assert_eq!(fp, expected_fp);
        assert_eq!(backend.get_calls(), 0);
    }

    let persisted_text = fs::read_to_string(&meta_path).expect("read metadata json");
    assert!(!persisted_text.contains(raw_secret));
    assert!(persisted_text.contains(expected_fp));

    // 2. 重启后新实例：启动与打开设置查询严格 0 次调用 get_secret()，直接恢复配置态与绑定端点
    let restarted = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(restarted.is_configured("default").unwrap());
    assert!(restarted.has_secret_configured("default").unwrap());
    assert_eq!(
        restarted.secret_metadata("default").unwrap(),
        SecretAccountMetadata {
            configured: true,
            bound_endpoint_fingerprint: Some(expected_fp.to_string()),
        }
    );
    assert_eq!(backend.get_calls(), 0);

    // 3. 回落默认端点 https://api.openai.com/v1 时拒绝生成且 0 次调用 get_secret()
    let mismatch = restarted
        .resolve_api_key_for_endpoint("default", "https://api.openai.com/v1")
        .expect_err("endpoint mismatch must be blocked before keychain read");
    assert_eq!(mismatch.code, AppErrorCode::AuthFailed);
    assert!(!mismatch.retryable);
    assert_eq!(
        mismatch
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_endpoint_binding_mismatch")
    );
    assert_eq!(backend.get_calls(), 0);

    // 4. 仅当匹配端点实际生成时才按需触发第 1 次 get_secret()
    let resolved = restarted
        .resolve_api_key_for_endpoint("default", "https://CORP-AI.INTERNAL.EXAMPLE:443/v1")
        .expect("matching endpoint should resolve secret on demand");
    assert_eq!(resolved.expose_secret(), raw_secret);
    assert_eq!(backend.get_calls(), 1);

    // 5. 系统钥匙串被外部删除后重启：启动查询仍 0 次读取，首次生成自动清理陈旧元数据并返回清晰未配置错误
    backend
        .delete_secret(KEYCHAIN_SERVICE, "default")
        .expect("simulate external keychain deletion");
    let restarted_missing = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(restarted_missing.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 1);

    let missing_err = restarted_missing
        .resolve_api_key_for_endpoint("default", private_endpoint)
        .expect_err("deleted OS keychain secret must fail cleanly on generation");
    assert_eq!(missing_err.code, AppErrorCode::AuthFailed);
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("keychain_missing")
    );
    assert_eq!(backend.get_calls(), 2);
    assert!(!restarted_missing.is_configured("default").unwrap());

    let restarted_cleaned = KeychainManager::with_backend_and_app_data_dir(
        Arc::clone(&backend) as Arc<dyn KeychainBackend>,
        DEFAULT_SECRET_CACHE_TTL,
        app_data.path(),
    );
    assert!(!restarted_cleaned.is_configured("default").unwrap());
    assert_eq!(backend.get_calls(), 2);
}
