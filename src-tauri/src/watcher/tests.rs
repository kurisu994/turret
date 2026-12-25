use super::*;

use std::process::Command;

use crate::env_fix::EnvFixState;
use crate::ipc::{FileChangeStatus, RepoOperationKind};
use crate::platform::strip_inherited_git_env;
use crate::repo_manager::RepoManager;

struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "turret-watcher-{prefix}-{}-{}",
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
        .worker_threads(2)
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
    let output = cmd.output().expect("spawn git helper");
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: stdout={}, stderr={}",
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
    fs::write(dir.join("README.md"), "initial\n").expect("write README.md");
    run_git(dir, &["add", "README.md"]);
    run_git(dir, &["commit", "-m", "init commit"]);
}

#[test]
fn classify_watched_path_covers_allowlist_objects_noise_and_linked_worktree() {
    let wt = Path::new("/workspace/repo");
    let git = Path::new("/workspace/repo/.git");
    let common = git;

    // 1. `git_dir` 精确白名单路径
    for name in [
        "HEAD",
        "index",
        "MERGE_HEAD",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "packed-refs",
    ] {
        assert_eq!(
            classify_watched_path(wt, git, common, &git.join(name)),
            WatchedPathClass::GitMetadata,
            "expected GitMetadata for {name}"
        );
    }
    for subpath in [
        "rebase-merge/msgnum",
        "rebase-apply/next",
        "sequencer/todo",
        "refs/heads/main",
        "refs/tags/v1.0.0",
    ] {
        assert_eq!(
            classify_watched_path(wt, git, common, &git.join(subpath)),
            WatchedPathClass::GitMetadata,
            "expected GitMetadata for {subpath}"
        );
    }

    // 2. 严格排除 `objects/` 下任意路径
    for obj_path in [
        git.join("objects"),
        git.join("objects/ab/cdef0123456789"),
        git.join("objects/pack/pack-abc.pack"),
        PathBuf::from(".git/objects/info/packs"),
    ] {
        assert_eq!(
            classify_watched_path(wt, git, common, &obj_path),
            WatchedPathClass::IgnoredObjects
        );
    }

    // 3. 非白名单 Git 内部文件忽略（不触发扫描）
    for internal in ["logs/HEAD", "index.lock", "hooks/pre-commit", "config"] {
        assert_eq!(
            classify_watched_path(wt, git, common, &git.join(internal)),
            WatchedPathClass::IgnoredGitInternal
        );
    }

    // 4. 工作区巨型噪声目录（含嵌套）与有效路径（含用户自定义 `src/objects/`）
    for noise in [
        "node_modules/pkg/index.js",
        "packages/web/node_modules/a.js",
        "target/debug/app",
        "src-tauri/target/release/turret",
        "dist/bundle.js",
        "build/output.js",
        ".next/cache/chunk.js",
        ".cache/data.bin",
    ] {
        assert_eq!(
            classify_watched_path(wt, git, common, &wt.join(noise)),
            WatchedPathClass::IgnoredNoiseDir,
            "expected IgnoredNoiseDir for {noise}"
        );
    }

    assert_eq!(
        classify_watched_path(wt, git, common, &wt.join("src/main.rs")),
        WatchedPathClass::Worktree
    );
    assert_eq!(
        classify_watched_path(wt, git, common, &wt.join("src/objects/model.rs")),
        WatchedPathClass::Worktree
    );
    assert_eq!(
        classify_watched_path(wt, git, common, Path::new("src/relative.rs")),
        WatchedPathClass::Worktree
    );
    assert_eq!(
        classify_watched_path(wt, git, common, Path::new("../outside/escape.rs")),
        WatchedPathClass::OutsideRepo
    );

    // 5. linked worktree：`git_dir` 与 `common_dir` 分离场景
    let linked_wt = Path::new("/workspace/wt-feature");
    let linked_git = Path::new("/workspace/main/.git/worktrees/wt-feature");
    let linked_common = Path::new("/workspace/main/.git");

    assert_eq!(
        classify_watched_path(
            linked_wt,
            linked_git,
            linked_common,
            &linked_git.join("HEAD")
        ),
        WatchedPathClass::GitMetadata
    );
    assert_eq!(
        classify_watched_path(
            linked_wt,
            linked_git,
            linked_common,
            &linked_git.join("index")
        ),
        WatchedPathClass::GitMetadata
    );
    assert_eq!(
        classify_watched_path(
            linked_wt,
            linked_git,
            linked_common,
            &linked_common.join("packed-refs")
        ),
        WatchedPathClass::GitMetadata
    );
    assert_eq!(
        classify_watched_path(
            linked_wt,
            linked_git,
            linked_common,
            &linked_common.join("refs/heads/feature")
        ),
        WatchedPathClass::GitMetadata
    );
    assert_eq!(
        classify_watched_path(
            linked_wt,
            linked_git,
            linked_common,
            &linked_common.join("objects/ab/123456")
        ),
        WatchedPathClass::IgnoredObjects
    );
    // 主仓自己的 HEAD 不属于该 linked worktree 的局部状态，归为内部忽略
    assert_eq!(
        classify_watched_path(
            linked_wt,
            linked_git,
            linked_common,
            &linked_common.join("HEAD")
        ),
        WatchedPathClass::IgnoredGitInternal
    );
}

#[test]
fn objects_storm_is_strictly_excluded_and_triggers_zero_scans() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("objects-exclude");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let index_path = handle.git_dir().join("index");
        let index_before = fs::read(&index_path).expect("read index before");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

        // 真实写入 objects/ 下文件 + 注入 200 条 objects/ 路径风暴，验证轮询与事件过滤均零触发
        let obj_dir = handle.git_dir().join("objects").join("zz");
        fs::create_dir_all(&obj_dir).expect("create synthetic object dir");
        fs::write(obj_dir.join("001122334455"), b"synthetic-object-payload")
            .expect("write synthetic object file");

        let mut object_paths = Vec::with_capacity(201);
        for idx in 0..200usize {
            object_paths.push(
                handle
                    .git_dir()
                    .join("objects")
                    .join("ab")
                    .join(format!("obj_{idx:04}")),
            );
        }
        // 同时注入未规范化原始路径别名（如 macOS `/var/...`），验证绝不漏判为仓外路径
        object_paths.push(
            repo_dir
                .join(".git")
                .join("objects")
                .join("ff")
                .join("nonexistent_alias"),
        );
        watcher.notify_raw_paths(object_paths);

        let poll_deadline = TokioInstant::now() + Duration::from_secs(3);
        while watcher.metrics().poll_cycles < 2 {
            assert!(
                TokioInstant::now() < poll_deadline,
                "background poller should complete at least 2 poll cycles"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let flushed = watcher.flush().await.expect("flush watcher");
        assert_eq!(flushed.state_version, init_snap.state_version);

        let metrics = watcher.metrics();
        assert_eq!(metrics.ignored_objects_events, 201);
        assert_eq!(metrics.accepted_events, 0);
        assert_eq!(metrics.scans_triggered, 0);
        assert!(metrics.poll_cycles >= 2);

        let index_after = fs::read(&index_path).expect("read index after");
        assert_eq!(index_before, index_after);

        watcher.stop_and_wait().await;
    });
}

#[test]
fn noise_dir_storm_ignored_and_valid_storm_coalesced_into_single_scan() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("storm-coalesce");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let config = WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(50),
            max_debounce_wait: Duration::from_millis(200),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

        // 1. 纯噪声目录路径风暴应全部忽略且不触发扫描
        let mut noise_paths = Vec::with_capacity(60);
        for idx in 0..30usize {
            noise_paths.push(
                handle
                    .worktree_root()
                    .join("node_modules")
                    .join(format!("pkg_{idx}"))
                    .join("index.js"),
            );
            noise_paths.push(
                handle
                    .worktree_root()
                    .join("target")
                    .join("debug")
                    .join(format!("dep_{idx}.o")),
            );
        }
        watcher.notify_raw_paths(noise_paths);
        let snap_after_noise = watcher.flush().await.expect("flush after noise");
        assert_eq!(snap_after_noise.state_version, init_snap.state_version);
        let m_noise = watcher.metrics();
        assert_eq!(m_noise.ignored_noise_dir_events, 60);
        assert_eq!(m_noise.scans_triggered, 0);

        // 2. 真实修改文件并注入混合风暴（objects + noise + 30 条有效工作区路径），验证合并为单次扫描
        fs::write(
            handle.worktree_root().join("README.md"),
            "updated by storm\n",
        )
        .expect("modify README.md");
        let mut mixed_storm = Vec::with_capacity(70);
        for idx in 0..20usize {
            mixed_storm.push(
                handle
                    .git_dir()
                    .join("objects")
                    .join("cd")
                    .join(format!("blob_{idx}")),
            );
            mixed_storm.push(
                handle
                    .worktree_root()
                    .join("dist")
                    .join(format!("chunk_{idx}.js")),
            );
        }
        for idx in 0..30usize {
            mixed_storm.push(
                handle
                    .worktree_root()
                    .join("src")
                    .join(format!("mod_{idx}.rs")),
            );
        }
        watcher.notify_raw_paths(mixed_storm);

        // 等待防抖窗口自动触发（不手动 flush），验证真实后台异步防抖生效
        let mut rx = handle.subscribe();
        let changed = tokio::time::timeout(Duration::from_secs(3), rx.changed()).await;
        assert!(
            changed.is_ok(),
            "debounced storm scan should broadcast new snapshot"
        );

        let latest = handle.latest_snapshot();
        assert!(latest.state_version > init_snap.state_version);
        assert!(latest.files.iter().any(|entry| {
            entry.repo_path == "README.md" && entry.worktree_status == FileChangeStatus::Modified
        }));

        let m_after = watcher.metrics();
        assert_eq!(m_after.ignored_objects_events, 20);
        assert_eq!(m_after.ignored_noise_dir_events, 80);
        assert_eq!(m_after.accepted_events, 30);
        assert_eq!(m_after.coalesced_events, 29);
        assert_eq!(m_after.storm_coalesces, 1);
        assert_eq!(m_after.scans_triggered, 1);
        assert_eq!(m_after.debounced_scans, 1);
        assert_eq!(m_after.last_event_kind, Some(WatchEventKind::Worktree));

        watcher.stop_and_wait().await;
    });
}

#[test]
fn poller_detects_tracked_ignored_and_tracked_noise_dir_files_without_mutating_index() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("tracked-ignored");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        // 预先追踪命中 .gitignore 的文件以及位于 node_modules/ 噪声目录内的已追踪文件
        fs::write(repo_dir.join("tracked.log"), b"log-v1\n").expect("write tracked.log");
        let tracked_noise_dir = repo_dir.join("node_modules").join("vendor");
        fs::create_dir_all(&tracked_noise_dir).expect("create node_modules/vendor");
        fs::write(tracked_noise_dir.join("keep.js"), b"export const v = 1;\n")
            .expect("write tracked noise file");
        run_git(
            &repo_dir,
            &["add", "-f", "tracked.log", "node_modules/vendor/keep.js"],
        );
        run_git(
            &repo_dir,
            &["commit", "-m", "track ignored and noise files"],
        );

        fs::write(repo_dir.join(".gitignore"), b"*.log\nnode_modules/\n")
            .expect("write .gitignore");
        run_git(&repo_dir, &["add", ".gitignore"]);
        run_git(&repo_dir, &["commit", "-m", "add gitignore"]);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let index_path = handle.git_dir().join("index");
        let index_before = fs::read(&index_path).expect("read index before");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
        let mut rx = handle.subscribe();

        // 1. 写入大量未追踪 node_modules/ 噪声不应触发扫描
        let cycles_before_noise = watcher.metrics().poll_cycles;
        for idx in 0..25usize {
            let pkg_dir = handle
                .worktree_root()
                .join("node_modules")
                .join(format!("untracked_pkg_{idx}"));
            fs::create_dir_all(&pkg_dir).expect("create untracked pkg dir");
            fs::write(pkg_dir.join("index.js"), b"module.exports = 0;\n")
                .expect("write untracked noise file");
        }
        let noise_deadline = TokioInstant::now() + Duration::from_secs(3);
        while watcher.metrics().poll_cycles < cycles_before_noise + 2 {
            assert!(
                TokioInstant::now() < noise_deadline,
                "poller should finish at least 2 cycles after noise writes"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(watcher.metrics().scans_triggered, 0);
        assert_eq!(
            handle.latest_snapshot().state_version,
            init_snap.state_version
        );

        // 2. 修改已追踪但命中 *.log 忽略规则的文件（保持同字节长度，检验内容指纹感知）
        fs::write(handle.worktree_root().join("tracked.log"), b"log-v2\n")
            .expect("modify tracked.log");
        tokio::time::timeout(Duration::from_secs(3), rx.changed())
            .await
            .expect("poller must detect tracked-but-ignored file edit")
            .expect("watch channel active");
        let snap1 = rx.borrow_and_update().clone();
        assert!(snap1.files.iter().any(|entry| {
            entry.repo_path == "tracked.log" && entry.worktree_status == FileChangeStatus::Modified
        }));

        // 3. 修改位于噪声目录 `node_modules/` 内的已追踪文件，轮询必须检出
        fs::write(
            handle
                .worktree_root()
                .join("node_modules")
                .join("vendor")
                .join("keep.js"),
            b"export const v = 2;\n",
        )
        .expect("modify tracked file inside node_modules");
        tokio::time::timeout(Duration::from_secs(3), rx.changed())
            .await
            .expect("poller must detect tracked file inside noise dir")
            .expect("watch channel active");
        let snap2 = rx.borrow_and_update().clone();
        assert!(snap2.files.iter().any(|entry| {
            entry.repo_path == "node_modules/vendor/keep.js"
                && entry.worktree_status == FileChangeStatus::Modified
        }));

        // 4. 通过 notify_raw_paths 注入该已追踪噪声目录路径，也绝不应被归为噪声忽略
        let noise_ignored_before = watcher.metrics().ignored_noise_dir_events;
        let scans_before = watcher.metrics().scans_triggered;
        watcher.notify_raw_paths(vec![handle
            .worktree_root()
            .join("node_modules/vendor/keep.js")]);
        let _ = watcher.flush().await.expect("flush tracked noise path");
        let m_final = watcher.metrics();
        assert_eq!(m_final.ignored_noise_dir_events, noise_ignored_before);
        assert_eq!(m_final.scans_triggered, scans_before + 1);

        // 5. 全程纯只读扫描绝不改写 .git/index
        let index_after = fs::read(&index_path).expect("read index after");
        assert_eq!(index_before, index_after);

        watcher.stop_and_wait().await;
    });
}

#[test]
fn focus_validation_and_manual_refresh_bypass_debounce_and_detect_external_changes() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("focus-manual");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        // 设置极长轮询与防抖窗口，验证焦点校验与手动刷新立即生效
        let config = WatchConfig {
            poll_interval: Duration::from_secs(60),
            debounce_window: Duration::from_secs(60),
            max_debounce_wait: Duration::from_secs(60),
            storm_coalesce_threshold: 16,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

        fs::write(
            handle.worktree_root().join("focus_check.txt"),
            b"from focus\n",
        )
        .expect("write focus_check.txt");
        let focus_snap = watcher
            .on_window_focus()
            .await
            .expect("on_window_focus should refresh immediately");
        assert!(focus_snap.state_version > init_snap.state_version);
        assert!(focus_snap
            .files
            .iter()
            .any(|entry| entry.repo_path == "focus_check.txt"));

        let m1 = watcher.metrics();
        assert_eq!(m1.focus_validations, 1);
        assert_eq!(m1.manual_refreshes, 0);
        assert_eq!(m1.scans_triggered, 1);
        assert_eq!(m1.last_event_kind, Some(WatchEventKind::FocusValidation));

        fs::write(
            handle.worktree_root().join("manual_check.txt"),
            b"from manual\n",
        )
        .expect("write manual_check.txt");
        let manual_snap = watcher
            .trigger_manual_refresh()
            .await
            .expect("trigger_manual_refresh should refresh immediately");
        assert!(manual_snap.state_version > focus_snap.state_version);
        assert!(manual_snap
            .files
            .iter()
            .any(|entry| entry.repo_path == "manual_check.txt"));

        let m2 = watcher.metrics();
        assert_eq!(m2.focus_validations, 1);
        assert_eq!(m2.manual_refreshes, 1);
        assert_eq!(m2.scans_triggered, 2);
        assert_eq!(m2.last_event_kind, Some(WatchEventKind::ManualRefresh));

        watcher.stop_and_wait().await;
    });
}

#[test]
fn stop_drop_and_watcher_manager_shutdown_cleanly_without_blocking() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("stop-drop-manager");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let repo_mgr = RepoManager::new(EnvFixState::new());
        let (handle, _) = repo_mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(100),
            storm_coalesce_threshold: 8,
        };

        // 1. 显式 stop 幂等且立即停止运行标记
        let watcher =
            RepoWatcher::start(Arc::clone(&handle), config.clone()).expect("start watcher");
        assert!(watcher.is_running());
        watcher.stop();
        watcher.stop();
        assert!(!watcher.is_running());

        // 2. 直接 Drop 监听器不阻塞当前 Tokio runtime
        {
            let ephemeral = RepoWatcher::start(Arc::clone(&handle), config.clone())
                .expect("start ephemeral watcher");
            assert!(ephemeral.is_running());
        }

        // 3. WatcherManager 注册、幂等复用、焦点广播与统一停机
        let watch_mgr = WatcherManager::new();
        let w1 = watch_mgr
            .watch_repo(Arc::clone(&handle), config.clone())
            .expect("register watcher");
        let w2 = watch_mgr
            .watch_repo(Arc::clone(&handle), config)
            .expect("idempotent register watcher");
        assert!(Arc::ptr_eq(&w1, &w2));
        assert_eq!(
            watch_mgr.watched_repo_ids(),
            vec![handle.repo_id().to_string()]
        );

        let focus_results = watch_mgr.on_window_focus_all().await;
        assert_eq!(focus_results.len(), 1);
        assert!(focus_results[0].1.is_ok());

        assert!(watch_mgr.unwatch_repo(handle.repo_id()));
        assert!(!watch_mgr.unwatch_repo(handle.repo_id()));
        assert!(!w1.is_running());
        assert!(watch_mgr.watched_repo_ids().is_empty());

        // 4. 校验辅助方法与辅助枚举映射
        assert!(WatchedPathClass::GitMetadata.should_trigger_refresh());
        assert!(WatchedPathClass::Worktree.should_trigger_refresh());
        assert!(!WatchedPathClass::IgnoredObjects.should_trigger_refresh());
        assert!(!WatchedPathClass::IgnoredNoiseDir.should_trigger_refresh());
        assert_eq!(
            WatchedPathClass::GitMetadata.to_event_kind(),
            Some(WatchEventKind::GitMetadata)
        );
        assert_eq!(
            WatchedPathClass::Worktree.to_event_kind(),
            Some(WatchEventKind::Worktree)
        );
        assert_eq!(WatchedPathClass::IgnoredObjects.to_event_kind(), None);
    });
}

#[test]
fn poller_detects_git_metadata_operation_markers_and_linked_worktree_refs() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("git-metadata-linked");
        let main_dir = tmp.path().join("main-repo");
        init_test_repo(&main_dir);

        let linked_dir = tmp.path().join("linked-wt");
        let linked_str = linked_dir.to_string_lossy().into_owned();
        run_git(
            &main_dir,
            &["worktree", "add", "-b", "feature-wt", &linked_str],
        );

        let repo_mgr = RepoManager::new(EnvFixState::new());
        let (wt_handle, init_snap) = repo_mgr
            .open_repo_handle(&linked_dir, None)
            .await
            .expect("open linked worktree");
        assert!(wt_handle.is_linked_worktree());
        assert_ne!(wt_handle.git_dir(), wt_handle.common_dir());

        let head_oid = init_snap
            .head_oid
            .expect("linked worktree should have valid head_oid");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher =
            RepoWatcher::start(Arc::clone(&wt_handle), config).expect("start linked watcher");
        // 先落定启动期校验基线，确保后续步骤真实由轮询链路检出且避免与启动期探测产生 ABA 交错
        let _ = watcher.flush().await.expect("settle startup");
        let mut rx = wt_handle.subscribe();

        // 1. 写入 linked worktree 专属 `git_dir/MERGE_HEAD`，轮询应检出并刷新为 Merging 状态
        let merge_head_path = wt_handle.git_dir().join("MERGE_HEAD");
        fs::write(&merge_head_path, format!("{head_oid}\n")).expect("write MERGE_HEAD");
        tokio::time::timeout(Duration::from_secs(3), rx.changed())
            .await
            .expect("poller must detect MERGE_HEAD creation")
            .expect("watch channel active");
        let merging_snap = rx.borrow_and_update().clone();
        assert_eq!(merging_snap.operation_kind, RepoOperationKind::Merging);
        let merge_metric_deadline = TokioInstant::now() + Duration::from_secs(3);
        while watcher.metrics().last_event_kind != Some(WatchEventKind::GitMetadata) {
            assert!(
                TokioInstant::now() < merge_metric_deadline,
                "watcher metrics.last_event_kind must reflect GitMetadata after MERGE_HEAD creation (metrics={:?})",
                watcher.metrics()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            watcher.metrics().last_event_kind,
            Some(WatchEventKind::GitMetadata)
        );

        // 2. 清理 MERGE_HEAD 并在共享 `common_dir/refs/` 下创建新分支引用，轮询应检出 GitMetadata 变更
        fs::remove_file(&merge_head_path).expect("remove MERGE_HEAD");
        tokio::time::timeout(Duration::from_secs(3), rx.changed())
            .await
            .expect("poller must detect MERGE_HEAD removal")
            .expect("watch channel active");
        let clean_snap = rx.borrow_and_update().clone();
        assert_eq!(clean_snap.operation_kind, RepoOperationKind::None);
        let _ = watcher.flush().await.expect("settle MERGE_HEAD removal");

        let scans_before_ref = watcher.metrics().scans_triggered;
        run_git(&main_dir, &["branch", "shared-ref-check"]);
        run_git(&main_dir, &["pack-refs", "--all"]);

        let deadline = TokioInstant::now() + Duration::from_secs(3);
        loop {
            let m = watcher.metrics();
            if m.scans_triggered > scans_before_ref
                && m.last_event_kind == Some(WatchEventKind::GitMetadata)
            {
                break;
            }
            assert!(
                TokioInstant::now() < deadline,
                "poller must detect common_dir refs/ and packed-refs updates (metrics={m:?})"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            watcher.metrics().last_event_kind,
            Some(WatchEventKind::GitMetadata)
        );

        watcher.stop_and_wait().await;
    });
}

#[test]
fn startup_reconciliation_updates_last_event_kind_before_publishing_snapshot() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("startup-metrics-before-publish");
        let main_dir = tmp.path().join("main-repo");
        init_test_repo(&main_dir);

        let linked_dir = tmp.path().join("linked-wt");
        let linked_str = linked_dir.to_string_lossy().into_owned();
        run_git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feature-startup-order",
                &linked_str,
            ],
        );

        let repo_mgr = RepoManager::new(EnvFixState::new());
        let (wt_handle, init_snap) = repo_mgr
            .open_repo_handle(&linked_dir, None)
            .await
            .expect("open linked worktree");
        let head_oid = init_snap
            .head_oid
            .expect("linked worktree should have valid head_oid");

        let long_poll_cfg = WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };

        // 1. 干净仓库启动期校验不得污染 last_event_kind 且不虚增 scans_triggered
        let clean_watcher = RepoWatcher::start(Arc::clone(&wt_handle), long_poll_cfg.clone())
            .expect("start clean watcher");
        let _ = clean_watcher.flush().await.expect("settle clean startup");
        let clean_metrics = clean_watcher.metrics();
        assert_eq!(clean_metrics.last_event_kind, None);
        assert_eq!(clean_metrics.scans_triggered, 0);
        clean_watcher.stop_and_wait().await;

        // 2. 启动前写入 MERGE_HEAD：仅靠启动期校验发布 Merging 快照，收到广播瞬间即须可见 GitMetadata（零等待）
        let merge_head_path = wt_handle.git_dir().join("MERGE_HEAD");
        let mut rx_meta = wt_handle.subscribe();
        fs::write(&merge_head_path, format!("{head_oid}\n")).expect("write MERGE_HEAD");

        let meta_watcher = RepoWatcher::start(Arc::clone(&wt_handle), long_poll_cfg.clone())
            .expect("start startup git-metadata watcher");
        tokio::time::timeout(Duration::from_secs(3), rx_meta.changed())
            .await
            .expect("startup reconciliation must broadcast MERGE_HEAD change")
            .expect("watch channel active");
        let immediate_meta_kind = meta_watcher.metrics().last_event_kind;
        let merging_snap = rx_meta.borrow_and_update().clone();
        assert_eq!(merging_snap.operation_kind, RepoOperationKind::Merging);
        assert_eq!(
            immediate_meta_kind,
            Some(WatchEventKind::GitMetadata),
            "last_event_kind must be updated before snapshot publication"
        );
        assert_eq!(meta_watcher.metrics().scans_triggered, 0);
        meta_watcher.stop_and_wait().await;

        // 3. 恢复干净基线后在启动前修改工作区文件：收到广播瞬间即须可见 Worktree（零等待）
        fs::remove_file(&merge_head_path).expect("remove MERGE_HEAD");
        let _ = wt_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after removing MERGE_HEAD");
        let mut rx_wt = wt_handle.subscribe();
        fs::write(
            wt_handle.worktree_root().join("README.md"),
            "modified before startup reconciliation\n",
        )
        .expect("modify README.md");

        let wt_watcher = RepoWatcher::start(Arc::clone(&wt_handle), long_poll_cfg)
            .expect("start startup worktree watcher");
        tokio::time::timeout(Duration::from_secs(3), rx_wt.changed())
            .await
            .expect("startup reconciliation must broadcast worktree change")
            .expect("watch channel active");
        let immediate_wt_kind = wt_watcher.metrics().last_event_kind;
        let wt_snap = rx_wt.borrow_and_update().clone();
        assert!(wt_snap.files.iter().any(|entry| {
            entry.repo_path == "README.md" && entry.worktree_status == FileChangeStatus::Modified
        }));
        assert_eq!(
            immediate_wt_kind,
            Some(WatchEventKind::Worktree),
            "last_event_kind must be updated before worktree snapshot publication"
        );
        assert_eq!(wt_watcher.metrics().scans_triggered, 0);
        wt_watcher.stop_and_wait().await;
    });
}

#[test]
fn continuous_event_stream_respects_max_debounce_wait_without_starvation() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("max-debounce-wait");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let config = WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(120),
            max_debounce_wait: Duration::from_millis(150),
            storm_coalesce_threshold: 4,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");

        // 每 25ms 持续注入事件（远小于 120ms 防抖窗口，静默窗口无法到期），验证 150ms 上限仍会触发合并扫描
        let mut sent_events = 0u64;
        for idx in 0..40usize {
            watcher.notify_raw_paths(vec![handle
                .worktree_root()
                .join("src")
                .join(format!("stream_{idx}.rs"))]);
            sent_events += 1;
            if watcher.metrics().scans_triggered >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let metrics = watcher.metrics();
        assert!(
            metrics.scans_triggered >= 1,
            "max_debounce_wait must prevent indefinite debounce starvation"
        );
        assert!(
            metrics.scans_triggered < sent_events,
            "continuous stream should be coalesced into fewer scans than raw events"
        );
        assert!(metrics.coalesced_events > 0);

        watcher.stop_and_wait().await;
    });
}

fn rename_dir_with_retry(from: &Path, to: &Path) {
    let mut last_err = None;
    for _ in 0..20 {
        match fs::rename(from, to) {
            Ok(()) => return,
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
    panic!(
        "failed to rename {} -> {}: {:?}",
        from.display(),
        to.display(),
        last_err
    );
}

#[test]
fn separate_git_dir_inside_worktree_excludes_meta_and_objects_from_worktree_walk() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("separate-git-dir");
        let repo_dir = tmp.path().join("repo");
        let meta_dir = repo_dir.join(".meta");
        fs::create_dir_all(&repo_dir).expect("create repo dir");

        let meta_str = meta_dir.to_string_lossy().into_owned();
        run_git(
            &repo_dir,
            &["init", "-b", "main", "--separate-git-dir", &meta_str],
        );
        run_git(&repo_dir, &["config", "user.name", "Turret Test"]);
        run_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
        fs::write(repo_dir.join(".gitignore"), ".meta/\n").expect("write .gitignore");
        fs::write(repo_dir.join("README.md"), "initial\n").expect("write README.md");
        run_git(&repo_dir, &["add", ".gitignore", "README.md"]);
        run_git(&repo_dir, &["commit", "-m", "init separate git dir repo"]);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open separate git dir repo");

        let canon_meta = fs::canonicalize(&meta_dir).expect("canonicalize .meta");
        assert_eq!(handle.git_dir(), canon_meta.as_path());
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                &handle.git_dir().join("objects/ab/cdef0123"),
            ),
            WatchedPathClass::IgnoredObjects
        );
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                Path::new(".meta/objects/ff/9999"),
            ),
            WatchedPathClass::IgnoredObjects
        );
        assert_eq!(
            classify_watched_path(
                handle.worktree_root(),
                handle.git_dir(),
                handle.common_dir(),
                &handle.git_dir().join("HEAD"),
            ),
            WatchedPathClass::GitMetadata
        );

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
        let _ = watcher.flush().await.expect("settle startup");

        let cycles_before = watcher.metrics().poll_cycles;
        // 在工作树内部的 `.meta/objects/` 与 `.meta/logs/` 制造写入风暴，工作区遍历必须整棵跳过 `.meta`
        let obj_dir = handle.git_dir().join("objects").join("zz");
        fs::create_dir_all(&obj_dir).expect("create .meta/objects/zz");
        let mut raw_obj_paths = Vec::with_capacity(50);
        for idx in 0..50usize {
            let obj_file = obj_dir.join(format!("obj_{idx:04}"));
            if idx < 30 {
                fs::write(&obj_file, b"synthetic-separate-git-dir-object")
                    .expect("write synthetic object under .meta/objects");
            }
            raw_obj_paths.push(obj_file);
        }
        let logs_dir = handle.git_dir().join("logs");
        fs::create_dir_all(&logs_dir).expect("create .meta/logs");
        fs::write(
            logs_dir.join("noise.log"),
            b"non-watched git internal log\n",
        )
        .expect("write .meta/logs/noise.log");
        watcher.notify_raw_paths(raw_obj_paths);

        let poll_deadline = TokioInstant::now() + Duration::from_secs(3);
        while watcher.metrics().poll_cycles < cycles_before + 3 {
            assert!(
                TokioInstant::now() < poll_deadline,
                "poller should finish at least 3 cycles after .meta/objects writes"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let flushed = watcher.flush().await.expect("flush after .meta storm");
        assert_eq!(flushed.state_version, init_snap.state_version);
        let metrics = watcher.metrics();
        assert_eq!(metrics.ignored_objects_events, 50);
        assert_eq!(metrics.scans_triggered, 0);

        // 确认常规工作区文件变更仍可正常感知
        let mut rx = handle.subscribe();
        fs::write(
            handle.worktree_root().join("README.md"),
            "updated in separate git dir worktree\n",
        )
        .expect("edit README.md");
        tokio::time::timeout(Duration::from_secs(3), rx.changed())
            .await
            .expect("watcher must still detect real worktree edit")
            .expect("watch channel active");
        assert!(rx.borrow_and_update().files.iter().any(|entry| {
            entry.repo_path == "README.md" && entry.worktree_status == FileChangeStatus::Modified
        }));

        watcher.stop_and_wait().await;
    });
}

#[test]
fn pre_start_changes_are_reconciled_and_not_absorbed_as_initial_baseline() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("pre-start-change");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        assert!(init_snap.files.is_empty());

        let mut rx = handle.subscribe();

        // 初始快照发布后、监听器启动前发生外部变更，启动后必须触发刷新而非被直接吸收为基线
        fs::write(
            handle.worktree_root().join("README.md"),
            "modified before watcher start\n",
        )
        .expect("modify README.md before start");
        fs::write(
            handle.worktree_root().join("pre_start.txt"),
            "created before watcher start\n",
        )
        .expect("create pre_start.txt before start");

        let long_poll_cfg = WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher =
            RepoWatcher::start(Arc::clone(&handle), long_poll_cfg).expect("start watcher");

        tokio::time::timeout(Duration::from_secs(3), rx.changed())
            .await
            .expect("startup reconciliation must broadcast pre-start changes")
            .expect("watch channel active");
        let reconciled = watcher.flush().await.expect("flush after startup");
        assert!(reconciled.state_version > init_snap.state_version);
        assert!(reconciled.files.iter().any(|entry| {
            entry.repo_path == "README.md" && entry.worktree_status == FileChangeStatus::Modified
        }));
        assert!(reconciled
            .files
            .iter()
            .any(|entry| entry.repo_path == "pre_start.txt"));
        watcher.stop_and_wait().await;

        // 再次启动短周期监听，确认后续新增修改仍可被检测
        let fast_cfg = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher2 =
            RepoWatcher::start(Arc::clone(&handle), fast_cfg).expect("start second watcher");
        let _ = watcher2.flush().await.expect("settle second startup");
        let mut rx2 = handle.subscribe();
        fs::write(
            handle.worktree_root().join("post_start.txt"),
            "created after watcher start\n",
        )
        .expect("create post_start.txt");
        tokio::time::timeout(Duration::from_secs(3), rx2.changed())
            .await
            .expect("poller must detect post-start file creation")
            .expect("watch channel active");
        assert!(rx2
            .borrow_and_update()
            .files
            .iter()
            .any(|entry| entry.repo_path == "post_start.txt"));

        watcher2.stop_and_wait().await;
    });
}

#[test]
fn failed_refresh_preserves_dirty_state_and_recovers_on_bounded_retry() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("retry-after-fail");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
        let _ = watcher.flush().await.expect("settle startup");

        // 注入 2 次连续暂时性刷新失败，然后仅修改一次文件且此后不再触碰磁盘
        watcher.inject_transient_refresh_failures(2);
        fs::write(
            handle.worktree_root().join("README.md"),
            "must survive transient refresh failure\n",
        )
        .expect("modify README.md once");

        let deadline = TokioInstant::now() + Duration::from_secs(5);
        loop {
            let latest = handle.latest_snapshot();
            let updated = latest.state_version > init_snap.state_version
                && latest.files.iter().any(|entry| {
                    entry.repo_path == "README.md"
                        && entry.worktree_status == FileChangeStatus::Modified
                });
            if updated {
                break;
            }
            assert!(
                TokioInstant::now() < deadline,
                "bounded retry must recover failed refresh without requiring another disk write (metrics={:?})",
                watcher.metrics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let metrics = watcher.metrics();
        assert!(
            metrics.scan_errors >= 2,
            "expected at least 2 recorded transient scan errors, got {}",
            metrics.scan_errors
        );

        watcher.stop_and_wait().await;
    });
}

#[test]
fn worktree_root_drift_stops_watcher_without_reading_outside_files() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("root-drift");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        // 跨平台构造替换目录：指向另一独立 separate git dir 并含越界哨兵文件（不使用平台专属 symlink API）
        let decoy_dir = tmp.path().join("decoy");
        let other_git_dir = tmp.path().join("other-git-dir");
        fs::create_dir_all(&decoy_dir).expect("create decoy dir");
        let other_git_str = other_git_dir.to_string_lossy().into_owned();
        run_git(
            &decoy_dir,
            &["init", "-b", "main", "--separate-git-dir", &other_git_str],
        );
        fs::write(
            decoy_dir.join("outside_secret.txt"),
            "OUTSIDE_SECRET_DO_NOT_READ\n",
        )
        .expect("write outside_secret.txt");
        fs::write(decoy_dir.join("README.md"), "REPLACED_REPO_CONTENT\n")
            .expect("write decoy README.md");

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, init_snap) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open original repo");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(40),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start(Arc::clone(&handle), config).expect("start watcher");
        let _ = watcher.flush().await.expect("settle startup");

        // 移走原工作树并在原路径替换为指向他处的仓库目录
        let moved_dir = tmp.path().join("repo-moved");
        rename_dir_with_retry(&repo_dir, &moved_dir);
        rename_dir_with_retry(&decoy_dir, &repo_dir);

        let deadline = TokioInstant::now() + Duration::from_secs(5);
        while watcher.is_running() {
            assert!(
                TokioInstant::now() < deadline,
                "watcher must stop automatically upon worktree root identity drift"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert!(!watcher.is_running());
        assert!(
            watcher.drift_error().is_some(),
            "drift error must be recorded when worktree root is replaced"
        );
        assert!(watcher.metrics().scan_errors >= 1);

        let latest = handle.latest_snapshot();
        assert_eq!(latest.state_version, init_snap.state_version);
        assert!(
            latest
                .files
                .iter()
                .all(|entry| entry.repo_path != "outside_secret.txt"),
            "drifted watcher must never publish files from replaced directory"
        );

        // 漂移自停后拒绝手动刷新、焦点校验与 flush
        assert!(watcher.on_window_focus().await.is_err());
        assert!(watcher.trigger_manual_refresh().await.is_err());
        assert!(watcher.flush().await.is_err());

        watcher.stop_and_wait().await;
    });
}

#[test]
fn probe_detects_portable_metadata_changes_and_marks_incomplete_for_bounded_rescan() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("portable-meta-incomplete");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let script_path = repo_dir.join("tool.sh");
        fs::write(&script_path, "#!/bin/sh\necho ok\n").expect("write tool.sh");
        run_git(&repo_dir, &["add", "tool.sh"]);
        run_git(&repo_dir, &["commit", "-m", "add tool.sh"]);

        let manager = RepoManager::new(EnvFixState::new());
        let (handle, _) = manager
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        // 1. 验证纯可移植权限元数据变更（readonly 位 + 跨平台可执行位）进入指纹
        let identity = WatcherIdentity::capture(&handle);
        let tracked = collect_tracked_repo_paths(&handle);
        let cancel = AtomicBool::new(false);

        let p1 = probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
            .expect("initial sync probe");
        assert!(!p1.incomplete);

        let mut perms = fs::metadata(&script_path)
            .expect("stat tool.sh")
            .permissions();
        perms.set_readonly(true);
        fs::set_permissions(&script_path, perms).expect("set readonly");

        let p2 = probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
            .expect("probe after readonly change");
        assert_eq!(p1.detect_change(&p2), Some(WatchEventKind::Worktree));

        let mut restore_perms = fs::metadata(&script_path)
            .expect("stat tool.sh")
            .permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        restore_perms.set_readonly(false);
        fs::set_permissions(&script_path, restore_perms).expect("clear readonly");

        if platform::current_platform() != platform::PlatformTarget::Windows {
            let p_before_exec =
                probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
                    .expect("probe before chmod +x");
            platform::set_executable_permissions(&script_path).expect("set executable permission");
            let p_after_exec =
                probe_repo_state_sync(&identity, &tracked, ProbeLimits::default(), &cancel)
                    .expect("probe after chmod +x");
            assert_eq!(
                p_before_exec.detect_change(&p_after_exec),
                Some(WatchEventKind::Worktree)
            );
        }

        // 2. 验证触发深度/追踪哈希预算上限时显式置位 `incomplete = true` 并经有界权威重扫感知深层变更
        let deep_dir = handle.worktree_root().join("deep/l1/l2/l3");
        fs::create_dir_all(&deep_dir).expect("create deep dir before start");
        let tight_limits = ProbeLimits {
            max_worktree_walk_depth: 1,
            max_worktree_walk_entries: 100,
            max_tracked_content_hash_files: 1,
            ..ProbeLimits::default()
        };
        let fast_cfg = WatchConfig {
            poll_interval: Duration::from_millis(20),
            debounce_window: Duration::from_millis(15),
            max_debounce_wait: Duration::from_millis(60),
            storm_coalesce_threshold: 8,
        };
        let watcher = RepoWatcher::start_with_limits(Arc::clone(&handle), fast_cfg, tight_limits)
            .expect("start watcher with tight limits");
        let _ = watcher.flush().await.expect("settle startup");
        assert!(
            watcher.is_last_probe_incomplete(),
            "probe exceeding tight limits must mark incomplete = true"
        );

        fs::write(
            deep_dir.join("truncated_target.txt"),
            "beyond depth limit\n",
        )
        .expect("write deep file beyond walk depth");

        let deadline = TokioInstant::now() + Duration::from_secs(5);
        loop {
            if handle
                .latest_snapshot()
                .files
                .iter()
                .any(|entry| entry.repo_path == "deep/l1/l2/l3/truncated_target.txt")
            {
                break;
            }
            assert!(
                TokioInstant::now() < deadline,
                "bounded authoritative rescan must surface changes beyond truncated walk limits"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        watcher.stop_and_wait().await;
    });
}

#[test]
fn concurrent_watch_repo_returns_same_live_instance_and_stop_and_wait_guards_stopped_watcher() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("concurrent-register-stop");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let repo_mgr = RepoManager::new(EnvFixState::new());
        let (handle, _) = repo_mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");

        let config = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };

        // P2-05：并发注册同一 repo_id 必须原子收敛到同一个存活实例，绝不返回已被替换停止的旧实例
        let watch_mgr = WatcherManager::new_shared();
        let mut joins = Vec::with_capacity(8);
        for _ in 0..8 {
            let mgr = Arc::clone(&watch_mgr);
            let h = Arc::clone(&handle);
            let cfg = config.clone();
            joins.push(tokio::spawn(async move { mgr.watch_repo(h, cfg) }));
        }

        let mut instances = Vec::with_capacity(8);
        for join in joins {
            let w = join
                .await
                .expect("join watch_repo task")
                .expect("watch_repo ok");
            instances.push(w);
        }
        let first = &instances[0];
        assert!(first.is_running());
        for inst in &instances[1..] {
            assert!(Arc::ptr_eq(first, inst));
            assert!(inst.is_running());
        }

        // P2-06：先调用非阻塞 stop()，再调用 stop_and_wait() 仍能真正等待后台任务退出
        first.stop();
        assert!(!first.is_running());
        first.stop_and_wait().await;

        // 已停止实例必须拒绝焦点校验、手动刷新、flush 与事件注入，且不再推进指标
        let frozen_metrics = first.metrics();
        assert!(first.on_window_focus().await.is_err());
        assert!(first.trigger_manual_refresh().await.is_err());
        assert!(first.flush().await.is_err());
        first.notify_raw_paths(vec![handle.worktree_root().join("README.md")]);
        assert_eq!(first.metrics(), frozen_metrics);

        // 注册表中已停止的旧实例在再次 watch_repo 时自动重建，并通过 unwatch_repo_and_wait 彻底回收
        let replacement = watch_mgr
            .watch_repo(Arc::clone(&handle), config)
            .expect("re-register stopped watcher");
        assert!(!Arc::ptr_eq(first, &replacement));
        assert!(replacement.is_running());

        assert!(watch_mgr.unwatch_repo_and_wait(handle.repo_id()).await);
        assert!(!replacement.is_running());
        assert!(!watch_mgr.unwatch_repo_and_wait(handle.repo_id()).await);
        assert!(watch_mgr.watched_repo_ids().is_empty());
    });
}

/// P1-05：关仓一次性摘除对应会话代次的 watcher 实例，即使关仓后立即重开同仓，
/// 旧关闭流程等待旧实例退出或迟到按旧代次摘除绝不会错杀新代次 watcher。
#[test]
fn p1_05_session_generation_unwatch_prevents_stopping_reopened_watcher() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let tmp = TestTempDir::new("p1-05-generation-unwatch");
        let data_dir = tmp.path().join("app-data");
        let repo_dir = tmp.path().join("repo");
        init_test_repo(&repo_dir);

        let watch_mgr = WatcherManager::new_shared();
        let repo_mgr = RepoManager::with_env_data_dir_and_watcher_shared(
            EnvFixState::new(),
            &data_dir,
            Arc::clone(&watch_mgr),
        );

        let config = WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(20),
            max_debounce_wait: Duration::from_millis(80),
            storm_coalesce_threshold: 8,
        };

        // 1. 首次打开并启动第 1 代 watcher
        let (handle_v1, _) = repo_mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo v1");
        let repo_id = handle_v1.repo_id().to_string();
        let gen1 = handle_v1.session_generation();
        let watcher_v1 = watch_mgr
            .watch_repo(Arc::clone(&handle_v1), config.clone())
            .expect("start watcher v1");
        assert_eq!(watcher_v1.session_generation(), gen1);
        assert!(watcher_v1.is_running());

        // 2. 一次性原子关仓摘除旧会话与 watcher_v1（暂不等待其退出，模拟关闭与重开交错竞态）
        let closed_v1 = repo_mgr
            .close_repo_session(&repo_id)
            .expect("close repo v1 session must return ClosedRepoSession");
        assert_eq!(closed_v1.repo_id, repo_id);
        assert_eq!(closed_v1.session_generation, gen1);
        assert!(handle_v1.is_closed());
        assert!(closed_v1
            .watcher
            .as_ref()
            .is_some_and(|w| Arc::ptr_eq(w, &watcher_v1)));
        assert!(watch_mgr.get_watcher(&repo_id).is_none());

        // 对已关闭的旧会话句柄再次注册 watcher 必须被明确拒绝
        let stale_watch_err = watch_mgr
            .watch_repo(Arc::clone(&handle_v1), config.clone())
            .expect_err("watch_repo on closed handle must return StaleState");
        assert_eq!(stale_watch_err.code, AppErrorCode::StaleState);

        // 3. 在旧关闭任务尚未 await 完成前，立即重开同一仓库并注册第 2 代 watcher
        let (handle_v2, _) = repo_mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("reopen repo v2");
        let gen2 = handle_v2.session_generation();
        assert!(
            gen2 > gen1,
            "reopened session generation ({gen2}) must strictly exceed closed generation ({gen1})"
        );
        assert!(!handle_v2.is_closed());
        let watcher_v2 = watch_mgr
            .watch_repo(Arc::clone(&handle_v2), config)
            .expect("start watcher v2");
        assert_eq!(watcher_v2.session_generation(), gen2);
        assert!(watcher_v2.is_running());

        // 4. 旧关闭流程锁外等待被摘除的 watcher_v1 退出，并模拟迟到的旧代次 unwatch_session_and_wait
        closed_v1.wait_for_watcher_stop().await;
        assert!(!watcher_v1.is_running());
        assert!(
            !watch_mgr.unwatch_session_and_wait(&repo_id, gen1).await,
            "stale generation unwatch must never touch reopened watcher"
        );

        // 新代次 watcher_v2 与 handle_v2 必须依然存活且仍注册在表内
        assert!(!handle_v2.is_closed());
        assert!(watcher_v2.is_running());
        let active_in_table = watch_mgr
            .get_watcher(&repo_id)
            .expect("reopened watcher v2 must remain registered");
        assert!(Arc::ptr_eq(&active_in_table, &watcher_v2));

        // 5. 正常关闭第 2 代会话并等待 watcher_v2 彻底停机
        let closed_v2 = repo_mgr
            .close_repo_session(&repo_id)
            .expect("close repo v2 session");
        assert_eq!(closed_v2.session_generation, gen2);
        assert!(handle_v2.is_closed());
        closed_v2.wait_for_watcher_stop().await;
        assert!(!watcher_v2.is_running());
        assert!(watch_mgr.watched_repo_ids().is_empty());
    });
}
