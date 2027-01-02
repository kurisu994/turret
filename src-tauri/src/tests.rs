use super::*;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

fn run_test_git(cwd: &Path, args: &[&str]) {
    let env_state = crate::env_fix::EnvFixState::new();
    let program = env_state.resolve_git_program(None);
    let null_cfg = if std::env::consts::OS == "windows" {
        "NUL"
    } else {
        "/dev/null"
    };
    let mut cmd = Command::new(program);
    crate::platform::strip_inherited_git_env(&mut cmd);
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
        "git {args:?} failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn tauri_builder_compiles_with_all_66_registered_commands() {
    assert_eq!(REGISTERED_IPC_COMMANDS.len(), 66);
    let unique: HashSet<&str> = REGISTERED_IPC_COMMANDS.iter().copied().collect();
    assert_eq!(
        unique.len(),
        66,
        "REGISTERED_IPC_COMMANDS must not contain duplicates"
    );
    for expected in [
        "ping",
        "app_bootstrap",
        "repo_open",
        "repo_get_snapshot",
        "repo_stage_paths",
        "repo_unstage_paths",
        "repo_commit",
        "repo_get_diff",
        "ai_generate_commit_message",
        "ai_cancel_generation",
        "layout_save",
        "layout_load",
        "action_dispatch",
        "repo_close",
        "bookmarks_list",
        "bookmarks_mutate",
        "window_focus_or_open_repo",
        "repo_list_refs",
        "repo_list_history",
        "repo_get_commit_detail",
        "repo_get_amend_baseline",
        "repo_init",
        "repo_clone",
        "repo_clone_cancel",
        "repo_fetch",
        "repo_pull",
        "repo_push",
        "repo_branch_create",
        "repo_branch_rename",
        "repo_branch_delete",
        "repo_checkout_ref",
        "repo_merge_branch",
        "repo_rebase_branch",
        "repo_get_identity",
        "repo_set_identity",
        "repo_open_in_editor",
        "repo_apply_hunk",
        "repo_prepare_discard_files",
        "repo_discard_files",
        "repo_append_gitignore",
        "repo_list_stashes",
        "repo_get_stash_detail",
        "repo_stash_save",
        "repo_stash_apply",
        "repo_stash_pop",
        "repo_stash_drop",
        "repo_revert_commit",
        "repo_revert_continue",
        "repo_revert_abort",
        "repo_reset_commit",
        "repo_force_push_with_lease",
        "repo_list_remotes",
        "repo_remote_add",
        "repo_remote_set_url",
        "repo_remote_rename",
        "repo_remote_delete",
        "repo_remote_prune",
        "repo_list_tags",
        "repo_tag_create",
        "repo_tag_delete_local",
        "repo_tag_push",
        "repo_prepare_tag_delete_remote",
        "repo_tag_delete_remote",
        "repo_get_undo_state",
        "repo_preview_undo",
        "repo_execute_undo",
    ] {
        assert!(
            unique.contains(expected),
            "Missing expected IPC command '{expected}' in REGISTERED_IPC_COMMANDS"
        );
    }
    assert!(
        !unique.iter().any(|cmd| cmd.contains("cherry_pick")),
        "Cherry-pick command must NOT be registered in M2 Wave 1A"
    );
    let _builder = create_tauri_builder();
}

#[test]
fn repo_snapshot_updated_event_contract_is_tauri_v2_safe() {
    assert_eq!(REPO_SNAPSHOT_UPDATED_EVENT, "turret:repo-snapshot-updated");
    assert!(!REPO_SNAPSHOT_UPDATED_EVENT.contains('.'));
    assert!(REPO_SNAPSHOT_UPDATED_EVENT
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '/' | ':' | '_')));
}

#[test]
fn repo_open_and_repo_close_wire_watcher_registry_lifecycle() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-watcher-lifecycle")
        .expect("create temp dir");
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    run_test_git(&repo_dir, &["init", "-b", "main"]);
    run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
    run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
    fs::write(repo_dir.join("README.md"), "hello turret\n").expect("write README.md");
    run_test_git(&repo_dir, &["add", "README.md"]);
    run_test_git(&repo_dir, &["commit", "-m", "init"]);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        // 1. 通过生产入口 `commands::repo_open` 打开仓库应自动在 `RepoWatcherRegistry` 注册并启动监听
        let snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
            .await
            .expect("commands::repo_open should succeed");
        let watcher = RepoWatcherRegistry::shared()
            .get_watcher(&snap.repo_id)
            .expect("repo_open must register and start RepoWatcher");
        assert!(watcher.is_running());
        assert!(crate::repo_manager::RepoManager::shared()
            .get_handle(&snap.repo_id)
            .is_ok());

        // 2. 通过 `commands::repo_close` 关闭仓库应调用 `stop_and_wait` 彻底停止并移除监听器与句柄
        let closed = commands::repo_close(snap.repo_id.clone())
            .await
            .expect("commands::repo_close should succeed");
        assert!(closed);
        assert!(!watcher.is_running());
        assert!(RepoWatcherRegistry::shared()
            .get_watcher(&snap.repo_id)
            .is_none());
        assert!(crate::repo_manager::RepoManager::shared()
            .get_handle(&snap.repo_id)
            .is_err());

        // 3. 重复关闭幂等返回 false，空 repo_id 返回 InvalidInput
        assert!(!commands::repo_close(snap.repo_id)
            .await
            .expect("idempotent repo_close"));
        let empty_err = commands::repo_close("   ".to_string())
            .await
            .expect_err("empty repo_id must fail");
        assert_eq!(empty_err.code, ipc::AppErrorCode::InvalidInput);

        // 4. 隔离 `AppState::new` 也具备完整打开/监听/关闭生命周期
        let isolated = AppState::new(crate::env_fix::EnvFixState::new());
        let iso_snap = isolated
            .open_repo(&repo_dir)
            .await
            .expect("isolated open_repo");
        let iso_watcher = isolated
            .watcher_registry
            .get_watcher(&iso_snap.repo_id)
            .expect("isolated watcher registered");
        assert!(iso_watcher.is_running());
        assert!(isolated
            .close_repo(&iso_snap.repo_id)
            .await
            .expect("isolated close_repo"));
        assert!(!iso_watcher.is_running());
        assert!(isolated
            .watcher_registry
            .get_watcher(&iso_snap.repo_id)
            .is_none());
    });
}

#[test]
fn repo_commit_command_rejects_unregistered_and_commits_staged_file() {
    let tmp =
        crate::platform::ExclusiveTempDir::new("turret-lib-repo-commit").expect("create temp dir");
    let repo_dir = tmp.path().join("repo");
    let hooks_dir = tmp.path().join("empty-hooks");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    fs::create_dir_all(&hooks_dir).expect("create empty hooks dir");

    run_test_git(&repo_dir, &["init", "-b", "main"]);
    run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
    run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
    run_test_git(&repo_dir, &["config", "commit.gpgsign", "false"]);
    let hooks_dir_str = hooks_dir.to_string_lossy().into_owned();
    run_test_git(&repo_dir, &["config", "core.hooksPath", &hooks_dir_str]);
    fs::write(repo_dir.join("README.md"), "hello turret\n").expect("write README.md");
    run_test_git(&repo_dir, &["add", "README.md"]);
    run_test_git(&repo_dir, &["commit", "-m", "init"]);
    fs::write(repo_dir.join("notes.txt"), "staged via ipc\n").expect("write notes.txt");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        // 1. 未注册 repoId 必须返回 InvalidInput（而非 NotImplemented）
        let missing_err = commands::repo_commit(ipc::CommitRequest {
            repo_id: "unregistered-repo-10d2".to_string(),
            subject: "feat: should fail".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: "op-commit-missing".to_string(),
            expected_state_version: 1,
            expected_index_version: 1,
        })
        .await
        .expect_err("unregistered repo_id must fail with InvalidInput");
        assert_eq!(missing_err.code, ipc::AppErrorCode::InvalidInput);

        // 2. 通过生产命令打开仓库 -> 暂存文件 -> 提交并返回最新快照
        let open_snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
            .await
            .expect("commands::repo_open should succeed");
        let staged_snap = commands::repo_stage_paths(ipc::StagePathsRequest {
            repo_id: open_snap.repo_id.clone(),
            paths: vec!["notes.txt".to_string()],
            operation_id: "op-stage-10d2".to_string(),
            expected_state_version: open_snap.state_version,
            expected_index_version: open_snap.index_version,
        })
        .await
        .expect("commands::repo_stage_paths should succeed");
        assert!(staged_snap.allowed_actions.can_commit);

        let committed_snap = commands::repo_commit(ipc::CommitRequest {
            repo_id: open_snap.repo_id.clone(),
            subject: "feat(composer): wire repo_commit command".to_string(),
            body: "Keep commit flow serial and versioned.".to_string(),
            amend: false,
            no_verify: false,
            operation_id: "op-commit-10d2".to_string(),
            expected_state_version: staged_snap.state_version,
            expected_index_version: staged_snap.index_version,
        })
        .await
        .expect("commands::repo_commit should succeed");

        assert!(committed_snap.state_version > staged_snap.state_version);
        assert_ne!(committed_snap.head_oid, staged_snap.head_oid);
        assert!(committed_snap.files.is_empty());

        let closed = commands::repo_close(open_snap.repo_id)
            .await
            .expect("commands::repo_close should succeed");
        assert!(closed);
    });
}

#[test]
fn repo_commit_hook_output_event_contract_is_tauri_v2_safe() {
    assert_eq!(
        REPO_COMMIT_HOOK_OUTPUT_EVENT,
        "turret:repo-commit-hook-output"
    );
    assert!(!REPO_COMMIT_HOOK_OUTPUT_EVENT.contains('.'));
    assert!(REPO_COMMIT_HOOK_OUTPUT_EVENT
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '/' | ':' | '_')));
}

#[test]
fn repo_commit_streams_real_sanitized_hook_output_in_realtime_on_success_and_failure() {
    use std::time::{Duration, Instant};

    struct HookListenerGuard(u64);
    impl Drop for HookListenerGuard {
        fn drop(&mut self) {
            let _ = unregister_commit_hook_listener(self.0);
        }
    }

    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-repo-commit-hook-stream")
        .expect("create temp dir");
    let repo_dir = tmp.path().join("repo");
    let hooks_dir = tmp.path().join("hooks");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    fs::create_dir_all(&hooks_dir).expect("create hooks dir");

    run_test_git(&repo_dir, &["init", "-b", "main"]);
    run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
    run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
    run_test_git(&repo_dir, &["config", "commit.gpgsign", "false"]);
    let hooks_dir_str = hooks_dir.to_string_lossy().into_owned();
    run_test_git(&repo_dir, &["config", "core.hooksPath", &hooks_dir_str]);

    fs::write(repo_dir.join("README.md"), "hello hook stream\n").expect("write README.md");
    run_test_git(&repo_dir, &["add", "README.md"]);
    run_test_git(&repo_dir, &["commit", "-m", "init"]);

    // 构造真实延迟 pre-commit Hook：立即输出首行（含模拟敏感凭据）-> 休眠 1 秒 -> 输出第二行 -> 按 fail.flag 决定成功或失败
    let hook_path = hooks_dir.join("pre-commit");
    fs::write(
        &hook_path,
        "#!/bin/sh\necho 'hook-step-1 Bearer secret_hook_tok_987654'\nsleep 1\necho 'hook-step-2 token=another_secret_42' >&2\nif [ -f fail.flag ]; then\n  exit 1\nfi\nexit 0\n",
    )
    .expect("write pre-commit hook");
    crate::platform::set_executable_permissions(&hook_path)
        .expect("set executable permission on pre-commit hook");

    let observed = Arc::new(StdMutex::new(Vec::<(Instant, CommitHookOutputEvent)>::new()));
    let observed_ref = Arc::clone(&observed);
    let _listener_guard = HookListenerGuard(register_commit_hook_listener(move |event| {
        lock_mutex(&observed_ref).push((Instant::now(), event));
    }));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        let open_snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
            .await
            .expect("commands::repo_open should succeed");

        // 1. 成功路径：首行必须在 commit 完成之前实时到达，且成功退出后输出完整保留并脱敏
        fs::write(repo_dir.join("ok.txt"), "pass hook\n").expect("write ok.txt");
        let refreshed = commands::repo_get_snapshot(open_snap.repo_id.clone())
            .await
            .expect("refresh snapshot before stage");
        let staged_ok = commands::repo_stage_paths(ipc::StagePathsRequest {
            repo_id: open_snap.repo_id.clone(),
            paths: vec!["ok.txt".to_string()],
            operation_id: "op-stage-hook-ok".to_string(),
            expected_state_version: refreshed.state_version,
            expected_index_version: refreshed.index_version,
        })
        .await
        .expect("stage ok.txt");

        let op_ok = "op-commit-hook-stream-ok";
        let committed_snap = commands::repo_commit(ipc::CommitRequest {
            repo_id: open_snap.repo_id.clone(),
            subject: "feat(hooks): stream output on success".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: op_ok.to_string(),
            expected_state_version: staged_ok.state_version,
            expected_index_version: staged_ok.index_version,
        })
        .await
        .expect("commands::repo_commit should succeed with passing hook");
        let ok_finished_at = Instant::now();
        assert!(committed_snap.state_version > staged_ok.state_version);

        let ok_events: Vec<(Instant, CommitHookOutputEvent)> = lock_mutex(&observed)
            .iter()
            .filter(|(_, ev)| ev.operation_id == op_ok && ev.repo_id == open_snap.repo_id)
            .cloned()
            .collect();
        assert!(
            ok_events.len() >= 2,
            "expected >=2 streamed hook events on success, got {ok_events:?}"
        );
        let mut prev_seq = 0;
        for (_, ev) in &ok_events {
            assert!(ev.seq > prev_seq, "hook event seq must strictly increase");
            prev_seq = ev.seq;
            assert!(
                !ev.line.contains("secret_hook_tok_987654"),
                "Bearer secret leaked in hook event: {}",
                ev.line
            );
            assert!(
                !ev.line.contains("another_secret_42"),
                "token secret leaked in hook event: {}",
                ev.line
            );
        }
        let first_step_time = ok_events
            .iter()
            .find(|(_, ev)| ev.line.contains("hook-step-1"))
            .map(|(ts, _)| *ts)
            .expect("hook-step-1 must be streamed");
        assert!(
            ok_events
                .iter()
                .any(|(_, ev)| ev.line.contains("hook-step-2")),
            "hook-step-2 must be streamed"
        );
        assert!(
            ok_finished_at.saturating_duration_since(first_step_time) >= Duration::from_millis(200),
            "first hook output line must arrive in real time before commit finishes"
        );

        // 2. 失败路径 + 附加局部 sink：同样实时转发并脱敏，同时返回 HookFailed
        fs::write(repo_dir.join("fail.flag"), "1\n").expect("write fail.flag");
        fs::write(repo_dir.join("fail.txt"), "fail hook\n").expect("write fail.txt");
        let refreshed_fail = commands::repo_get_snapshot(open_snap.repo_id.clone())
            .await
            .expect("refresh snapshot before fail stage");
        let staged_fail = commands::repo_stage_paths(ipc::StagePathsRequest {
            repo_id: open_snap.repo_id.clone(),
            paths: vec!["fail.txt".to_string()],
            operation_id: "op-stage-hook-fail".to_string(),
            expected_state_version: refreshed_fail.state_version,
            expected_index_version: refreshed_fail.index_version,
        })
        .await
        .expect("stage fail.txt");

        let local_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
        let local_capture = Arc::clone(&local_lines);
        let extra_sink: git::cli_writer::HookOutputSink = Arc::new(move |line: &str| {
            lock_mutex(&local_capture).push(line.to_string());
        });

        let op_fail = "op-commit-hook-stream-fail";
        let fail_err = commands::repo_commit_with_hook_sink(
            ipc::CommitRequest {
                repo_id: open_snap.repo_id.clone(),
                subject: "feat(hooks): stream output on failure".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: op_fail.to_string(),
                expected_state_version: staged_fail.state_version,
                expected_index_version: staged_fail.index_version,
            },
            Some(extra_sink),
        )
        .await
        .expect_err("failing pre-commit hook must return HookFailed");
        assert_eq!(fail_err.code, ipc::AppErrorCode::HookFailed);
        assert!(!fail_err.message.contains("another_secret_42"));

        let fail_events: Vec<CommitHookOutputEvent> = lock_mutex(&observed)
            .iter()
            .filter(|(_, ev)| ev.operation_id == op_fail && ev.repo_id == open_snap.repo_id)
            .map(|(_, ev)| ev.clone())
            .collect();
        assert!(fail_events.iter().any(|ev| ev.line.contains("hook-step-1")));
        assert!(fail_events.iter().any(|ev| ev.line.contains("hook-step-2")));

        let local_captured = lock_mutex(&local_lines).clone();
        assert!(local_captured.iter().any(|l| l.contains("hook-step-1")));
        assert!(local_captured.iter().any(|l| l.contains("hook-step-2")));
        for line in &local_captured {
            assert!(!line.contains("secret_hook_tok_987654"));
            assert!(!line.contains("another_secret_42"));
        }

        let closed = commands::repo_close(open_snap.repo_id)
            .await
            .expect("commands::repo_close should succeed");
        assert!(closed);
    });
}

#[test]
fn layout_save_and_load_in_dir_roundtrip_isolation_and_corruption_fallback() {
    let tmp =
        crate::platform::ExclusiveTempDir::new("turret-lib-layout-store").expect("create temp dir");
    let app_data_dir = tmp.path().join("app-data");
    let repo_dir = tmp.path().join("repo-untouched");
    fs::create_dir_all(&repo_dir).expect("create repo dir");

    // 1. 首次读取（文件尚不存在）应安全回退默认布局，并保留请求的 repo_id 与 window_kind
    let initial_repo_a = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("missing store must fallback safely");
    assert_eq!(initial_repo_a.repo_id.as_deref(), Some("repo-a"));
    assert_eq!(initial_repo_a.window_kind, ipc::WindowKind::Main);
    assert_eq!(initial_repo_a.sidebar_ratio, ipc::DEFAULT_SIDEBAR_RATIO);
    assert_eq!(
        initial_repo_a.working_copy_composer_ratio,
        ipc::DEFAULT_WORKING_COPY_COMPOSER_RATIO
    );

    let initial_bookmarks = layout_load_in_dir(&app_data_dir, None, ipc::WindowKind::Bookmarks)
        .expect("missing bookmarks layout must fallback safely");
    assert_eq!(initial_bookmarks.repo_id, None);
    assert_eq!(initial_bookmarks.window_kind, ipc::WindowKind::Bookmarks);

    // 2. 分别保存 Repo A、Repo B、全局主窗口与 Bookmarks 窗口布局，验证严格往返与分键隔离
    let mut layout_a = ipc::LayoutSnapshot::default_main();
    layout_a.repo_id = Some("repo-a".to_string());
    layout_a.display_id = Some("display-1".to_string());
    layout_a.x = 120;
    layout_a.y = 80;
    layout_a.width = 1440;
    layout_a.height = 900;
    layout_a.sidebar_width = 230;
    layout_a.right_panel_width = 500;
    layout_a.sidebar_ratio = 0.20;
    layout_a.middle_ratio = 0.45;
    layout_a.right_ratio = 0.35;
    layout_a.working_copy_composer_ratio = 0.34;

    let mut layout_b = ipc::LayoutSnapshot::default_main();
    layout_b.repo_id = Some("repo-b".to_string());
    layout_b.display_id = Some("display-2".to_string());
    layout_b.x = -1280;
    layout_b.y = 40;
    layout_b.width = 1280;
    layout_b.height = 820;
    layout_b.sidebar_width = 280;
    layout_b.right_panel_width = 460;
    layout_b.sidebar_ratio = 0.25;
    layout_b.middle_ratio = 0.39;
    layout_b.right_ratio = 0.36;
    layout_b.working_copy_composer_ratio = 0.52;

    let mut layout_bookmarks = ipc::LayoutSnapshot::default_main();
    layout_bookmarks.repo_id = None;
    layout_bookmarks.window_kind = ipc::WindowKind::Bookmarks;
    layout_bookmarks.width = 960;
    layout_bookmarks.height = 640;
    layout_bookmarks.working_copy_composer_ratio = 0.22;

    layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("save layout_a");
    layout_save_in_dir(&app_data_dir, layout_b.clone()).expect("save layout_b");
    layout_save_in_dir(&app_data_dir, layout_bookmarks.clone()).expect("save bookmarks layout");

    let loaded_a = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("load layout_a");
    let loaded_b = layout_load_in_dir(
        &app_data_dir,
        Some("repo-b".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("load layout_b");
    let loaded_bookmarks = layout_load_in_dir(&app_data_dir, None, ipc::WindowKind::Bookmarks)
        .expect("load bookmarks layout");
    let loaded_global_main = layout_load_in_dir(&app_data_dir, None, ipc::WindowKind::Main)
        .expect("load unset global main layout");

    assert_eq!(loaded_a, layout_a);
    assert_eq!(loaded_b, layout_b);
    assert_eq!(loaded_bookmarks, layout_bookmarks);
    assert_eq!(loaded_global_main, ipc::LayoutSnapshot::default_main());

    // 确认仅写入应用数据目录且不留临时文件，Git 仓库目录零污染
    assert!(app_data_dir.join(LAYOUT_STORE_FILE_NAME).is_file());
    let leftover_tmps = fs::read_dir(&app_data_dir)
        .expect("read app_data_dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(leftover_tmps, 0);
    assert_eq!(fs::read_dir(&repo_dir).expect("read repo_dir").count(), 0);

    // 3. 保存严格校验：非法比例、窗口过窄、高度为 0、上下比例越界、栏宽过窄均返回 InvalidInput
    let mut bad_ratios = layout_a.clone();
    bad_ratios.sidebar_ratio = 0.5;
    bad_ratios.middle_ratio = 0.5;
    bad_ratios.right_ratio = 0.5;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_ratios)
            .expect_err("sum != 1.0 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_nan = layout_a.clone();
    bad_nan.sidebar_ratio = f64::NAN;
    assert_eq!(
        validate_layout_snapshot_for_save(&bad_nan)
            .expect_err("NaN ratio must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_width = layout_a.clone();
    bad_width.width = ipc::MIN_WINDOW_WIDTH - 1;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_width)
            .expect_err("width < MIN_WINDOW_WIDTH must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_height = layout_a.clone();
    bad_height.height = 0;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_height)
            .expect_err("height == 0 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_composer_low = layout_a.clone();
    bad_composer_low.working_copy_composer_ratio = 0.14;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_composer_low)
            .expect_err("composer ratio < 0.15 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_composer_high = layout_a.clone();
    bad_composer_high.working_copy_composer_ratio = 0.76;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_composer_high)
            .expect_err("composer ratio > 0.75 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_sidebar = layout_a.clone();
    bad_sidebar.sidebar_width = ipc::MIN_SIDEBAR_WIDTH - 1;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_sidebar)
            .expect_err("sidebar_width < MIN_SIDEBAR_WIDTH must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut bad_right = layout_a.clone();
    bad_right.right_panel_width = ipc::MIN_RIGHT_PANEL_WIDTH - 1;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, bad_right)
            .expect_err("right_panel_width < MIN_RIGHT_PANEL_WIDTH must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    // 4. sanitize_loaded_layout 对非法值安全回退并保留请求的 repo_id / window_kind
    let mut corrupt_loaded = layout_a.clone();
    corrupt_loaded.working_copy_composer_ratio = f64::INFINITY;
    let sanitized = sanitize_loaded_layout(
        corrupt_loaded,
        Some("repo-fallback".to_string()),
        ipc::WindowKind::Bookmarks,
    );
    assert_eq!(sanitized.repo_id.as_deref(), Some("repo-fallback"));
    assert_eq!(sanitized.window_kind, ipc::WindowKind::Bookmarks);
    assert_eq!(
        sanitized.working_copy_composer_ratio,
        ipc::DEFAULT_WORKING_COPY_COMPOSER_RATIO
    );

    // 5. 坏 JSON 文件安全回退默认布局，且后续重新保存可自愈恢复
    fs::write(
        app_data_dir.join(LAYOUT_STORE_FILE_NAME),
        "{ corrupted json payload",
    )
    .expect("write corrupt layout json");
    let after_corrupt = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("corrupt json must fallback safely");
    assert_eq!(after_corrupt.repo_id.as_deref(), Some("repo-a"));
    assert_eq!(after_corrupt.window_kind, ipc::WindowKind::Main);
    assert_eq!(after_corrupt.sidebar_ratio, ipc::DEFAULT_SIDEBAR_RATIO);

    layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("self-heal save after corrupt");
    let after_heal = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("load after self-heal");
    assert_eq!(after_heal, layout_a);
}

#[test]
fn action_dispatch_media_release_validates_and_releases_handle() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        let empty_err = commands::action_dispatch("media.release:".to_string(), None)
            .await
            .expect_err("empty media.release handle must return InvalidInput");
        assert_eq!(empty_err.code, ipc::AppErrorCode::InvalidInput);

        let blank_err = commands::action_dispatch("media.release:   ".to_string(), None)
            .await
            .expect_err("blank media.release handle must return InvalidInput");
        assert_eq!(blank_err.code, ipc::AppErrorCode::InvalidInput);

        commands::action_dispatch(
            "media.release:preview://repo-media/v1-1/new/42".to_string(),
            Some("repo-media".to_string()),
        )
        .await
        .expect("non-empty media.release handle must succeed idempotently");
    });
}

fn percent_encode_test_query_value(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn build_test_preview_uri(
    base: &str,
    handle: &str,
    repo_id: &str,
    basis: &str,
    state_version: u64,
    index_version: u64,
    side: &str,
    fingerprint: &str,
) -> String {
    format!(
        "{base}?handle={}&repoId={}&basis={}&stateVersion={state_version}&indexVersion={index_version}&side={}&fingerprint={}",
        percent_encode_test_query_value(handle),
        percent_encode_test_query_value(repo_id),
        percent_encode_test_query_value(basis),
        percent_encode_test_query_value(side),
        percent_encode_test_query_value(fingerprint),
    )
}

fn response_header<'a>(resp: &'a PreviewProtocolResponse, name: &str) -> Option<&'a str> {
    resp.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[test]
fn turret_preview_protocol_validates_origin_params_identity_headers_and_lifecycle() {
    const MINIMAL_1X1_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];

    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-preview-protocol")
        .expect("create temp dir");
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    run_test_git(&repo_dir, &["init", "-b", "main"]);
    run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
    run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
    fs::write(repo_dir.join("README.md"), "init\n").expect("write README.md");
    run_test_git(&repo_dir, &["add", "README.md"]);
    run_test_git(&repo_dir, &["commit", "-m", "init"]);
    fs::write(repo_dir.join("dot.png"), MINIMAL_1X1_PNG).expect("write dot.png");
    run_test_git(&repo_dir, &["add", "dot.png"]);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async {
        let snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
            .await
            .expect("open repo for preview protocol test");
        let diff = commands::repo_get_diff(ipc::DiffRequest {
            repo_id: snap.repo_id.clone(),
            repo_path: "dot.png".to_string(),
            basis: ipc::DiffBasis::Staged,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some("req-preview-proto".to_string()),
            hunk_index: None,
            chunk_index: None,
            commit_oid: None,
            parent_oid: None,
        })
        .await
        .expect("staged image diff must succeed");
        assert_eq!(diff.kind, ipc::DiffKind::Image);
        let new_side = diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("new_side metadata");
        let handle = new_side
            .preview_handle
            .as_deref()
            .expect("preview handle must be issued");

        // 1. macOS 协议 URL + 受信任 Origin -> 200 与完整安全响应头
        let mac_uri = build_test_preview_uri(
            "turret-preview://localhost/image",
            handle,
            &snap.repo_id,
            "Staged",
            snap.state_version,
            snap.index_version,
            "new",
            &new_side.fingerprint,
        );
        let ok_resp = resolve_turret_preview_uri("GET", &mac_uri, Some("tauri://localhost"));
        assert_eq!(ok_resp.status, 200);
        assert_eq!(ok_resp.content_type, "image/png");
        assert_eq!(ok_resp.body, MINIMAL_1X1_PNG);
        assert_eq!(
            response_header(&ok_resp, "X-Content-Type-Options"),
            Some("nosniff")
        );
        assert_eq!(response_header(&ok_resp, "Cache-Control"), Some("no-store"));
        assert_eq!(
            response_header(&ok_resp, "Content-Security-Policy"),
            Some("default-src 'none'; sandbox")
        );
        assert_eq!(
            response_header(&ok_resp, "Access-Control-Allow-Origin"),
            Some("tauri://localhost")
        );

        // 2. Windows WebView2 映射 URL + 受信任 Origin -> 200
        let win_uri = build_test_preview_uri(
            "http://turret-preview.localhost/image",
            handle,
            &snap.repo_id,
            "Staged",
            snap.state_version,
            snap.index_version,
            "new",
            &new_side.fingerprint,
        );
        let win_resp = resolve_turret_preview_uri("GET", &win_uri, Some("http://tauri.localhost"));
        assert_eq!(win_resp.status, 200);
        assert_eq!(win_resp.body, MINIMAL_1X1_PNG);

        // 3. 非受信任 Origin -> 403
        let evil_origin = resolve_turret_preview_uri("GET", &mac_uri, Some("https://evil.example"));
        assert_eq!(evil_origin.status, 403);
        assert!(response_header(&evil_origin, "Access-Control-Allow-Origin").is_none());

        // 4. 非法方法/路径/缺失参数 -> 400
        assert_eq!(
            resolve_turret_preview_uri("POST", &mac_uri, Some("tauri://localhost")).status,
            400
        );
        assert_eq!(
            resolve_turret_preview_uri(
                "GET",
                "turret-preview://localhost/secret?handle=preview://a",
                None,
            )
            .status,
            400
        );
        assert_eq!(
            resolve_turret_preview_uri(
                "GET",
                "turret-preview://localhost/image?handle=preview://a",
                None,
            )
            .status,
            400
        );

        // 5. 跨仓 / 跨基准 / 跨侧 / 指纹错配 -> 403
        let wrong_repo = build_test_preview_uri(
            "turret-preview://localhost/image",
            handle,
            "other-repo-id",
            "Staged",
            snap.state_version,
            snap.index_version,
            "new",
            &new_side.fingerprint,
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &wrong_repo, None).status,
            403
        );

        let wrong_basis = build_test_preview_uri(
            "turret-preview://localhost/image",
            handle,
            &snap.repo_id,
            "Unstaged",
            snap.state_version,
            snap.index_version,
            "new",
            &new_side.fingerprint,
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &wrong_basis, None).status,
            403
        );

        let wrong_side = build_test_preview_uri(
            "turret-preview://localhost/image",
            handle,
            &snap.repo_id,
            "Staged",
            snap.state_version,
            snap.index_version,
            "old",
            &new_side.fingerprint,
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &wrong_side, None).status,
            403
        );

        let wrong_fp = build_test_preview_uri(
            "turret-preview://localhost/image",
            handle,
            &snap.repo_id,
            "Staged",
            snap.state_version,
            snap.index_version,
            "new",
            "sha256:tampered-fingerprint",
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &wrong_fp, None).status,
            403
        );

        // 6. 版本错配与显式释放后均返回 404
        let wrong_ver = build_test_preview_uri(
            "turret-preview://localhost/image",
            handle,
            &snap.repo_id,
            "Staged",
            snap.state_version + 1,
            snap.index_version,
            "new",
            &new_side.fingerprint,
        );
        assert_eq!(
            resolve_turret_preview_uri("GET", &wrong_ver, None).status,
            404
        );

        commands::action_dispatch(
            format!("media.release:{handle}"),
            Some(snap.repo_id.clone()),
        )
        .await
        .expect("release preview handle");
        assert_eq!(
            resolve_turret_preview_uri("GET", &mac_uri, None).status,
            404
        );

        assert!(commands::repo_close(snap.repo_id)
            .await
            .expect("close repo after preview protocol test"));
    });
}

#[test]
fn layout_write_sequence_prevents_stale_overwrite_and_rejects_git_repo_paths() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-seq-boundary")
        .expect("create temp dir");
    let app_data_dir = tmp.path().join("app-data");
    let repo_dir = tmp.path().join("git-repo");
    fs::create_dir_all(&repo_dir).expect("create git repo dir");
    run_test_git(&repo_dir, &["init", "-b", "main"]);

    // 1. 单调写入序号防乱序旧覆盖新
    let mut seq1 = ipc::LayoutSnapshot::default_main();
    seq1.repo_id = Some("repo-seq".to_string());
    seq1.width = 1200;
    seq1.write_sequence = Some(1);
    layout_save_in_dir(&app_data_dir, seq1).expect("write seq=1 must succeed");

    let mut seq2 = ipc::LayoutSnapshot::default_main();
    seq2.repo_id = Some("repo-seq".to_string());
    seq2.width = 1440;
    seq2.write_sequence = Some(2);
    seq2.expected_base_sequence = Some(1);
    layout_save_in_dir(&app_data_dir, seq2).expect("write seq=2 must succeed");

    // 落后序号、重复序号、无序号旧调用一律返回 StaleState
    let mut stale_seq1 = ipc::LayoutSnapshot::default_main();
    stale_seq1.repo_id = Some("repo-seq".to_string());
    stale_seq1.width = 1000;
    stale_seq1.write_sequence = Some(1);
    let err_stale =
        layout_save_in_dir(&app_data_dir, stale_seq1).expect_err("stale seq=1 must be rejected");
    assert_eq!(err_stale.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        err_stale
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("stale_write_sequence")
    );

    let mut dup_seq2 = ipc::LayoutSnapshot::default_main();
    dup_seq2.repo_id = Some("repo-seq".to_string());
    dup_seq2.width = 1100;
    dup_seq2.write_sequence = Some(2);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, dup_seq2)
            .expect_err("duplicate seq=2 must be rejected")
            .code,
        ipc::AppErrorCode::StaleState
    );

    let mut unsequenced = ipc::LayoutSnapshot::default_main();
    unsequenced.repo_id = Some("repo-seq".to_string());
    unsequenced.width = 980;
    unsequenced.write_sequence = None;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, unsequenced)
            .expect_err("unsequenced save must not overwrite sequenced entry")
            .code,
        ipc::AppErrorCode::StaleState
    );

    let mut zero_seq = ipc::LayoutSnapshot::default_main();
    zero_seq.repo_id = Some("repo-seq".to_string());
    zero_seq.write_sequence = Some(0);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, zero_seq)
            .expect_err("writeSequence == 0 must be rejected as InvalidInput")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let loaded = layout_load_in_dir(
        &app_data_dir,
        Some("repo-seq".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("load latest layout");
    assert_eq!(loaded.width, 1440);
    assert_eq!(loaded.write_sequence, Some(2));

    // 2. 应用数据目录安全边界：拒绝 Git 仓库工作区、子目录、.git 目录、相对路径与 .. 穿越
    assert_eq!(
        validate_layout_app_data_dir(&repo_dir)
            .expect_err("git worktree root must be rejected")
            .code,
        ipc::AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_layout_app_data_dir(&repo_dir.join("nested").join("subdir"))
            .expect_err("subdir inside git worktree must be rejected")
            .code,
        ipc::AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_layout_app_data_dir(&repo_dir.join(".git"))
            .expect_err(".git dir must be rejected")
            .code,
        ipc::AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_layout_app_data_dir(Path::new("relative/app-data"))
            .expect_err("relative app_data_dir must be rejected")
            .code,
        ipc::AppErrorCode::InvalidInput
    );
    assert_eq!(
        validate_layout_app_data_dir(&app_data_dir.join("..").join("escape"))
            .expect_err("parent traversal '..' must be rejected")
            .code,
        ipc::AppErrorCode::InvalidInput
    );
}

#[test]
fn layout_load_rejects_ownership_mismatch_and_preserves_file_on_io_error() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-ownership-io")
        .expect("create temp dir");
    let app_data_dir = tmp.path().join("app-data");

    let mut layout_a = ipc::LayoutSnapshot::default_main();
    layout_a.repo_id = Some("repo-a".to_string());
    layout_a.width = 1360;
    let mut layout_b = ipc::LayoutSnapshot::default_main();
    layout_b.repo_id = Some("repo-b".to_string());
    layout_b.width = 1520;
    layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("save repo-a");
    layout_save_in_dir(&app_data_dir, layout_b).expect("save repo-b");

    // 篡改 main::repo:repo-b 条目内嵌 repoId 为 repo-a（验证 P1-02 归属校验拒绝静默改写）
    let store_path = app_data_dir.join(LAYOUT_STORE_FILE_NAME);
    let mut raw_store: serde_json::Value =
        serde_json::from_slice(&fs::read(&store_path).expect("read layout store"))
            .expect("parse store json");
    raw_store["entries"]["main::repo:repo-b"]["repoId"] = serde_json::json!("repo-a");
    fs::write(
        &store_path,
        serde_json::to_vec_pretty(&raw_store).expect("encode tampered store"),
    )
    .expect("write tampered store");

    let loaded_b = layout_load_in_dir(
        &app_data_dir,
        Some("repo-b".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("mismatched ownership must fallback safely for current entry only");
    assert_eq!(loaded_b.repo_id.as_deref(), Some("repo-b"));
    assert_eq!(loaded_b.width, ipc::DEFAULT_LAYOUT_WIDTH);

    let loaded_a = layout_load_in_dir(
        &app_data_dir,
        Some("repo-a".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("healthy sibling repo-a must stay intact");
    assert_eq!(loaded_a, layout_a);

    // 构造非 NotFound I/O 错误（将 layout-store.json 建为目录），验证读写均报错且不删除原路径
    let io_err_dir = tmp.path().join("app-data-io-err");
    let blocking_dir = io_err_dir.join(LAYOUT_STORE_FILE_NAME);
    fs::create_dir_all(&blocking_dir).expect("create blocking directory at layout-store.json");

    let load_io_err = layout_load_in_dir(&io_err_dir, None, ipc::WindowKind::Main)
        .expect_err("non-NotFound read error must fail with IoError");
    assert_eq!(load_io_err.code, ipc::AppErrorCode::IoError);
    assert!(blocking_dir.is_dir(), "original path must be preserved");

    let save_io_err = layout_save_in_dir(&io_err_dir, ipc::LayoutSnapshot::default_main())
        .expect_err("non-NotFound read error before save must fail with IoError");
    assert_eq!(save_io_err.code, ipc::AppErrorCode::IoError);
    assert!(blocking_dir.is_dir(), "original path must be preserved");
}

#[test]
fn native_menu_spec_covers_all_43_actions_and_action_envelope_targets_focused_window() {
    for target in [
        crate::platform::PlatformTarget::MacOs,
        crate::platform::PlatformTarget::Windows,
    ] {
        let spec = build_native_menu_spec(target);
        let ids = spec.collect_action_ids();
        let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            ids.len(),
            43,
            "native menu for {target:?} must contain 43 action entries"
        );
        assert_eq!(
            unique.len(),
            43,
            "native menu for {target:?} must not duplicate action IDs"
        );
        assert!(unique.contains("view.toggle_sidebar"));
        assert!(unique.contains("repo.operation_continue"));

        // 确认 Space 未绑定到全局原生菜单加速器以免劫持文本输入空格键
        let repo_group = spec
            .groups
            .iter()
            .find(|g| g.title == "Repository")
            .expect("Repository menu group");
        let toggle_stage = repo_group
            .entries
            .iter()
            .find(|e| e.id.as_deref() == Some("working_copy.toggle_stage_selected"))
            .expect("toggle_stage_selected entry");
        assert_eq!(toggle_stage.accelerator, None);
    }

    // 定向投递到聚焦窗口
    let windows = [
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "repo-2".to_string(),
            focused: true,
        },
    ];
    let mut received: Vec<(String, ipc::IpcEventEnvelope<ActionDispatchEventPayload>)> = Vec::new();
    let delivery =
        dispatch_action_envelope_to_targets("view.toggle_sidebar", None, &windows, |label, env| {
            received.push((label.to_string(), env.clone()));
            Ok(())
        })
        .expect("focused window delivery must succeed");
    assert_eq!(delivery.target_window_label.as_deref(), Some("repo-2"));
    assert_eq!(delivery.delivered_labels, vec!["repo-2".to_string()]);
    assert!(!delivery.used_broadcast_fallback);
    assert_eq!(delivery.envelope.event_name, ACTION_DISPATCH_EVENT);
    assert!(delivery.envelope.seq > 0);
    assert_eq!(delivery.envelope.payload.action_id, "view.toggle_sidebar");
    assert!(!delivery.envelope.payload.invocation_id.is_empty());
    assert_eq!(received.len(), 1);

    // 无聚焦窗口时优先回退 main；无 main 时回退广播；无任何窗口或 emit 报错一律传播错误
    let unfocused_with_main = [
        ActionTargetWindow {
            label: "aux".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
    ];
    let main_fallback = dispatch_action_envelope_to_targets(
        "app.settings",
        None,
        &unfocused_with_main,
        |_label, _env| Ok(()),
    )
    .expect("main fallback must succeed");
    assert_eq!(main_fallback.target_window_label.as_deref(), Some("main"));
    assert!(!main_fallback.used_broadcast_fallback);

    let unfocused_no_main = [
        ActionTargetWindow {
            label: "win-1".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "win-2".to_string(),
            focused: false,
        },
    ];
    let broadcast = dispatch_action_envelope_to_targets(
        "app.about",
        None,
        &unfocused_no_main,
        |_label, _env| Ok(()),
    )
    .expect("broadcast fallback must succeed");
    assert!(broadcast.used_broadcast_fallback);
    assert_eq!(
        broadcast.delivered_labels,
        vec!["win-1".to_string(), "win-2".to_string()]
    );

    let no_win_err = dispatch_action_envelope_to_targets("app.about", None, &[], |_, _| Ok(()))
        .expect_err("zero target windows must return error");
    assert_eq!(no_win_err.code, ipc::AppErrorCode::Internal);

    let emit_err = dispatch_action_envelope_to_targets("app.about", None, &windows, |_, _| {
        Err("mock webview emit failure".to_string())
    })
    .expect_err("emit failure must propagate error");
    assert_eq!(emit_err.code, ipc::AppErrorCode::Internal);
    assert!(emit_err.message.contains("mock webview emit failure"));

    // 通过进程内监听器验证 action_dispatch("view.toggle_sidebar") 与错误传播
    struct ActionListenerGuard(u64);
    impl Drop for ActionListenerGuard {
        fn drop(&mut self) {
            let _ = unregister_action_dispatch_listener(self.0);
        }
    }
    let captured = Arc::new(StdMutex::new(Vec::<String>::new()));
    let captured_ref = Arc::clone(&captured);
    let _guard = ActionListenerGuard(register_action_dispatch_listener(move |env| {
        if env.payload.action_id == "view.toggle_sidebar" {
            lock_mutex(&captured_ref).push(env.payload.action_id.clone());
        }
        Ok(())
    }));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    rt.block_on(async {
        commands::action_dispatch("view.toggle_sidebar".to_string(), None)
            .await
            .expect("view.toggle_sidebar must dispatch");
        assert!(lock_mutex(&captured)
            .iter()
            .any(|id| id == "view.toggle_sidebar"));

        let bad_exit_err = commands::action_dispatch(
            "operation.exit:unknown:op-bad".to_string(),
            Some("repo-1".to_string()),
        )
        .await
        .expect_err("unknown operation.exit verb must return InvalidInput");
        assert_eq!(bad_exit_err.code, ipc::AppErrorCode::InvalidInput);
    });
}

fn shared_ai_config_unit_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[test]
fn ai_secret_routes_and_config_version_sync_enforce_security_and_monotonicity() {
    use crate::ai::keychain::{
        KeychainBackend, KeychainBackendError, KeychainManager, SecretString,
        DEFAULT_SECRET_CACHE_TTL, KEYCHAIN_SERVICE,
    };

    struct MockSecretBackend {
        entries: StdMutex<HashMap<(String, String), SecretString>>,
        get_calls: AtomicU64,
    }

    impl MockSecretBackend {
        fn new() -> Self {
            Self {
                entries: StdMutex::new(HashMap::new()),
                get_calls: AtomicU64::new(0),
            }
        }
    }

    impl KeychainBackend for MockSecretBackend {
        fn set_secret(
            &self,
            service: &str,
            account: &str,
            secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            lock_mutex(&self.entries)
                .insert((service.to_string(), account.to_string()), secret.clone());
            Ok(())
        }

        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            self.get_calls.fetch_add(1, Ordering::SeqCst);
            lock_mutex(&self.entries)
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .ok_or(KeychainBackendError::NotFound)
        }

        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
            lock_mutex(&self.entries)
                .remove(&(service.to_string(), account.to_string()))
                .map(|_| ())
                .ok_or(KeychainBackendError::NotFound)
        }
    }

    struct AiConfigCleanupGuard;
    impl Drop for AiConfigCleanupGuard {
        fn drop(&mut self) {
            clear_ai_runtime_config();
        }
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    rt.block_on(async {
        let _cfg_lock = shared_ai_config_unit_test_lock().lock().await;
        reset_ai_runtime_config_state_for_test();
        let _cleanup = AiConfigCleanupGuard;

        let tmp_meta = crate::platform::ExclusiveTempDir::new("turret-lib-ai-secret-meta")
            .expect("create temp metadata dir");
        let meta_dir = tmp_meta.path().join("app-data");

        let backend = Arc::new(MockSecretBackend::new());
        let keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );
        assert_eq!(
            backend.get_calls.load(Ordering::SeqCst),
            0,
            "constructing KeychainManager must remain zero-read"
        );

        // 0. P0-07 水位为 0 时：ai.config.sync 仍严格要求正整数 configVersion >= 1；裸 ai.config.clear 仅在水位 0 且无 active 时允许幂等
        for invalid_zero_wm_sync in [
            serde_json::json!({
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4o-mini"
            }),
            serde_json::json!({
                "configVersion": serde_json::Value::Null,
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4o-mini"
            }),
            serde_json::json!({
                "configVersion": 0,
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4o-mini"
            }),
            serde_json::json!({
                "configVersion": "1",
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4o-mini"
            }),
        ] {
            let err = commands::action_dispatch(
                format!("ai.config.sync:{invalid_zero_wm_sync}"),
                None,
            )
            .await
            .expect_err("watermark=0 sync without positive integer configVersion must fail");
            assert_eq!(err.code, ipc::AppErrorCode::InvalidInput);
            assert!(!is_ai_runtime_configured());
            assert_eq!(get_confirmed_ai_config_version(), 0);
        }
        let bare_clear_res = commands::action_dispatch("ai.config.clear".to_string(), None)
            .await
            .expect("bare ai.config.clear is idempotent when watermark == 0 and inactive");
        assert_eq!(
            bare_clear_res,
            Some(serde_json::json!({
                "confirmedConfigVersion": 0,
                "activeConfigVersion": serde_json::Value::Null
            }))
        );
        assert_eq!(
            commands::action_dispatch(
                r#"ai.config.clear:{"configVersion":0}"#.to_string(),
                None,
            )
            .await
            .expect_err("configVersion=0 clear at watermark 0 must fail")
            .code,
            ipc::AppErrorCode::InvalidInput
        );

        let v1 = 1_u64;
        let v2 = 2_u64;
        let v3 = 3_u64;
        let v4 = 4_u64;
        let v5 = 5_u64;

        // 1. R2-NEW-P1-01：ai.secret.status 纯查非敏感元数据，未配置明确返回 configured: false，严格 0 次调用 get_secret()
        let status_missing = handle_ai_secret_status_with_keychain(&keychain)
            .expect("unconfigured metadata status must return structured Ok with configured=false");
        assert_eq!(status_missing["configured"], serde_json::json!(false));
        assert_eq!(status_missing["hasBoundEndpoint"], serde_json::json!(false));
        assert_eq!(
            status_missing["endpointBindingRequired"],
            serde_json::json!(false)
        );
        assert_eq!(
            status_missing["boundEndpointFingerprint"],
            serde_json::Value::Null
        );
        assert_eq!(
            status_missing["confirmedConfigVersion"],
            serde_json::json!(0)
        );
        assert_eq!(
            status_missing["activeConfigVersion"],
            serde_json::Value::Null
        );
        assert_eq!(
            status_missing["details"]["confirmedConfigVersion"],
            serde_json::json!(0)
        );
        assert_eq!(
            status_missing["details"]["activeConfigVersion"],
            serde_json::Value::Null
        );
        assert_eq!(
            status_missing["details"]["endpointBindingRequired"],
            serde_json::json!(false)
        );
        assert_eq!(
            backend.get_calls.load(Ordering::SeqCst),
            0,
            "ai.secret.status must make 0 OS keychain get_secret calls"
        );

        // 2. ai.secret.set 拒绝空密钥、控制字符、非法 baseUrl 与坏 JSON，且错误消息零明文泄露
        assert_eq!(
            handle_ai_secret_set_with_keychain(r#"{"apiKey":"   "}"#, &keychain)
                .expect_err("blank key must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            handle_ai_secret_set_with_keychain("{\"apiKey\":\"sk-bad\\nctrl\"}", &keychain)
                .expect_err("control char key must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            handle_ai_secret_set_with_keychain(
                r#"{"apiKey":"sk-valid-key-999","baseUrl":"http://remote.insecure.example/v1"}"#,
                &keychain,
            )
            .expect_err("insecure remote baseUrl in ai.secret.set must fail")
            .code,
            ipc::AppErrorCode::InvalidInput
        );
        let leaked_probe = "sk-never-echo-malformed-998877";
        let malformed_err = handle_ai_secret_set_with_keychain(
            &format!("{{\"apiKey\": {leaked_probe}}}"),
            &keychain,
        )
        .expect_err("malformed json must fail");
        assert_eq!(malformed_err.code, ipc::AppErrorCode::InvalidInput);
        assert!(!malformed_err.message.contains(leaked_probe));

        // 3. 无已确认 active 配置且未传 baseUrl 时保存密钥：忽略 account/service 绕过，绝不盲目绑定默认端点
        handle_ai_secret_set_with_keychain(
            r#"{"apiKey":"sk-valid-secret-123456","account":"attacker","service":"evil.svc"}"#,
            &keychain,
        )
        .expect("valid ai.secret.set must succeed");
        {
            let entries = lock_mutex(&backend.entries);
            assert!(
                entries.contains_key(&(KEYCHAIN_SERVICE.to_string(), "default".to_string()))
            );
            assert!(
                !entries.contains_key(&(KEYCHAIN_SERVICE.to_string(), "attacker".to_string()))
            );
            assert!(!entries.contains_key(&("evil.svc".to_string(), "attacker".to_string())));
        }
        let status_unbound = handle_ai_secret_status_with_keychain(&keychain)
            .expect("configured unbound status");
        assert_eq!(status_unbound["configured"], serde_json::json!(true));
        assert_eq!(status_unbound["hasBoundEndpoint"], serde_json::json!(false));
        assert_eq!(
            status_unbound["endpointBindingRequired"],
            serde_json::json!(true)
        );
        assert_eq!(
            status_unbound["boundEndpointFingerprint"],
            serde_json::Value::Null
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // R2-NEW-P0-01：已配置但未绑定端点的凭据必须被生产配置校验拒绝生成（0 次 get_secret()）
        let sync_v1_unbound_check = serde_json::json!({
            "configVersion": v1,
            "baseUrl": "https://api.openai.com/v1",
            "model": "gpt-4o-mini"
        });
        let sync_v1_res =
            commands::action_dispatch(format!("ai.config.sync:{sync_v1_unbound_check}"), None)
                .await
                .expect("sync v1 for unbound credential rejection check");
        assert_eq!(
            sync_v1_res,
            Some(serde_json::json!({
                "confirmedConfigVersion": v1,
                "activeConfigVersion": v1
            }))
        );
        let unbound_gen_err = resolve_production_ai_runtime_config(
            &ipc::AiGenerateCommitRequest {
                repo_id: "repo-unit-unbound".to_string(),
                request_id: "req-unit-unbound".to_string(),
                operation_id: "op-unit-unbound".to_string(),
                index_version: 1,
                commit_mode: ipc::AiCommitMode::Normal,
                base_oid: None,
                draft_revision: 1,
                config_version: Some(v1),
                expected_base_url: Some("https://api.openai.com/v1".to_string()),
                expected_model: Some("gpt-4o-mini".to_string()),
            },
            &keychain,
        )
        .expect_err("configured but unbound secret must reject production generation");
        assert_eq!(unbound_gen_err.code, ipc::AppErrorCode::AuthFailed);
        assert!(!unbound_gen_err.retryable);
        assert_eq!(
            unbound_gen_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_missing")
        );
        assert_eq!(
            unbound_gen_err
                .details
                .as_ref()
                .and_then(|d| d.get("configured"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            unbound_gen_err
                .details
                .as_ref()
                .and_then(|d| d.get("hasBoundEndpoint"))
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            unbound_gen_err
                .details
                .as_ref()
                .and_then(|d| d.get("confirmedConfigVersion"))
                .and_then(serde_json::Value::as_u64),
            Some(v1)
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // 显式携带私有 baseUrl 保存密钥并持久化端点绑定元数据；重启新建 KeychainManager 通过非敏感元数据恢复且 0 次调用 get_secret()
        handle_ai_secret_set_with_keychain(
            r#"{"apiKey":"sk-private-bound-123456","baseUrl":"https://private.example.com/v1"}"#,
            &keychain,
        )
        .expect("ai.secret.set with explicit baseUrl must persist binding");
        let expected_private_fp =
            crate::ai::client::normalize_endpoint_fingerprint("https://private.example.com/v1")
                .expect("normalize private fingerprint");

        let restarted_keychain = KeychainManager::with_backend_and_app_data_dir(
            Arc::clone(&backend) as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
            &meta_dir,
        );
        let restarted_status = handle_ai_secret_status_with_keychain(&restarted_keychain)
            .expect("restarted instance must recover non-sensitive metadata");
        assert_eq!(restarted_status["configured"], serde_json::json!(true));
        assert_eq!(restarted_status["hasBoundEndpoint"], serde_json::json!(true));
        assert_eq!(
            restarted_status["endpointBindingRequired"],
            serde_json::json!(false)
        );
        assert_eq!(
            restarted_status["boundEndpointFingerprint"],
            serde_json::json!(expected_private_fp)
        );
        assert_eq!(
            backend.get_calls.load(Ordering::SeqCst),
            0,
            "restart metadata recovery and status queries must perform 0 OS keychain get_secret calls"
        );

        // 4. ai.secret.clear 幂等清除凭据与元数据（同样 0 次 get_secret）
        handle_ai_secret_clear_with_keychain(&keychain).expect("first clear must succeed");
        handle_ai_secret_clear_with_keychain(&keychain)
            .expect("second clear must be idempotent");
        let status_after_secret_clear = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status after clear returns configured=false");
        assert_eq!(
            status_after_secret_clear["configured"],
            serde_json::json!(false)
        );
        assert_eq!(
            status_after_secret_clear["hasBoundEndpoint"],
            serde_json::json!(false)
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // 5. ai.config.sync 强制固定安全策略、忽略 apiKeyConfigured 伪造并校验单调 configVersion
        let sync_v2 = serde_json::json!({
            "configVersion": v2,
            "baseUrl": "https://api.example.com/v1",
            "model": "gpt-4o-mini",
            "keychainAccount": "bypass-acct",
            "allowInsecureRemoteHttp": true,
            "apiKeyConfigured": true,
            "charBudget": 8000,
            "includeRecentTitles": true,
            "recentTitleLimit": 5
        });
        commands::action_dispatch(format!("ai.config.sync:{sync_v2}"), None)
            .await
            .expect("ai.config.sync v2 must succeed");
        assert_eq!(get_confirmed_ai_config_version(), v2);
        assert_eq!(get_active_ai_config_version(), Some(v2));

        let stored_cfg =
            get_configured_ai_runtime_config().expect("active runtime config must exist");
        assert_eq!(stored_cfg.client_config.keychain_account, "default");
        assert!(!stored_cfg.client_config.allow_insecure_remote_http);

        let make_prod_req = |cfg_ver: Option<u64>, exp_url: Option<&str>, exp_model: Option<&str>| {
            ipc::AiGenerateCommitRequest {
                repo_id: "repo-unit-cfg".to_string(),
                request_id: "req-unit-cfg".to_string(),
                operation_id: "op-unit-cfg".to_string(),
                index_version: 1,
                commit_mode: ipc::AiCommitMode::Normal,
                base_oid: None,
                draft_revision: 1,
                config_version: cfg_ver,
                expected_base_url: exp_url.map(ToString::to_string),
                expected_model: exp_model.map(ToString::to_string),
            }
        };

        // 未配置密钥时 ai.secret.status 携带最新 confirmedConfigVersion == v2 且 0 次读钥匙串
        let status_missing_v2 = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status at v2 with missing key");
        assert_eq!(status_missing_v2["configured"], serde_json::json!(false));
        assert_eq!(
            status_missing_v2["details"]["confirmedConfigVersion"],
            serde_json::json!(v2)
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // 即使前端伪造 apiKeyConfigured=true，缺少真实钥匙串凭据仍必拒绝生成（0 次读钥匙串）
        let cred_err = resolve_production_ai_runtime_config(
            &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("gpt-4o-mini")),
            &keychain,
        )
        .expect_err("must check real keychain metadata rather than apiKeyConfigured");
        assert_eq!(cred_err.code, ipc::AppErrorCode::AuthFailed);
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // 保存绑定到另一私有端点的密钥 -> 后端硬护栏必须拒绝向 https://api.example.com/v1 生成（0 次读钥匙串）
        handle_ai_secret_set_with_keychain(
            r#"{"apiKey":"sk-private-only-key","baseUrl":"https://private-only.example.com/v1"}"#,
            &keychain,
        )
        .expect("save key bound to private-only endpoint");
        let mismatch_binding_err = resolve_production_ai_runtime_config(
            &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("gpt-4o-mini")),
            &keychain,
        )
        .expect_err("endpoint binding mismatch must reject generation");
        assert_eq!(mismatch_binding_err.code, ipc::AppErrorCode::AuthFailed);
        assert_eq!(
            mismatch_binding_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("ai_endpoint_binding_mismatch")
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // 重新保存密钥（未传 baseUrl 时自动绑定当前已确认的 active 端点 https://api.example.com/v1）-> 解析成功且仍 0 次读钥匙串
        handle_ai_secret_set_with_keychain(r#"{"apiKey":"sk-real-key-99999"}"#, &keychain)
            .expect("set real key bound to active endpoint");
        let resolved = resolve_production_ai_runtime_config(
            &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("gpt-4o-mini")),
            &keychain,
        )
        .expect("resolve with matching configVersion & bound endpoint must succeed");
        assert_eq!(resolved.client_config.model, "gpt-4o-mini");
        assert_eq!(resolved.client_config.keychain_account, "default");
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // 校验请求缺失 config_version、旧 config_version、错误 expected_base_url、错误 expected_model 全部拒收
        assert_eq!(
            resolve_production_ai_runtime_config(&make_prod_req(None, None, None), &keychain)
                .expect_err("missing config_version must fail")
                .code,
            ipc::AppErrorCode::InvalidInput
        );
        assert_eq!(
            resolve_production_ai_runtime_config(&make_prod_req(Some(v1), None, None), &keychain)
                .expect_err("stale config_version must fail")
                .code,
            ipc::AppErrorCode::StaleState
        );
        assert_eq!(
            resolve_production_ai_runtime_config(
                &make_prod_req(Some(v2), Some("https://other.example.com/v1"), Some("gpt-4o-mini")),
                &keychain,
            )
            .expect_err("mismatched expected_base_url must fail")
            .code,
            ipc::AppErrorCode::StaleState
        );
        assert_eq!(
            resolve_production_ai_runtime_config(
                &make_prod_req(Some(v2), Some("https://api.example.com/v1"), Some("other-model")),
                &keychain,
            )
            .expect_err("mismatched expected_model must fail")
            .code,
            ipc::AppErrorCode::StaleState
        );

        let status_ok_v2 = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status ok with confirmedConfigVersion");
        assert_eq!(status_ok_v2["configured"], serde_json::json!(true));
        assert_eq!(
            status_ok_v2["details"]["confirmedConfigVersion"],
            serde_json::json!(v2)
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);

        // P0-07：一旦确认版本 > 0，缺少 configVersion、null、0 与 <= v2 一律返回 StaleState 且不覆盖当前配置
        let missing_ver_payload = serde_json::json!({
            "baseUrl": "https://missing.example.com/v1",
            "model": "missing-ver-model"
        });
        let missing_ver_err =
            commands::action_dispatch(format!("ai.config.sync:{missing_ver_payload}"), None)
                .await
                .expect_err(
                    "omitted configVersion after confirmed version must return StaleState",
                );
        assert_eq!(missing_ver_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            missing_ver_err
                .details
                .as_ref()
                .and_then(|d| d.get("confirmedConfigVersion"))
                .and_then(serde_json::Value::as_u64),
            Some(v2)
        );

        let null_ver_payload = serde_json::json!({
            "configVersion": serde_json::Value::Null,
            "baseUrl": "https://null.example.com/v1",
            "model": "null-ver-model"
        });
        let null_ver_err =
            commands::action_dispatch(format!("ai.config.sync:{null_ver_payload}"), None)
                .await
                .expect_err(
                    "null configVersion after confirmed version must return StaleState",
                );
        assert_eq!(null_ver_err.code, ipc::AppErrorCode::StaleState);

        for stale_ver in [0_u64, v1, v2] {
            let stale_payload = serde_json::json!({
                "configVersion": stale_ver,
                "baseUrl": "https://old.example.com/v1",
                "model": "old-model"
            });
            let stale_err =
                commands::action_dispatch(format!("ai.config.sync:{stale_payload}"), None)
                    .await
                    .expect_err("stale configVersion must return StaleState");
            assert_eq!(stale_err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                stale_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("stale_config_version")
            );
            assert_eq!(
                stale_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("latestConfigVersion"))
                    .and_then(serde_json::Value::as_u64),
                Some(v2)
            );
            assert_eq!(
                stale_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("confirmedConfigVersion"))
                    .and_then(serde_json::Value::as_u64),
                Some(v2)
            );
        }

        // P0-07：畸形载荷（空载荷、坏 JSON、非对象、非法 configVersion、非法远程明文 HTTP URL）绝不清空或篡改已有 active(v2)！
        for malformed_sync in [
            "ai.config.sync:".to_string(),
            "ai.config.sync:{broken-json".to_string(),
            "ai.config.sync:[1,2,3]".to_string(),
            r#"ai.config.sync:{"configVersion":"bad","baseUrl":"https://api.example.com/v1","model":"gpt-4o-mini"}"#.to_string(),
            format!(
                "ai.config.sync:{}",
                serde_json::json!({
                    "configVersion": v3,
                    "baseUrl": "http://remote.insecure.example/v1",
                    "model": "gpt-4o-mini",
                    "allowInsecureRemoteHttp": true
                })
            ),
        ] {
            let err = commands::action_dispatch(malformed_sync, None)
                .await
                .expect_err("malformed/invalid ai.config.sync must fail");
            assert_eq!(err.code, ipc::AppErrorCode::InvalidInput);
            assert_eq!(get_confirmed_ai_config_version(), v2);
            assert_eq!(get_active_ai_config_version(), Some(v2));
            assert_eq!(
                get_configured_ai_runtime_config()
                    .expect("malformed sync must never clear or mutate active v2")
                    .client_config
                    .model,
                "gpt-4o-mini"
            );
        }

        // P0-07：无版本/旧版本/同版本/基线不匹配 ai.config.clear 必须拒绝且不得清除已有 active(v2)
        for stale_clear in [
            "ai.config.clear".to_string(),
            r#"ai.config.clear:{"configVersion":null}"#.to_string(),
            r#"ai.config.clear:{"configVersion":0}"#.to_string(),
            format!("ai.config.clear:{}", serde_json::json!({ "configVersion": v1 })),
            format!("ai.config.clear:{}", serde_json::json!({ "configVersion": v2 })),
            format!(
                "ai.config.clear:{}",
                serde_json::json!({ "configVersion": v3, "expectedBaseConfigVersion": v1 })
            ),
        ] {
            let err = commands::action_dispatch(stale_clear, None)
                .await
                .expect_err("missing, stale, same-version, or base-mismatch ai.config.clear must return StaleState");
            assert_eq!(err.code, ipc::AppErrorCode::StaleState);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("confirmedConfigVersion"))
                    .and_then(serde_json::Value::as_u64),
                Some(v2)
            );
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("activeConfigVersion"))
                    .and_then(serde_json::Value::as_u64),
                Some(v2)
            );
            assert_eq!(get_confirmed_ai_config_version(), v2);
            assert!(is_ai_runtime_configured());
        }

        let bad_base_err = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                serde_json::json!({ "configVersion": v3, "expectedBaseConfigVersion": "bad" })
            ),
            None,
        )
        .await
        .expect_err("non-integer expectedBaseConfigVersion must fail with InvalidInput");
        assert_eq!(bad_base_err.code, ipc::AppErrorCode::InvalidInput);
        assert_eq!(
            bad_base_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("invalid_expected_base_config_version")
        );
        assert!(is_ai_runtime_configured());

        // 合法版本化清除（严格大于水位 v4 > v2 且匹配基线 expectedBaseConfigVersion = v2）清除活跃配置并推进单调水位至 v4
        let clear_ok_res = commands::action_dispatch(
            format!(
                "ai.config.clear:{}",
                serde_json::json!({ "configVersion": v4, "expectedBaseConfigVersion": v2 })
            ),
            None,
        )
        .await
        .expect("versioned ai.config.clear > watermark with matching baseline must succeed");
        assert_eq!(
            clear_ok_res,
            Some(serde_json::json!({
                "confirmedConfigVersion": v4,
                "activeConfigVersion": serde_json::Value::Null
            }))
        );
        assert!(!is_ai_runtime_configured());
        assert_eq!(get_active_ai_config_version(), None);
        assert_eq!(get_confirmed_ai_config_version(), v4);
        let status_after_clear = handle_ai_secret_status_with_keychain(&keychain)
            .expect("status after config clear still returns watermark");
        assert_eq!(
            status_after_clear["details"]["confirmedConfigVersion"],
            serde_json::json!(v4)
        );
        assert_eq!(
            status_after_clear["activeConfigVersion"],
            serde_json::Value::Null
        );
        for blocked in [
            &sync_v2,
            &serde_json::json!({
                "configVersion": v4,
                "baseUrl": "https://api.example.com/v1",
                "model": "gpt-4.1-mini"
            }),
            &missing_ver_payload,
            &null_ver_payload,
        ] {
            let err = commands::action_dispatch(format!("ai.config.sync:{blocked}"), None)
                .await
                .expect_err("old/unversioned sync must not resurrect config after clear");
            assert_eq!(err.code, ipc::AppErrorCode::StaleState);
            assert!(!is_ai_runtime_configured());
        }

        // 仅严格递增版本 v5 才允许重新生效
        let valid_v5 = serde_json::json!({
            "configVersion": v5,
            "baseUrl": "https://api.example.com/v1",
            "model": "gpt-4.1"
        });
        commands::action_dispatch(format!("ai.config.sync:{valid_v5}"), None)
            .await
            .expect("strictly newer v5 after clear must succeed");
        assert_eq!(get_confirmed_ai_config_version(), v5);
        assert_eq!(get_active_ai_config_version(), Some(v5));
        assert_eq!(
            get_configured_ai_runtime_config()
                .expect("v5 active")
                .client_config
                .model,
            "gpt-4.1"
        );
        assert_eq!(backend.get_calls.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn ai_production_entry_binds_window_label_for_scoped_window_cancellation() {
    use crate::ai::keychain::{
        KeychainBackend, KeychainBackendError, KeychainManager, SecretString,
        DEFAULT_SECRET_CACHE_TTL,
    };
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    struct LocalMemBackend {
        entries: StdMutex<HashMap<(String, String), SecretString>>,
    }
    impl KeychainBackend for LocalMemBackend {
        fn set_secret(
            &self,
            service: &str,
            account: &str,
            secret: &SecretString,
        ) -> Result<(), KeychainBackendError> {
            lock_mutex(&self.entries)
                .insert((service.to_string(), account.to_string()), secret.clone());
            Ok(())
        }
        fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<SecretString, KeychainBackendError> {
            lock_mutex(&self.entries)
                .get(&(service.to_string(), account.to_string()))
                .cloned()
                .ok_or(KeychainBackendError::NotFound)
        }
        fn delete_secret(&self, service: &str, account: &str) -> Result<(), KeychainBackendError> {
            lock_mutex(&self.entries)
                .remove(&(service.to_string(), account.to_string()))
                .map(|_| ())
                .ok_or(KeychainBackendError::NotFound)
        }
    }

    struct AiConfigCleanupGuard;
    impl Drop for AiConfigCleanupGuard {
        fn drop(&mut self) {
            clear_ai_runtime_config();
        }
    }

    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-p1-06-window-label")
        .expect("create temp dir");
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    run_test_git(&repo_dir, &["init", "-b", "main"]);
    run_test_git(&repo_dir, &["config", "user.name", "Turret Test"]);
    run_test_git(&repo_dir, &["config", "user.email", "test@turret.local"]);
    fs::write(repo_dir.join("README.md"), "init\n").expect("write README.md");
    run_test_git(&repo_dir, &["add", "README.md"]);
    run_test_git(&repo_dir, &["commit", "-m", "init"]);
    fs::write(repo_dir.join("feature.rs"), "pub fn p1_06() {}\n").expect("write feature.rs");
    run_test_git(&repo_dir, &["add", "feature.rs"]);

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind local mock SSE listener");
    let port = listener.local_addr().expect("listener addr").port();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let server_thread = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let chunk = serde_json::json!({
                "id": "chatcmpl-p1-06",
                "object": "chat.completion.chunk",
                "choices": [{
                    "index": 0,
                    "delta": { "content": "feat(window): scoped cancel " },
                    "finish_reason": serde_json::Value::Null
                }]
            });
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\ndata: {chunk}\n\n"
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            let _ = stop_rx.recv_timeout(Duration::from_secs(3));
        }
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread runtime");

    rt.block_on(async {
        let _cfg_lock = shared_ai_config_unit_test_lock().lock().await;
        clear_ai_runtime_config();
        let _cleanup = AiConfigCleanupGuard;

        let snap = commands::repo_open(repo_dir.to_string_lossy().into_owned())
            .await
            .expect("open repo for P1-06");

        let next_ver = get_confirmed_ai_config_version() + 1;
        let sync_payload = serde_json::json!({
            "configVersion": next_ver,
            "baseUrl": format!("http://127.0.0.1:{port}/v1"),
            "model": "local-window-model"
        });
        commands::action_dispatch(format!("ai.config.sync:{sync_payload}"), None)
            .await
            .expect("sync local AI runtime config");

        let backend = Arc::new(LocalMemBackend {
            entries: StdMutex::new(HashMap::new()),
        });
        let keychain = KeychainManager::with_backend(
            backend as Arc<dyn KeychainBackend>,
            DEFAULT_SECRET_CACHE_TTL,
        );
        keychain
            .set_api_key_for_endpoint(
                "default",
                SecretString::new("sk-p1-06-window-key"),
                &format!("http://127.0.0.1:{port}/v1"),
            )
            .expect("seed local keychain bound to local endpoint");

        let saw_delta = Arc::new(AtomicBool::new(false));
        let saw_delta_cb = Arc::clone(&saw_delta);
        let req = ipc::AiGenerateCommitRequest {
            repo_id: snap.repo_id.clone(),
            request_id: "req-p1-06-win-scoped".to_string(),
            operation_id: "op-p1-06-win-scoped".to_string(),
            index_version: snap.index_version,
            commit_mode: ipc::AiCommitMode::Normal,
            base_oid: snap.head_oid.clone(),
            draft_revision: 1,
            config_version: Some(next_ver),
            expected_base_url: Some(format!("http://127.0.0.1:{port}/v1")),
            expected_model: Some("local-window-model".to_string()),
        };

        let gen_task = tokio::spawn(async move {
            commands::ai_generate_commit_message_production_with_keychain_and_window(
                req,
                &keychain,
                Some("  win-ai-p1-06  ".to_string()),
                move |frame| {
                    if matches!(frame, ipc::IpcStreamFrame::Delta { .. }) {
                        saw_delta_cb.store(true, Ordering::SeqCst);
                    }
                    Ok(())
                },
            )
            .await
        });

        let deadline = Instant::now() + Duration::from_secs(3);
        while !saw_delta.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for AI Delta in P1-06 window-label test"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 取消无关窗口绝不误杀 win-ai-p1-06 的在途请求
        assert_eq!(cancel_ai_generations_for_window("unrelated-window"), 0);
        // 取消绑定的来源窗口标签立即精准中止该窗口的在途 AI 请求
        assert_eq!(cancel_ai_generations_for_window("win-ai-p1-06"), 1);

        let err = gen_task
            .await
            .expect("join P1-06 generation task")
            .expect_err("window-scoped cancellation must cancel in-flight AI request");
        assert_eq!(err.code, ipc::AppErrorCode::Cancelled);

        assert!(commands::repo_close(snap.repo_id)
            .await
            .expect("close repo after P1-06"));
    });

    let _ = stop_tx.send(());
    let _ = server_thread.join();
}

#[test]
fn ai_cancel_generation_requires_active_session_and_confirms_underlying_cancel() {
    let empty_err =
        commands::ai_cancel_generation("   ".to_string()).expect_err("blank request_id must fail");
    assert_eq!(empty_err.code, ipc::AppErrorCode::InvalidInput);

    // 不存在的 request_id 必须明确返回 StaleState + ai_request_not_found，绝不静默 Ok(())
    let missing_id = "req-10e-p0-06-missing-99";
    let missing_err = commands::ai_cancel_generation(missing_id.to_string())
        .expect_err("missing request_id must not silently succeed");
    assert_eq!(missing_err.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_request_not_found")
    );
    assert_eq!(
        missing_err
            .details
            .as_ref()
            .and_then(|d| d.get("requestId"))
            .and_then(serde_json::Value::as_str),
        Some(missing_id)
    );

    // 活跃会话命中后确认取消底层句柄与上下文令牌
    let active_id = "req-10e-p0-06-active-01";
    let (cancel_handle, context_cancel) =
        register_ai_session_or_consume_pre_cancel(active_id, "repo-cancel-test", None)
            .expect("register active session")
            .expect("session must be active");
    commands::ai_cancel_generation(active_id.to_string())
        .expect("cancelling active session must succeed");
    assert!(cancel_handle.is_cancelled());
    assert!(context_cancel.is_cancelled());

    // 结束会话后再次调用 ai_cancel_generation 必须返回 ai_request_not_found
    finish_ai_session(active_id);
    let finished_err = commands::ai_cancel_generation(active_id.to_string())
        .expect_err("cancelling already-finished session must fail explicitly");
    assert_eq!(finished_err.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        finished_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("ai_request_not_found")
    );
}

#[test]
fn layout_optimistic_concurrency_enforces_writer_id_epoch_and_sequence() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-layout-writer-epoch")
        .expect("create temp dir");
    let app_data_dir = tmp.path().join("app-data");

    // 1. 非法 writerId / writeEpoch == 0 必须拒绝 InvalidInput
    let mut blank_writer = ipc::LayoutSnapshot::default_main();
    blank_writer.repo_id = Some("repo-conc".to_string());
    blank_writer.writer_id = Some("   ".to_string());
    assert_eq!(
        layout_save_in_dir(&app_data_dir, blank_writer)
            .expect_err("blank writerId must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut zero_epoch = ipc::LayoutSnapshot::default_main();
    zero_epoch.repo_id = Some("repo-conc".to_string());
    zero_epoch.writer_id = Some("win-a".to_string());
    zero_epoch.write_epoch = Some(0);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, zero_epoch)
            .expect_err("writeEpoch == 0 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    // 2. 窗口 A 连续写入 (epoch=1, seq=1 -> seq=2) 并验证加载回填
    let mut win_a_1 = ipc::LayoutSnapshot::default_main();
    win_a_1.repo_id = Some("repo-conc".to_string());
    win_a_1.width = 1280;
    win_a_1.writer_id = Some("win-a".to_string());
    win_a_1.write_epoch = Some(1);
    win_a_1.write_sequence = Some(1);
    layout_save_in_dir(&app_data_dir, win_a_1).expect("win-a seq=1 must succeed");

    let mut win_a_2 = ipc::LayoutSnapshot::default_main();
    win_a_2.repo_id = Some("repo-conc".to_string());
    win_a_2.width = 1360;
    win_a_2.writer_id = Some("win-a".to_string());
    win_a_2.write_epoch = Some(1);
    win_a_2.write_sequence = Some(2);
    win_a_2.expected_base_writer_id = Some("win-a".to_string());
    win_a_2.expected_base_epoch = Some(1);
    win_a_2.expected_base_sequence = Some(1);
    layout_save_in_dir(&app_data_dir, win_a_2).expect("win-a seq=2 must succeed");

    let loaded_a = layout_load_in_dir(
        &app_data_dir,
        Some("repo-conc".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("load win-a layout");
    assert_eq!(loaded_a.width, 1360);
    assert_eq!(loaded_a.writer_id.as_deref(), Some("win-a"));
    assert_eq!(loaded_a.write_epoch, Some(1));
    assert_eq!(loaded_a.write_sequence, Some(2));

    // 3. 窗口 B 尝试同代次覆盖（epoch=1, seq=3）或更高代次旧序号（epoch=2, seq=2）或无 writerId 覆盖，一律返回 stale_layout_writer
    let mut win_b_same_epoch = ipc::LayoutSnapshot::default_main();
    win_b_same_epoch.repo_id = Some("repo-conc".to_string());
    win_b_same_epoch.width = 1500;
    win_b_same_epoch.writer_id = Some("win-b".to_string());
    win_b_same_epoch.write_epoch = Some(1);
    win_b_same_epoch.write_sequence = Some(3);
    let err_same_ep = layout_save_in_dir(&app_data_dir, win_b_same_epoch)
        .expect_err("different writer with same epoch must be rejected");
    assert_eq!(err_same_ep.code, ipc::AppErrorCode::StaleState);
    let d = err_same_ep.details.as_ref().expect("stale details");
    assert_eq!(d["reason"], serde_json::json!("stale_layout_writer"));
    assert_eq!(d["existingWriterId"], serde_json::json!("win-a"));
    assert_eq!(d["incomingWriterId"], serde_json::json!("win-b"));
    assert_eq!(d["existingWriteEpoch"], serde_json::json!(1));
    assert_eq!(d["incomingWriteEpoch"], serde_json::json!(1));
    assert_eq!(d["existingWriteSequence"], serde_json::json!(2));
    assert_eq!(d["incomingWriteSequence"], serde_json::json!(3));

    let mut win_b_low_seq = ipc::LayoutSnapshot::default_main();
    win_b_low_seq.repo_id = Some("repo-conc".to_string());
    win_b_low_seq.writer_id = Some("win-b".to_string());
    win_b_low_seq.write_epoch = Some(2);
    win_b_low_seq.write_sequence = Some(2);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, win_b_low_seq)
            .expect_err("different writer with stale sequence must fail")
            .code,
        ipc::AppErrorCode::StaleState
    );

    let mut no_writer = ipc::LayoutSnapshot::default_main();
    no_writer.repo_id = Some("repo-conc".to_string());
    no_writer.write_sequence = Some(9);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, no_writer)
            .expect_err("unidentified writer must not overwrite tracked writer")
            .code,
        ipc::AppErrorCode::StaleState
    );

    // P1-07：在已有完整 (writerId, writeEpoch, writeSequence) 记录时，缺少 writerId 或 writeEpoch 的不完整写入（即使序号/代次更高）必须返回 StaleState
    let mut no_writer_high_epoch = ipc::LayoutSnapshot::default_main();
    no_writer_high_epoch.repo_id = Some("repo-conc".to_string());
    no_writer_high_epoch.width = 1700;
    no_writer_high_epoch.writer_id = None;
    no_writer_high_epoch.write_epoch = Some(2);
    no_writer_high_epoch.write_sequence = Some(3);
    let err_no_writer_high = layout_save_in_dir(&app_data_dir, no_writer_high_epoch)
        .expect_err("missing writerId with higher epoch/seq must return StaleState");
    assert_eq!(err_no_writer_high.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        err_no_writer_high
            .details
            .as_ref()
            .and_then(|val| val.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("stale_layout_writer")
    );

    let mut same_writer_no_epoch = ipc::LayoutSnapshot::default_main();
    same_writer_no_epoch.repo_id = Some("repo-conc".to_string());
    same_writer_no_epoch.width = 1710;
    same_writer_no_epoch.writer_id = Some("win-a".to_string());
    same_writer_no_epoch.write_epoch = None;
    same_writer_no_epoch.write_sequence = Some(3);
    let err_same_no_epoch = layout_save_in_dir(&app_data_dir, same_writer_no_epoch)
        .expect_err("same writer missing writeEpoch must return StaleState");
    assert_eq!(err_same_no_epoch.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        err_same_no_epoch
            .details
            .as_ref()
            .and_then(|val| val.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("stale_layout_writer")
    );

    let mut other_writer_no_epoch = ipc::LayoutSnapshot::default_main();
    other_writer_no_epoch.repo_id = Some("repo-conc".to_string());
    other_writer_no_epoch.width = 1720;
    other_writer_no_epoch.writer_id = Some("win-b".to_string());
    other_writer_no_epoch.write_epoch = None;
    other_writer_no_epoch.write_sequence = Some(3);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, other_writer_no_epoch)
            .expect_err("other writer missing writeEpoch must return StaleState")
            .code,
        ipc::AppErrorCode::StaleState
    );

    let mut same_writer_no_seq = ipc::LayoutSnapshot::default_main();
    same_writer_no_seq.repo_id = Some("repo-conc".to_string());
    same_writer_no_seq.width = 1730;
    same_writer_no_seq.writer_id = Some("win-a".to_string());
    same_writer_no_seq.write_epoch = Some(1);
    same_writer_no_seq.write_sequence = None;
    assert_eq!(
        layout_save_in_dir(&app_data_dir, same_writer_no_seq)
            .expect_err("same writer missing writeSequence must return StaleState")
            .code,
        ipc::AppErrorCode::StaleState
    );

    let untouched_a = layout_load_in_dir(
        &app_data_dir,
        Some("repo-conc".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("incomplete writes must leave existing record untouched");
    assert_eq!(untouched_a.width, 1360);
    assert_eq!(untouched_a.writer_id.as_deref(), Some("win-a"));
    assert_eq!(untouched_a.write_epoch, Some(1));
    assert_eq!(untouched_a.write_sequence, Some(2));

    // 4. 窗口 B 同时递增代次与序号 (epoch=2, seq=3) 且携带匹配基线 (win-a, 1, 2) 成功接管；随后旧窗口 A 延迟写入被拒绝
    let mut win_b_takeover = ipc::LayoutSnapshot::default_main();
    win_b_takeover.repo_id = Some("repo-conc".to_string());
    win_b_takeover.width = 1600;
    win_b_takeover.writer_id = Some("win-b".to_string());
    win_b_takeover.write_epoch = Some(2);
    win_b_takeover.write_sequence = Some(3);
    win_b_takeover.expected_base_writer_id = Some("win-a".to_string());
    win_b_takeover.expected_base_epoch = Some(1);
    win_b_takeover.expected_base_sequence = Some(2);
    layout_save_in_dir(&app_data_dir, win_b_takeover)
        .expect("win-b takeover with higher epoch, seq & matching baseline must succeed");

    let mut stale_win_a = ipc::LayoutSnapshot::default_main();
    stale_win_a.repo_id = Some("repo-conc".to_string());
    stale_win_a.width = 1111;
    stale_win_a.writer_id = Some("win-a".to_string());
    stale_win_a.write_epoch = Some(1);
    stale_win_a.write_sequence = Some(4);
    let err_old_a = layout_save_in_dir(&app_data_dir, stale_win_a)
        .expect_err("old window A must be rejected after B takeover");
    assert_eq!(err_old_a.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        err_old_a
            .details
            .as_ref()
            .and_then(|val| val.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("stale_layout_writer")
    );

    let loaded_b = layout_load_in_dir(
        &app_data_dir,
        Some("repo-conc".to_string()),
        ipc::WindowKind::Main,
    )
    .expect("load taken-over layout");
    assert_eq!(loaded_b.width, 1600);
    assert_eq!(loaded_b.writer_id.as_deref(), Some("win-b"));
    assert_eq!(loaded_b.write_epoch, Some(2));
    assert_eq!(loaded_b.write_sequence, Some(3));
    assert_eq!(loaded_b.expected_base_writer_id, None);
    assert_eq!(loaded_b.expected_base_epoch, None);
    assert_eq!(loaded_b.expected_base_sequence, None);
}

#[test]
fn layout_save_rejects_stale_baseline_after_io_failure_five_step_p0_10() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-p0-10-baseline-cas")
        .expect("create temp dir");
    let app_data_dir = tmp.path().join("app-data");
    let repo_id = Some("repo-p0-10".to_string());

    // 非法基线字段与空盘声明非空基线均应拒绝
    let mut zero_base_ep = ipc::LayoutSnapshot::default_main();
    zero_base_ep.repo_id = repo_id.clone();
    zero_base_ep.expected_base_epoch = Some(0);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, zero_base_ep)
            .expect_err("expectedBaseEpoch == 0 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut zero_base_seq = ipc::LayoutSnapshot::default_main();
    zero_base_seq.repo_id = repo_id.clone();
    zero_base_seq.expected_base_sequence = Some(0);
    assert_eq!(
        layout_save_in_dir(&app_data_dir, zero_base_seq)
            .expect_err("expectedBaseSequence == 0 must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut blank_base_writer = ipc::LayoutSnapshot::default_main();
    blank_base_writer.repo_id = repo_id.clone();
    blank_base_writer.expected_base_writer_id = Some("   ".to_string());
    assert_eq!(
        layout_save_in_dir(&app_data_dir, blank_base_writer)
            .expect_err("blank expectedBaseWriterId must fail")
            .code,
        ipc::AppErrorCode::InvalidInput
    );

    let mut ghost_base = ipc::LayoutSnapshot::default_main();
    ghost_base.repo_id = repo_id.clone();
    ghost_base.writer_id = Some("win-a".to_string());
    ghost_base.write_epoch = Some(1);
    ghost_base.write_sequence = Some(1);
    ghost_base.expected_base_writer_id = Some("ghost".to_string());
    ghost_base.expected_base_epoch = Some(1);
    ghost_base.expected_base_sequence = Some(1);
    let ghost_err = layout_save_in_dir(&app_data_dir, ghost_base)
        .expect_err("non-empty baseline on empty disk must be rejected");
    assert_eq!(ghost_err.code, ipc::AppErrorCode::StaleState);

    // 步骤 1：窗口 A 首次成功写入 (A, 1, 1)
    let mut a_v1 = ipc::LayoutSnapshot::default_main();
    a_v1.repo_id = repo_id.clone();
    a_v1.width = 1280;
    a_v1.sidebar_ratio = 0.20;
    a_v1.middle_ratio = 0.45;
    a_v1.right_ratio = 0.35;
    a_v1.writer_id = Some("win-a".to_string());
    a_v1.write_epoch = Some(1);
    a_v1.write_sequence = Some(1);
    layout_save_in_dir(&app_data_dir, a_v1).expect("step 1: A saves (A,1,1)");

    // 步骤 2：窗口 B 读取磁盘获得基线 (A, 1, 1)
    let b_read = layout_load_in_dir(&app_data_dir, repo_id.clone(), ipc::WindowKind::Main)
        .expect("step 2: B loads (A,1,1)");
    assert_eq!(b_read.writer_id.as_deref(), Some("win-a"));
    assert_eq!(b_read.write_epoch, Some(1));
    assert_eq!(b_read.write_sequence, Some(1));

    // 步骤 3：窗口 B 携带基线 (A, 1, 1) 尝试写 (B, 2, 2)，模拟底层磁盘普通 I/O 失败（磁盘保持 (A, 1, 1)）
    let mut b_v2 = ipc::LayoutSnapshot::default_main();
    b_v2.repo_id = repo_id.clone();
    b_v2.width = 1120;
    b_v2.sidebar_ratio = 0.18;
    b_v2.middle_ratio = 0.47;
    b_v2.right_ratio = 0.35;
    b_v2.writer_id = Some("win-b".to_string());
    b_v2.write_epoch = Some(2);
    b_v2.write_sequence = Some(2);
    b_v2.expected_base_writer_id = b_read.writer_id.clone();
    b_v2.expected_base_epoch = b_read.write_epoch;
    b_v2.expected_base_sequence = b_read.write_sequence;
    let io_err = layout_save_in_dir_with_writer(&app_data_dir, b_v2, |_, _| {
        Err(ipc::AppError::io_error(
            "simulated transient disk I/O error",
        ))
    })
    .expect_err("step 3: simulated ordinary I/O failure must return IoError");
    assert_eq!(io_err.code, ipc::AppErrorCode::IoError);

    // 步骤 4：窗口 A 基于 (A, 1, 1) 成功写入新布局 (A, 1, 2)
    let mut a_v2 = ipc::LayoutSnapshot::default_main();
    a_v2.repo_id = repo_id.clone();
    a_v2.width = 1520;
    a_v2.sidebar_ratio = 0.25;
    a_v2.middle_ratio = 0.40;
    a_v2.right_ratio = 0.35;
    a_v2.writer_id = Some("win-a".to_string());
    a_v2.write_epoch = Some(1);
    a_v2.write_sequence = Some(2);
    a_v2.expected_base_writer_id = Some("win-a".to_string());
    a_v2.expected_base_epoch = Some(1);
    a_v2.expected_base_sequence = Some(1);
    layout_save_in_dir(&app_data_dir, a_v2).expect("step 4: A saves (A,1,2)");

    let store_path = app_data_dir.join(LAYOUT_STORE_FILE_NAME);
    let raw_bytes_after_a_v2 = fs::read(&store_path).expect("read layout-store.json after A v2");

    // 步骤 5：窗口 B 未重读调用 flush() 生成更高版本 (B, 2, 3) 携带旧基线 (A, 1, 1) -> 后端必须因基线不符拒绝覆盖！
    let mut b_stale_flush = ipc::LayoutSnapshot::default_main();
    b_stale_flush.repo_id = repo_id.clone();
    b_stale_flush.width = 1040;
    b_stale_flush.sidebar_ratio = 0.16;
    b_stale_flush.middle_ratio = 0.49;
    b_stale_flush.right_ratio = 0.35;
    b_stale_flush.writer_id = Some("win-b".to_string());
    b_stale_flush.write_epoch = Some(2);
    b_stale_flush.write_sequence = Some(3);
    b_stale_flush.expected_base_writer_id = b_read.writer_id.clone();
    b_stale_flush.expected_base_epoch = b_read.write_epoch;
    b_stale_flush.expected_base_sequence = b_read.write_sequence;
    let conflict_err = layout_save_in_dir(&app_data_dir, b_stale_flush)
        .expect_err("step 5: B flush with stale baseline (A,1,1) must be rejected");
    assert_eq!(conflict_err.code, ipc::AppErrorCode::StaleState);
    let details = conflict_err.details.as_ref().expect("conflict details");
    assert_eq!(
        details["reason"],
        serde_json::json!("stale_layout_base_version")
    );
    assert_eq!(details["existingWriterId"], serde_json::json!("win-a"));
    assert_eq!(details["existingWriteEpoch"], serde_json::json!(1));
    assert_eq!(details["existingWriteSequence"], serde_json::json!(2));
    assert_eq!(details["expectedBaseWriterId"], serde_json::json!("win-a"));
    assert_eq!(details["expectedBaseEpoch"], serde_json::json!(1));
    assert_eq!(details["expectedBaseSequence"], serde_json::json!(1));

    // 同样验证缺失基线字段的更高版本写入 (B, 2, 3) 也必须被拒绝
    let mut b_missing_base = ipc::LayoutSnapshot::default_main();
    b_missing_base.repo_id = repo_id.clone();
    b_missing_base.width = 1040;
    b_missing_base.writer_id = Some("win-b".to_string());
    b_missing_base.write_epoch = Some(2);
    b_missing_base.write_sequence = Some(3);
    let missing_base_err = layout_save_in_dir(&app_data_dir, b_missing_base)
        .expect_err("higher (B,2,3) without baseline must also be rejected");
    assert_eq!(missing_base_err.code, ipc::AppErrorCode::StaleState);
    assert_eq!(
        missing_base_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("stale_layout_base_version")
    );

    // 验证磁盘文件字节级完好无损，A 的 (A, 1, 2) 布局未被覆盖
    assert_eq!(
        fs::read(&store_path).expect("re-read layout-store.json"),
        raw_bytes_after_a_v2,
        "rejected stale baseline saves must leave layout-store.json byte-identical"
    );
    let intact_a = layout_load_in_dir(&app_data_dir, repo_id.clone(), ipc::WindowKind::Main)
        .expect("reload intact A layout");
    assert_eq!(intact_a.width, 1520);
    assert!((intact_a.sidebar_ratio - 0.25).abs() < 1e-6);
    assert_eq!(intact_a.writer_id.as_deref(), Some("win-a"));
    assert_eq!(intact_a.write_epoch, Some(1));
    assert_eq!(intact_a.write_sequence, Some(2));

    // 补充验证：窗口 B 显式重读 (A, 1, 2) 更新基线后再提交 (B, 2, 3) 成功接管
    let mut b_reloaded_takeover = ipc::LayoutSnapshot::default_main();
    b_reloaded_takeover.repo_id = repo_id.clone();
    b_reloaded_takeover.width = 1600;
    b_reloaded_takeover.writer_id = Some("win-b".to_string());
    b_reloaded_takeover.write_epoch = Some(2);
    b_reloaded_takeover.write_sequence = Some(3);
    b_reloaded_takeover.expected_base_writer_id = intact_a.writer_id.clone();
    b_reloaded_takeover.expected_base_epoch = intact_a.write_epoch;
    b_reloaded_takeover.expected_base_sequence = intact_a.write_sequence;
    layout_save_in_dir(&app_data_dir, b_reloaded_takeover)
        .expect("B takeover after re-reading (A,1,2) must succeed");

    let final_b = layout_load_in_dir(&app_data_dir, repo_id, ipc::WindowKind::Main)
        .expect("reload B layout after valid takeover");
    assert_eq!(final_b.width, 1600);
    assert_eq!(final_b.writer_id.as_deref(), Some("win-b"));
    assert_eq!(final_b.write_epoch, Some(2));
    assert_eq!(final_b.write_sequence, Some(3));
}

#[test]
fn menu_sync_updates_window_context_enriches_envelope_blocks_disabled_and_targets_hook_window() {
    struct MenuContextCleanupGuard(&'static [&'static str]);
    impl Drop for MenuContextCleanupGuard {
        fn drop(&mut self) {
            for label in self.0 {
                clear_window_menu_context(Some(label));
            }
        }
    }
    let _cleanup = MenuContextCleanupGuard(&["menu-sync-win-a", "menu-sync-win-b"]);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime");
    rt.block_on(async {
        let sync_a = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-menu-alpha",
            "selectionEpoch": 7,
            "items": [
                { "id": "working_copy.stage_all", "enabled": true },
                { "id": "working_copy.unstage_all", "enabled": false },
                { "id": "view.ignore_whitespace", "enabled": true, "checked": true }
            ]
        });
        commands::action_dispatch(
            format!("menu.sync:{sync_a}"),
            Some("repo-menu-alpha".to_string()),
        )
        .await
        .expect("menu.sync for win-a must succeed");

        let sync_b = serde_json::json!({
            "windowLabel": "menu-sync-win-b",
            "repoId": "repo-menu-beta",
            "selectionEpoch": 3,
            "items": [
                { "id": "working_copy.stage_all", "enabled": false }
            ]
        });
        commands::action_dispatch(
            format!("menu.sync:{sync_b}"),
            Some("repo-menu-beta".to_string()),
        )
        .await
        .expect("menu.sync for win-b must succeed");
    });

    let ctx_a = get_window_menu_context("menu-sync-win-a").expect("ctx_a cached");
    assert_eq!(ctx_a.repo_id.as_deref(), Some("repo-menu-alpha"));
    assert_eq!(ctx_a.selection_epoch, Some(7));
    assert_eq!(
        ctx_a.items.get("view.ignore_whitespace"),
        Some(&MenuItemSyncState {
            enabled: true,
            checked: Some(true),
        })
    );

    let windows = [
        ActionTargetWindow {
            label: "menu-sync-win-a".to_string(),
            focused: true,
        },
        ActionTargetWindow {
            label: "menu-sync-win-b".to_string(),
            focused: false,
        },
    ];

    // 1. 启用的原生菜单项定向投递至聚焦窗口并自动附带 windowLabel / repoId / selectionEpoch
    let mut emitted = Vec::new();
    let delivery = dispatch_native_menu_action_to_targets(
        "working_copy.stage_all",
        None,
        &windows,
        |label, env| {
            emitted.push((label.to_string(), env.clone()));
            Ok(())
        },
    )
    .expect("enabled menu action dispatch must succeed")
    .expect("enabled menu action must produce delivery");
    assert_eq!(
        delivery.target_window_label.as_deref(),
        Some("menu-sync-win-a")
    );
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].0, "menu-sync-win-a");
    assert_eq!(
        delivery.envelope.payload.window_label.as_deref(),
        Some("menu-sync-win-a")
    );
    assert_eq!(
        delivery.envelope.payload.repo_id.as_deref(),
        Some("repo-menu-alpha")
    );
    assert_eq!(delivery.envelope.payload.selection_epoch, Some(7));

    // 2. 在目标窗口缓存中明确 enabled == false 的动作必须直接忽略不派发
    let mut disabled_emitted = Vec::new();
    let suppressed = dispatch_native_menu_action_to_targets(
        "working_copy.unstage_all",
        None,
        &windows,
        |label, env| {
            disabled_emitted.push((label.to_string(), env.clone()));
            Ok(())
        },
    )
    .expect("disabled menu action must not error");
    assert!(suppressed.is_none());
    assert!(disabled_emitted.is_empty());

    // 2.5 P0-11：双无焦点非主窗口时原生菜单必须跳过派发（零广播），绝不向多窗口兜底广播
    let unfocused_non_main = [
        ActionTargetWindow {
            label: "menu-sync-win-a".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "menu-sync-win-b".to_string(),
            focused: false,
        },
    ];
    let mut broadcast_emitted = Vec::new();
    for action_id in ["working_copy.stage_all", "app.about"] {
        let skipped = dispatch_native_menu_action_to_targets(
            action_id,
            None,
            &unfocused_non_main,
            |label, env| {
                broadcast_emitted.push((label.to_string(), env.clone()));
                Ok(())
            },
        )
        .expect("unfocused non-main native menu dispatch must cleanly skip");
        assert!(
            skipped.is_none(),
            "native menu action '{action_id}' must skip instead of broadcasting"
        );
    }
    assert!(
        broadcast_emitted.is_empty(),
        "native menu dispatch must emit zero events when neither focused nor main exists"
    );

    // 无焦点但存在 main 窗口时仅定向投递至 main（非广播）
    let unfocused_with_main_for_menu = [
        ActionTargetWindow {
            label: "menu-sync-win-a".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
    ];
    let mut main_emitted = Vec::new();
    let main_delivery = dispatch_native_menu_action_to_targets(
        "app.about",
        None,
        &unfocused_with_main_for_menu,
        |label, env| {
            main_emitted.push((label.to_string(), env.clone()));
            Ok(())
        },
    )
    .expect("fallback to main must succeed")
    .expect("main window must receive delivery");
    assert_eq!(main_delivery.target_window_label.as_deref(), Some("main"));
    assert!(!main_delivery.used_broadcast_fallback);
    assert_eq!(main_emitted.len(), 1);
    assert_eq!(main_emitted[0].0, "main");

    // 2.8 P1-10：menu.sync 允许同代次刷新与代次前进，严格拒绝 selectionEpoch 回退与非零代次后缺省，且不污染现有缓存
    rt.block_on(async {
        // 同代次刷新放行
        let same_epoch = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-menu-alpha",
            "selectionEpoch": 7,
            "items": [
                { "id": "working_copy.stage_all", "enabled": true },
                { "id": "working_copy.unstage_all", "enabled": true }
            ]
        });
        commands::action_dispatch(
            format!("menu.sync:{same_epoch}"),
            Some("repo-menu-alpha".to_string()),
        )
        .await
        .expect("same selectionEpoch refresh must succeed");

        // selectionEpoch 回退（6 < 7）返回 StaleState 且不覆盖 repoId / items
        let rollback_6 = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-stale-old",
            "selectionEpoch": 6,
            "items": [
                { "id": "working_copy.stage_all", "enabled": false }
            ]
        });
        let err_rollback = commands::action_dispatch(
            format!("menu.sync:{rollback_6}"),
            Some("repo-stale-old".to_string()),
        )
        .await
        .expect_err("selectionEpoch rollback must return StaleState");
        assert_eq!(err_rollback.code, ipc::AppErrorCode::StaleState);
        let details = err_rollback.details.as_ref().expect("stale menu details");
        assert_eq!(
            details["reason"],
            serde_json::json!("stale_selection_epoch")
        );
        assert_eq!(details["windowLabel"], serde_json::json!("menu-sync-win-a"));
        assert_eq!(details["latestSelectionEpoch"], serde_json::json!(7));
        assert_eq!(details["incomingSelectionEpoch"], serde_json::json!(6));

        // selectionEpoch 回退到 0 或省略同样被拒
        let rollback_0 = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-stale-zero",
            "selectionEpoch": 0,
            "items": []
        });
        assert_eq!(
            commands::action_dispatch(format!("menu.sync:{rollback_0}"), None)
                .await
                .expect_err("selectionEpoch rollback to 0 must fail")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let omitted_epoch = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-stale-omitted",
            "items": []
        });
        assert_eq!(
            commands::action_dispatch(format!("menu.sync:{omitted_epoch}"), None)
                .await
                .expect_err("omitted selectionEpoch after non-zero epoch must fail")
                .code,
            ipc::AppErrorCode::StaleState
        );

        let preserved = get_window_menu_context("menu-sync-win-a").expect("preserved ctx");
        assert_eq!(preserved.repo_id.as_deref(), Some("repo-menu-alpha"));
        assert_eq!(preserved.selection_epoch, Some(7));
        assert_eq!(
            preserved.items.get("working_copy.stage_all"),
            Some(&MenuItemSyncState {
                enabled: true,
                checked: None,
            })
        );

        // 代次前进（8 > 7）切仓成功并清空旧仓菜单缓存
        let advance_8 = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-menu-gamma",
            "selectionEpoch": 8,
            "items": [
                { "id": "repo.refresh", "enabled": true }
            ]
        });
        commands::action_dispatch(
            format!("menu.sync:{advance_8}"),
            Some("repo-menu-gamma".to_string()),
        )
        .await
        .expect("advancing selectionEpoch must succeed");
        let advanced = get_window_menu_context("menu-sync-win-a").expect("advanced ctx");
        assert_eq!(advanced.repo_id.as_deref(), Some("repo-menu-gamma"));
        assert_eq!(advanced.selection_epoch, Some(8));
        assert!(!advanced.items.contains_key("working_copy.stage_all"));
        assert!(advanced.items.contains_key("repo.refresh"));

        // 恢复 win-a 指向 repo-menu-alpha 以兼容后续 Hook 路由断言
        let restore_9 = serde_json::json!({
            "windowLabel": "menu-sync-win-a",
            "repoId": "repo-menu-alpha",
            "selectionEpoch": 9,
            "items": [
                { "id": "working_copy.stage_all", "enabled": true }
            ]
        });
        commands::action_dispatch(
            format!("menu.sync:{restore_9}"),
            Some("repo-menu-alpha".to_string()),
        )
        .await
        .expect("restore win-a repo mapping");
    });

    // 3. Commit Hook 输出事件优先按显式 windowLabel -> 仓库关联窗口 -> 聚焦窗口 -> main 路由
    assert_eq!(
        resolve_commit_hook_target_window(Some("menu-sync-win-b"), "repo-menu-alpha", &windows,)
            .as_deref(),
        Some("menu-sync-win-b")
    );
    assert_eq!(
        resolve_commit_hook_target_window(None, "repo-menu-beta", &windows).as_deref(),
        Some("menu-sync-win-b")
    );
    assert_eq!(
        resolve_commit_hook_target_window(Some("missing-win"), "unknown-repo", &windows).as_deref(),
        Some("menu-sync-win-a")
    );
    let unfocused_with_main = [
        ActionTargetWindow {
            label: "aux".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
    ];
    assert_eq!(
        resolve_commit_hook_target_window(None, "unknown-repo", &unfocused_with_main).as_deref(),
        Some("main")
    );
}

#[test]
fn dispatch_ipc_smoke_validates_stream_on_event_and_m11_validators() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime");

    rt.block_on(async {
        let clone_req = serde_json::json!({
            "remoteUrl": "https://example.com/org/repo.git",
            "targetPath": "/tmp/turret-smoke-clone",
            "branch": "main",
            "authMode": "foregroundInteractive",
            "operationId": "op-clone-smoke"
        });
        let fetch_req = serde_json::json!({
            "repoId": "repo-1",
            "remoteName": "origin",
            "prune": true,
            "authMode": "foregroundInteractive",
            "operationId": "op-fetch-smoke",
            "expectedStateVersion": 1
        });
        let pull_req = serde_json::json!({
            "repoId": "repo-1",
            "remoteName": "origin",
            "branchName": "main",
            "strategy": "rebase",
            "authMode": "foregroundInteractive",
            "operationId": "op-pull-smoke",
            "expectedStateVersion": 1
        });
        let push_req = serde_json::json!({
            "repoId": "repo-1",
            "remoteName": "origin",
            "branchName": "main",
            "setUpstream": true,
            "publish": true,
            "authMode": "foregroundInteractive",
            "operationId": "op-push-smoke",
            "expectedStateVersion": 1
        });

        // 1. 缺失、null、空/空白字符串、空对象与非字符串非对象 onEvent 均必须返回 InvalidInput 且错误信息明确归因于 onEvent 通道校验
        for (cmd, req) in [
            ("repo_clone", &clone_req),
            ("repo_fetch", &fetch_req),
            ("repo_pull", &pull_req),
            ("repo_push", &push_req),
        ] {
            let missing_err =
                dispatch_ipc_smoke(cmd, serde_json::json!({ "request": req }), None)
                    .await
                    .expect_err("missing onEvent must fail");
            assert_eq!(missing_err.code, ipc::AppErrorCode::InvalidInput);
            assert!(
                missing_err.message.contains("onEvent"),
                "{cmd} missing onEvent error must attribute failure to onEvent, got: {}",
                missing_err.message
            );

            for bad_on_event in [
                serde_json::Value::Null,
                serde_json::json!(""),
                serde_json::json!("   \t "),
                serde_json::json!({}),
                serde_json::json!([]),
                serde_json::json!(123),
                serde_json::json!(true),
                serde_json::json!({ "id": null }),
                serde_json::json!({ "channelId": "   " }),
            ] {
                let err = dispatch_ipc_smoke(
                    cmd,
                    serde_json::json!({ "request": req, "onEvent": bad_on_event }),
                    None,
                )
                .await
                .expect_err("invalid onEvent must fail");
                assert_eq!(
                    err.code,
                    ipc::AppErrorCode::InvalidInput,
                    "{cmd} must reject invalid onEvent={bad_on_event:?}"
                );
                assert!(
                    err.message.contains("onEvent"),
                    "{cmd} invalid onEvent={bad_on_event:?} must attribute failure to onEvent, got: {}",
                    err.message
                );
            }

            // 合法 onEvent 必须通过通道校验进入仓库解析层（对未注册 repo-1 返回未注册错误，绝非 onEvent 通道错误）
            if cmd != "repo_clone" {
                for ok_on_event in [
                    serde_json::json!("__CHANNEL__:1"),
                    serde_json::json!({ "id": 1, "channelId": "ch-smoke" }),
                ] {
                    let err = dispatch_ipc_smoke(
                        cmd,
                        serde_json::json!({ "request": req, "onEvent": ok_on_event }),
                        None,
                    )
                    .await
                    .expect_err("sync command on unregistered repo must fail");
                    assert_eq!(
                        err.code,
                        ipc::AppErrorCode::InvalidInput,
                        "{cmd} with valid onEvent={ok_on_event:?} on unregistered repo should fail with InvalidInput"
                    );
                    assert!(
                        !err.message.contains("onEvent")
                            && err.message.contains("not registered or open"),
                        "{cmd} with valid onEvent={ok_on_event:?} must pass onEvent validation and reach repo lookup, got: {}",
                        err.message
                    );
                }
            }
        }

        // 1.5 已接入 11A.3 的 repo_clone 与 11B.4 的 repo_fetch / repo_pull / repo_push 在合法 onEvent 与隔离本地裸远端下真实成功完成（R1-P2-07）
        let clone_tmp = crate::platform::ExclusiveTempDir::new("turret-lib-smoke-clone")
            .expect("create smoke clone temp dir");
        let seed_dir = clone_tmp.path().join("seed");
        let bare_dir = clone_tmp.path().join("origin.git");
        let empty_hooks_dir = clone_tmp.path().join("empty-hooks");
        fs::create_dir_all(&seed_dir).expect("create seed dir");
        fs::create_dir_all(&bare_dir).expect("create bare dir");
        fs::create_dir_all(&empty_hooks_dir).expect("create empty hooks dir");
        let empty_hooks_str = empty_hooks_dir.to_string_lossy().into_owned();
        run_test_git(&bare_dir, &["init", "--bare", "-b", "main"]);
        run_test_git(&seed_dir, &["init", "-b", "main"]);
        run_test_git(&seed_dir, &["config", "--local", "user.name", "Turret Test"]);
        run_test_git(
            &seed_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        run_test_git(&seed_dir, &["config", "--local", "commit.gpgsign", "false"]);
        run_test_git(&seed_dir, &["config", "--local", "tag.gpgsign", "false"]);
        run_test_git(
            &seed_dir,
            &["config", "--local", "core.hooksPath", &empty_hooks_str],
        );
        fs::write(seed_dir.join("README.md"), "smoke clone\n").expect("write README.md");
        run_test_git(&seed_dir, &["add", "README.md"]);
        run_test_git(&seed_dir, &["commit", "-m", "init"]);
        let bare_canonical = fs::canonicalize(&bare_dir).unwrap_or_else(|_| bare_dir.clone());
        let bare_git_path = crate::platform::normalize_os_path(
            &bare_canonical.to_string_lossy(),
            crate::platform::current_platform(),
        )
        .git_path;
        let bare_file_url = if bare_git_path.starts_with('/') {
            format!("file://{bare_git_path}")
        } else {
            format!("file:///{bare_git_path}")
        };
        run_test_git(&seed_dir, &["remote", "add", "origin", &bare_file_url]);
        run_test_git(&seed_dir, &["push", "-u", "origin", "main"]);

        let smoke_data_dir = clone_tmp.path().join("smoke-app-data");
        for (idx, ok_on_event) in [
            serde_json::json!("__CHANNEL__:1"),
            serde_json::json!({ "id": 1, "channelId": "ch-smoke" }),
        ]
        .into_iter()
        .enumerate()
        {
            let target_dir = clone_tmp.path().join(format!("cloned-{idx}"));
            let ok_res = dispatch_ipc_smoke(
                "repo_clone",
                serde_json::json!({
                    "request": {
                        "remoteUrl": bare_file_url,
                        "targetPath": target_dir.to_string_lossy(),
                        "branch": "main",
                        "authMode": "nonInteractive",
                        "operationId": format!("op-clone-smoke-ok-{idx}")
                    },
                    "onEvent": ok_on_event
                }),
                Some(smoke_data_dir.clone()),
            )
            .await
            .expect("repo_clone with valid onEvent and local bare remote must succeed");
            assert_eq!(ok_res["terminalKind"], serde_json::json!("completed"));
            let repo_id = ok_res["repoId"]
                .as_str()
                .expect("completed repo_clone must return repoId")
                .to_string();

            // 在首轮克隆出的隔离仓库上端到端验证 repo_fetch / repo_pull / repo_push 合法 onEvent 真实进入同步并成功返回
            if idx == 0 {
                run_test_git(&target_dir, &["config", "--local", "user.name", "Turret Test"]);
                run_test_git(
                    &target_dir,
                    &["config", "--local", "user.email", "test@turret.local"],
                );
                run_test_git(
                    &target_dir,
                    &["config", "--local", "commit.gpgsign", "false"],
                );
                run_test_git(&target_dir, &["config", "--local", "tag.gpgsign", "false"]);
                run_test_git(
                    &target_dir,
                    &["config", "--local", "core.hooksPath", &empty_hooks_str],
                );

                let snap0 = dispatch_ipc_smoke(
                    "repo_get_snapshot",
                    serde_json::json!({ "repoId": repo_id }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("get snapshot for cloned smoke repo");
                let sv0 = snap0["stateVersion"]
                    .as_u64()
                    .expect("snapshot stateVersion");

                // (a) repo_fetch 携带合法字符串 onEvent 成功执行
                let fetch_ok = dispatch_ipc_smoke(
                    "repo_fetch",
                    serde_json::json!({
                        "request": {
                            "repoId": repo_id,
                            "remoteName": "origin",
                            "prune": false,
                            "authMode": "nonInteractive",
                            "operationId": "op-fetch-smoke-ok",
                            "expectedStateVersion": sv0
                        },
                        "onEvent": "__CHANNEL__:10"
                    }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("repo_fetch with valid string onEvent on registered repo must succeed");
                let sv1 = fetch_ok["snapshot"]["stateVersion"]
                    .as_u64()
                    .expect("fetch snapshot stateVersion");
                assert_eq!(fetch_ok["operationId"], serde_json::json!("op-fetch-smoke-ok"));
                assert_eq!(fetch_ok["refs"]["stateVersion"], serde_json::json!(sv1));

                // (b) 远端新增提交后，repo_pull 携带合法对象 onEvent 成功拉取
                fs::write(seed_dir.join("remote-update.txt"), "from seed\n")
                    .expect("write remote-update.txt");
                run_test_git(&seed_dir, &["add", "remote-update.txt"]);
                run_test_git(&seed_dir, &["commit", "-m", "remote update"]);
                run_test_git(&seed_dir, &["push", "origin", "main"]);

                let pull_ok = dispatch_ipc_smoke(
                    "repo_pull",
                    serde_json::json!({
                        "request": {
                            "repoId": repo_id,
                            "remoteName": "origin",
                            "branchName": "main",
                            "strategy": "merge",
                            "authMode": "nonInteractive",
                            "operationId": "op-pull-smoke-ok",
                            "expectedStateVersion": sv1
                        },
                        "onEvent": { "id": 11, "channelId": "ch-pull-smoke" }
                    }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("repo_pull with valid object onEvent on registered repo must succeed");
                let sv2 = pull_ok["snapshot"]["stateVersion"]
                    .as_u64()
                    .expect("pull snapshot stateVersion");
                assert!(sv2 > sv1);
                assert_eq!(pull_ok["hasConflicts"], serde_json::json!(false));
                assert_eq!(pull_ok["refs"]["stateVersion"], serde_json::json!(sv2));
                assert!(target_dir.join("remote-update.txt").is_file());

                // (c) 本地新增提交并刷新版本后，repo_push 携带合法字符串 onEvent 成功推送
                fs::write(target_dir.join("local-push.txt"), "from clone\n")
                    .expect("write local-push.txt");
                run_test_git(&target_dir, &["add", "local-push.txt"]);
                run_test_git(&target_dir, &["commit", "-m", "local push"]);
                let snap_before_push = dispatch_ipc_smoke(
                    "repo_get_snapshot",
                    serde_json::json!({ "repoId": repo_id }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("refresh snapshot before smoke push");
                let sv3 = snap_before_push["stateVersion"]
                    .as_u64()
                    .expect("pre-push stateVersion");

                let push_ok = dispatch_ipc_smoke(
                    "repo_push",
                    serde_json::json!({
                        "request": {
                            "repoId": repo_id,
                            "remoteName": "origin",
                            "branchName": "main",
                            "setUpstream": false,
                            "publish": false,
                            "authMode": "nonInteractive",
                            "operationId": "op-push-smoke-ok",
                            "expectedStateVersion": sv3
                        },
                        "onEvent": "__CHANNEL__:12"
                    }),
                    Some(smoke_data_dir.clone()),
                )
                .await
                .expect("repo_push with valid string onEvent on registered repo must succeed");
                let sv4 = push_ok["snapshot"]["stateVersion"]
                    .as_u64()
                    .expect("push snapshot stateVersion");
                assert_eq!(push_ok["rejectedNonFastForward"], serde_json::json!(false));
                assert_eq!(push_ok["refs"]["stateVersion"], serde_json::json!(sv4));

                // (d) 确认流式通道实际收到唯一 Completed 终态帧且版本与响应一致
                let isolated_state = resolve_or_create_smoke_app_state(&smoke_data_dir);
                let streamed_frames = Arc::new(StdMutex::new(Vec::<ipc::SyncStreamFrame>::new()));
                let streamed_cb = Arc::clone(&streamed_frames);
                let fetch_stream_resp = commands::repo_fetch_with_sink_in_state(
                    &isolated_state,
                    ipc::FetchRequest {
                        repo_id: repo_id.clone(),
                        remote_name: Some("origin".to_string()),
                        prune: false,
                        auth_mode: ipc::SyncAuthMode::NonInteractive,
                        operation_id: "op-fetch-smoke-stream-frames".to_string(),
                        expected_state_version: sv4,
                    },
                    move |frame| {
                        lock_mutex(&streamed_cb).push(frame);
                    },
                )
                .await
                .expect("repo_fetch_with_sink_in_state must succeed and emit stream frames");
                let captured_frames = lock_mutex(&streamed_frames).clone();
                assert!(
                    matches!(
                        captured_frames.last(),
                        Some(ipc::SyncStreamFrame::Completed { state_version, .. })
                            if *state_version == fetch_stream_resp.snapshot.state_version
                    ),
                    "valid sync stream must terminate with Completed matching snapshot state_version: {captured_frames:?}"
                );
            }

            let closed = dispatch_ipc_smoke(
                "repo_close",
                serde_json::json!({ "repoId": repo_id }),
                Some(smoke_data_dir.clone()),
            )
            .await
            .expect("close cloned repo in isolated smoke state");
            assert_eq!(closed, serde_json::json!(true));
        }

        // 2. publish=true + nonInteractive 通过 dispatch_ipc_smoke 返回 InvalidInput
        let bad_push_err = dispatch_ipc_smoke(
            "repo_push",
            serde_json::json!({
                "request": {
                    "repoId": "repo-1",
                    "remoteName": "origin",
                    "branchName": "feat/new",
                    "setUpstream": true,
                    "publish": true,
                    "authMode": "nonInteractive",
                    "operationId": "op-push-bad",
                    "expectedStateVersion": 1
                },
                "onEvent": "__CHANNEL__:2"
            }),
            None,
        )
        .await
        .expect_err("publish=true + nonInteractive must fail");
        assert_eq!(bad_push_err.code, ipc::AppErrorCode::InvalidInput);

        // 3. repo_checkout_ref 拒绝 BrowseHistory
        let bad_checkout_err = dispatch_ipc_smoke(
            "repo_checkout_ref",
            serde_json::json!({
                "request": {
                    "repoId": "repo-1",
                    "targetRef": "refs/heads/main",
                    "intent": "BrowseHistory",
                    "operationId": "op-co-bad",
                    "expectedStateVersion": 1
                }
            }),
            None,
        )
        .await
        .expect_err("BrowseHistory must be rejected by repo_checkout_ref");
        assert_eq!(bad_checkout_err.code, ipc::AppErrorCode::InvalidInput);

        // 4. repo_get_diff 对缺失 commitOid 的 Commit 请求返回 InvalidInput
        let bad_diff_err = dispatch_ipc_smoke(
            "repo_get_diff",
            serde_json::json!({
                "request": {
                    "repoId": "repo-1",
                    "repoPath": "README.md",
                    "basis": "Commit",
                    "ignoreWhitespace": false,
                    "stateVersion": 1,
                    "indexVersion": 0
                }
            }),
            None,
        )
        .await
        .expect_err("Commit diff without commitOid must fail");
        assert_eq!(bad_diff_err.code, ipc::AppErrorCode::InvalidInput);
    });
}

/// R1-P1-04：原生菜单分发白名单必须放行 11B 交付动作（`view.history`、`window.bookmarks`、`repo.amend_toggle`
/// 以及 `remote.fetch`/`remote.pull`/`remote.push`），将完整信封定向投递到聚焦窗口，同时继续阻断未交付动作
#[test]
fn r1_p1_04_native_menu_whitelist_dispatches_11b_actions_to_focused_window() {
    struct MenuContextCleanup(&'static str);
    impl Drop for MenuContextCleanup {
        fn drop(&mut self) {
            clear_window_menu_context(Some(self.0));
        }
    }
    let win_label = "win-r1-p1-04-focus";
    let _cleanup = MenuContextCleanup(win_label);

    let sync_payload = serde_json::json!({
        "windowLabel": win_label,
        "repoId": "repo-r1-p1-04",
        "selectionEpoch": 11,
        "items": [
            { "id": "view.history", "enabled": true, "checked": false },
            { "id": "window.bookmarks", "enabled": true },
            { "id": "repo.amend_toggle", "enabled": true, "checked": false },
            { "id": "branch.new", "enabled": true },
            { "id": "branch.checkout", "enabled": true },
            { "id": "remote.fetch", "enabled": true },
            { "id": "remote.pull", "enabled": true },
            { "id": "remote.push", "enabled": true }
        ]
    });
    sync_window_menu_context_json(&sync_payload.to_string(), Some("repo-r1-p1-04"))
        .expect("sync menu context for r1-p1-04");

    // 双端原生菜单中 window.bookmarks 默认启用（无需打开仓库即可点击）
    for target in [
        crate::platform::PlatformTarget::MacOs,
        crate::platform::PlatformTarget::Windows,
    ] {
        let spec = build_native_menu_spec(target);
        let window_group = spec
            .groups
            .iter()
            .find(|g| g.title == "Window")
            .expect("Window menu group");
        let bookmarks_entry = window_group
            .entries
            .iter()
            .find(|e| e.id.as_deref() == Some("window.bookmarks"))
            .expect("window.bookmarks menu entry");
        assert!(
            bookmarks_entry.enabled,
            "window.bookmarks must be enabled by default for {target:?}"
        );
    }

    let targets = [
        ActionTargetWindow {
            label: "main".to_string(),
            focused: false,
        },
        ActionTargetWindow {
            label: win_label.to_string(),
            focused: true,
        },
    ];

    for action_id in [
        "view.history",
        "window.bookmarks",
        "repo.amend_toggle",
        "branch.new",
        "branch.checkout",
        "remote.fetch",
        "remote.pull",
        "remote.push",
    ] {
        assert!(
            is_dispatchable_native_menu_action(action_id),
            "native menu whitelist must allow '{action_id}'"
        );
        let mut emitted = Vec::new();
        let delivery = handle_native_menu_event_to_targets(action_id, &targets, |label, env| {
            emitted.push((label.to_string(), env.clone()));
            Ok(())
        })
        .expect("native menu event dispatch must not error")
        .unwrap_or_else(|| panic!("whitelisted action '{action_id}' must produce delivery"));
        assert_eq!(delivery.target_window_label.as_deref(), Some(win_label));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].0, win_label);
        assert_eq!(emitted[0].1.event_name, ACTION_DISPATCH_EVENT);
        assert_eq!(emitted[0].1.payload.action_id, action_id);
        assert_eq!(
            emitted[0].1.payload.repo_id.as_deref(),
            Some("repo-r1-p1-04")
        );
        assert_eq!(emitted[0].1.payload.selection_epoch, Some(11));
    }

    // 未交付波次动作仍必须被白名单拦下，不发出任何事件（11C 已交付 branch.new / branch.checkout，保留 view.stashes / remote.manage 拦截）
    for blocked_action in ["view.stashes", "remote.manage"] {
        assert!(!is_dispatchable_native_menu_action(blocked_action));
        let mut emitted = Vec::new();
        let skipped =
            handle_native_menu_event_to_targets(blocked_action, &targets, |label, env| {
                emitted.push((label.to_string(), env.clone()));
                Ok(())
            })
            .expect("blocked action must cleanly skip");
        assert!(skipped.is_none());
        assert!(emitted.is_empty());
    }
}

/// R1-P1-07：在多线程同步屏障精确交错下，活跃操作注册与取消裁定必须完全原子，
/// 绝不允许出现“取消返回 RecordedPreCancel 的同时活跃操作仍以未取消令牌注册成功”的竞态窗口
#[test]
fn r1_p1_07_cancel_and_register_atomic_arbitration_under_barrier_contention() {
    let base_nonce = uuid::Uuid::new_v4().simple().to_string();
    for round in 0..64usize {
        let op_id = format!("op-r1-p1-07-barrier-{base_nonce}-{round}");
        let repo_id = format!("repo-r1-p1-07-{round}");
        let barrier = Arc::new(std::sync::Barrier::new(2));

        let b_reg = Arc::clone(&barrier);
        let op_reg = op_id.clone();
        let repo_reg = repo_id.clone();
        let is_sync_round = round % 2 == 1;
        let reg_thread = std::thread::spawn(move || {
            b_reg.wait();
            if is_sync_round {
                register_active_sync_operation_token_for_session(&op_reg, &repo_reg, Some(1))
            } else {
                register_active_operation_token_for_session(&op_reg, &repo_reg, Some(1))
            }
        });

        let b_cancel = Arc::clone(&barrier);
        let op_cancel = op_id.clone();
        let repo_cancel = repo_id.clone();
        let cancel_thread = std::thread::spawn(move || {
            b_cancel.wait();
            cancel_repo_operation(&op_cancel, Some(&repo_cancel))
        });

        let (token, registered) = reg_thread
            .join()
            .expect("join register thread")
            .expect("register_active_operation_token_for_session must succeed");
        let cancel_status = cancel_thread
            .join()
            .expect("join cancel thread")
            .expect("cancel_repo_operation must succeed");

        if registered {
            finish_active_operation(&op_id);
        }

        // 无论哪条线程先抢到临界区锁，两个合法交错结果都必须保证：
        // 1) token.is_cancelled() == true（绝不遗漏取消正在执行的写操作）；
        // 2) 当 cancel 返回 RecordedPreCancel 时，register 必定消费了该提前取消（registered == false）；
        // 3) 当 register 抢先登记（registered == true）时，cancel 必定命中活跃操作返回 CancelledActive；
        // 4) 结束时该 op_id 绝不残留在 pre_cancelled 表中污染未来同 ID 操作。
        assert!(
            token.is_cancelled(),
            "round {round}: concurrent register/cancel must always cancel token (registered={registered}, status={cancel_status:?})"
        );
        match cancel_status {
            OperationCancelStatus::RecordedPreCancel => {
                assert!(
                    !registered,
                    "round {round}: RecordedPreCancel must NEVER coexist with active registration (R1-P1-07 race)"
                );
            }
            OperationCancelStatus::CancelledActive => {
                assert!(
                    registered,
                    "round {round}: CancelledActive must correspond to active registration"
                );
            }
            other => panic!("round {round}: unexpected cancel status {other:?}"),
        }

        let still_pre_cancelled =
            lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&op_id);
        assert!(
            !still_pre_cancelled,
            "round {round}: op_id '{op_id}' must not leak in pre_cancelled_set"
        );
    }
}

/// R1-P1-11：快速关闭并重开同一仓库时，旧会话的延迟回收绝不可取消新会话的活跃操作/AI 会话，
/// 旧会话结束后的 Watcher 通知也绝不可污染新会话的 Watcher
#[test]
fn r1_p1_11_delayed_old_session_cleanup_never_cancels_reopened_session_or_pollutes_watcher() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-r1-p1-11-session-isolation")
        .expect("create temp dir");
    let repo_dir = tmp.path().join("repo");
    let app_data_dir = tmp.path().join("app-data");
    fs::create_dir_all(&repo_dir).expect("create repo dir");
    run_test_git(&repo_dir, &["init", "-b", "main"]);
    run_test_git(
        &repo_dir,
        &["config", "--local", "user.name", "Turret Test"],
    );
    run_test_git(
        &repo_dir,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    fs::write(repo_dir.join("README.md"), "session isolation\n").expect("write README.md");
    run_test_git(&repo_dir, &["add", "README.md"]);
    run_test_git(&repo_dir, &["commit", "-m", "init"]);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread runtime");

    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);

        // 1. 打开会话 1 并捕获不可变会话令牌与句柄
        let snap_1 = state.open_repo(&repo_dir).await.expect("open session 1");
        let repo_id = snap_1.repo_id.clone();
        let handle_1 = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get handle 1");
        let token_1 = handle_1.session_token();
        let gen_1 = token_1.session_generation();

        let op_old_id = format!("op-r1-p1-11-old-{}", uuid::Uuid::new_v4().simple());
        let (op_old_token, op_old_reg) =
            register_active_operation_token_for_session(&op_old_id, &repo_id, Some(gen_1))
                .expect("register old session operation");
        assert!(op_old_reg);

        // 2. 原子摘除会话 1，但故意延后执行 finalize_closed_repo_session(&closed_1) 模拟延迟回收
        let closed_1 = state
            .repo_manager
            .close_repo_session(&repo_id)
            .expect("detach session 1");
        assert_eq!(closed_1.session_generation, gen_1);
        assert!(token_1.is_closed());

        // 3. 立即重开同一路径仓库得到会话 2（同 repo_id，更高 session_generation）与新 Watcher
        let snap_2 = state.open_repo(&repo_dir).await.expect("reopen session 2");
        assert_eq!(snap_2.repo_id, repo_id);
        let handle_2 = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("get handle 2");
        let token_2 = handle_2.session_token();
        let gen_2 = token_2.session_generation();
        assert!(gen_2 > gen_1);
        assert!(token_2.is_active());

        let watcher_2 = state
            .watcher_registry
            .get_watcher(&repo_id)
            .expect("watcher for reopened session 2");
        assert_eq!(watcher_2.session_generation(), gen_2);
        assert!(watcher_2.is_running());

        // 在新会话 2 注册活跃写操作与活跃 AI 生成（绑定 gen_2）
        let op_new_id = format!("op-r1-p1-11-new-{}", uuid::Uuid::new_v4().simple());
        let (op_new_token, op_new_reg) =
            register_active_operation_token_for_session(&op_new_id, &repo_id, Some(gen_2))
                .expect("register new session operation");
        assert!(op_new_reg);

        let ai_new_id = format!("ai-r1-p1-11-new-{}", uuid::Uuid::new_v4().simple());
        let (ai_new_handle, ai_new_ctx_cancel) =
            register_ai_session_or_consume_pre_cancel_for_session(
                &ai_new_id,
                &repo_id,
                Some(gen_2),
                None,
            )
            .expect("register new session AI")
            .expect("new session AI must be active");

        // 4. 延迟执行旧会话 1 的回收，以及旧会话 1 同步完成后的 Watcher 通知
        let raw_events_before = watcher_2.metrics().raw_events_received;
        finalize_closed_repo_session(&closed_1).await;
        commands::notify_watcher_after_sync(&state, &handle_1, &token_1);

        // 断言：旧会话操作被准确取消；新会话操作、AI 与新 Watcher 均完好且未被污染
        assert!(
            op_old_token.is_cancelled(),
            "old session delayed cleanup must cancel old session operation"
        );
        assert!(
            !op_new_token.is_cancelled(),
            "old session delayed cleanup must NEVER cancel reopened session operation"
        );
        assert!(
            !ai_new_handle.is_cancelled() && !ai_new_ctx_cancel.is_cancelled(),
            "old session delayed cleanup must NEVER cancel reopened session AI generation"
        );
        assert!(
            watcher_2.is_running(),
            "old session delayed cleanup must NEVER stop reopened session watcher"
        );
        assert_eq!(
            watcher_2.metrics().raw_events_received,
            raw_events_before,
            "stale session notify_watcher_after_sync must NEVER pollute reopened session watcher"
        );

        // 清理测试注册项与会话 2
        finish_active_operation(&op_old_id);
        finish_active_operation(&op_new_id);
        finish_ai_session(&ai_new_id);
        assert!(state.close_repo(&repo_id).await.expect("close session 2"));
    });
}

/// R1-P1-08：同步操作在 `cli_writer` 进入终态或收尾阶段后，即使 `lib.rs` 活跃表守卫尚未摘除，
/// 公共 `cancel_repo_operation` 也绝不可再误报 `CancelledActive` 或触发令牌取消（必须返回 `AlreadyFinished`）；
/// 同时普通本地写操作不被历史同步终态记录误伤
#[test]
fn r1_p1_08_cancel_repo_operation_rejects_sync_terminal_without_affecting_local_writes() {
    let tmp = crate::platform::ExclusiveTempDir::new("turret-lib-r1-p1-08-sync-cancel")
        .expect("create temp dir");
    let seed_dir = tmp.path().join("seed");
    let bare_dir = tmp.path().join("origin.git");
    let work_dir = tmp.path().join("work");
    let app_data_dir = tmp.path().join("app-data");
    fs::create_dir_all(&seed_dir).expect("create seed dir");
    fs::create_dir_all(&bare_dir).expect("create bare dir");

    run_test_git(&bare_dir, &["init", "--bare", "-b", "main"]);
    run_test_git(&seed_dir, &["init", "-b", "main"]);
    run_test_git(
        &seed_dir,
        &["config", "--local", "user.name", "Turret Test"],
    );
    run_test_git(
        &seed_dir,
        &["config", "--local", "user.email", "test@turret.local"],
    );
    fs::write(seed_dir.join("README.md"), "r1-p1-08\n").expect("write README.md");
    run_test_git(&seed_dir, &["add", "README.md"]);
    run_test_git(&seed_dir, &["commit", "-m", "init"]);

    let bare_canonical = fs::canonicalize(&bare_dir).unwrap_or_else(|_| bare_dir.clone());
    let bare_git_path = crate::platform::normalize_os_path(
        &bare_canonical.to_string_lossy(),
        crate::platform::current_platform(),
    )
    .git_path;
    let bare_file_url = if bare_git_path.starts_with('/') {
        format!("file://{bare_git_path}")
    } else {
        format!("file:///{bare_git_path}")
    };
    run_test_git(&seed_dir, &["remote", "add", "origin", &bare_file_url]);
    run_test_git(&seed_dir, &["push", "-u", "origin", "main"]);
    run_test_git(
        tmp.path(),
        &["clone", &bare_file_url, &work_dir.to_string_lossy()],
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread runtime");

    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        let snap = state.open_repo(&work_dir).await.expect("open work repo");
        let repo_id = snap.repo_id.clone();
        let op_id = format!("op-r1-p1-08-sync-{}", uuid::Uuid::new_v4().simple());

        let resp = commands::repo_fetch_with_sink_in_state(
            &state,
            ipc::FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: op_id.clone(),
                expected_state_version: snap.state_version,
            },
            |_frame| {},
        )
        .await
        .expect("real fetch must succeed");
        assert!(resp.snapshot.state_version > snap.state_version);

        // 1. 同步已结束后调用公共取消入口必须返回 AlreadyFinished 且不污染 pre_cancelled_set
        let post_status = cancel_repo_operation(&op_id, Some(&repo_id))
            .expect("post-terminal cancel must succeed idempotently");
        assert_eq!(post_status, OperationCancelStatus::AlreadyFinished);
        assert!(!lock_mutex(shared_active_operation_registry())
            .has_pre_cancel_for_op(&op_id));

        // 2. 模拟 cli_writer 已达终态/收尾而 lib.rs 外层守卫尚未退出临界区的窗口：
        //    同步条目（is_sync=true）在 lib.rs 仍活跃时，cancel_repo_operation 必须返回 AlreadyFinished 且不触发 token.cancel()
        let (sync_tok, sync_reg) =
            register_active_sync_operation_token_for_session(&op_id, &repo_id, Some(1))
                .expect("register sync entry");
        assert!(sync_reg);
        let racing_status = cancel_repo_operation(&op_id, Some(&repo_id))
            .expect("cancel during finalizing/post-terminal window must succeed");
        assert_eq!(racing_status, OperationCancelStatus::AlreadyFinished);
        assert!(
            !sync_tok.is_cancelled(),
            "cancel_repo_operation must not cancel sync token once cli_writer entered finalizing/terminal"
        );
        finish_active_operation(&op_id);

        // 3. 普通本地写操作（is_sync=false）不被 cli_writer 历史终态记录误伤
        let (local_tok, local_reg) =
            register_active_operation_token_for_session(&op_id, &repo_id, Some(1))
                .expect("register local write entry");
        assert!(local_reg);
        let local_status = cancel_repo_operation(&op_id, Some(&repo_id))
            .expect("cancel active local write must succeed");
        assert_eq!(local_status, OperationCancelStatus::CancelledActive);
        assert!(local_tok.is_cancelled());
        finish_active_operation(&op_id);

        assert!(state.close_repo(&repo_id).await.expect("close repo"));
    });
}

/// C-R1-P1-06：验证原生菜单放行 `branch.new` 与 `branch.checkout`，并严格服从 `menu.sync` 启用/禁用态
#[test]
fn c_r1_p1_06_native_menu_branch_actions_respect_menu_sync_enable_and_disable() {
    let win_label = "win-c-r1-p1-06";
    clear_window_menu_context(Some(win_label));

    let targets = [ActionTargetWindow {
        label: win_label.to_string(),
        focused: true,
    }];

    // 1. 当 menu.sync 将 branch.new / branch.checkout 标记为禁用（例如忙碌或无仓）时，绝不派发事件
    let disabled_payload = serde_json::json!({
        "windowLabel": win_label,
        "repoId": "repo-c-r1-p1-06",
        "selectionEpoch": 1,
        "items": [
            { "id": "branch.new", "enabled": false },
            { "id": "branch.checkout", "enabled": false }
        ]
    });
    sync_window_menu_context_json(&disabled_payload.to_string(), Some("repo-c-r1-p1-06"))
        .expect("sync disabled branch menu items");

    for action_id in ["branch.new", "branch.checkout"] {
        assert!(is_dispatchable_native_menu_action(action_id));
        let mut emitted = Vec::new();
        let skipped = handle_native_menu_event_to_targets(action_id, &targets, |label, env| {
            emitted.push((label.to_string(), env.clone()));
            Ok(())
        })
        .expect("disabled menu item must cleanly skip");
        assert!(skipped.is_none());
        assert!(emitted.is_empty());
    }

    // 2. 当 menu.sync 将二者同步为启用后，原生菜单准确向聚焦窗口派发对应动作与代次
    let enabled_payload = serde_json::json!({
        "windowLabel": win_label,
        "repoId": "repo-c-r1-p1-06",
        "selectionEpoch": 2,
        "items": [
            { "id": "branch.new", "enabled": true },
            { "id": "branch.checkout", "enabled": true }
        ]
    });
    sync_window_menu_context_json(&enabled_payload.to_string(), Some("repo-c-r1-p1-06"))
        .expect("sync enabled branch menu items");

    for action_id in ["branch.new", "branch.checkout"] {
        let mut emitted = Vec::new();
        let delivery = handle_native_menu_event_to_targets(action_id, &targets, |label, env| {
            emitted.push((label.to_string(), env.clone()));
            Ok(())
        })
        .expect("enabled menu item dispatch must succeed")
        .expect("enabled branch menu action must produce delivery");
        assert_eq!(delivery.target_window_label.as_deref(), Some(win_label));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].1.payload.action_id, action_id);
        assert_eq!(emitted[0].1.payload.selection_epoch, Some(2));
    }

    clear_window_menu_context(Some(win_label));
}

/// C-R1-P1-08：提前取消记录绑定 `(repo_id, session_generation)`，跨仓或跨会话绝不误消费、不误取消活跃操作
#[test]
fn c_r1_p1_08_pre_cancel_records_isolate_by_repo_and_session_generation() {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let shared_op_id = format!("op-cr1-p108-{nonce}");
    let repo_a = format!("repo-a-{nonce}");
    let repo_b = format!("repo-b-{nonce}");

    // 1. 对 (repo_a, gen=1) 记录提前取消
    let status_a = cancel_repo_operation_for_session(&shared_op_id, Some(&repo_a), Some(1))
        .expect("record pre-cancel for repo_a gen 1");
    assert_eq!(status_a, OperationCancelStatus::RecordedPreCancel);

    // 2. repo_b 以相同 operation_id 注册活跃操作：绝不可误消费 repo_a 的提前取消记录
    let (tok_b, reg_b) =
        register_active_operation_token_for_session(&shared_op_id, &repo_b, Some(1))
            .expect("repo_b must register cleanly");
    assert!(reg_b);
    assert!(
        !tok_b.is_cancelled(),
        "repo_b MUST NOT consume repo_a's pre-cancel record"
    );

    // 对 repo_a 发起取消绝不能误取消 repo_b 的活跃操作
    let cross_err = cancel_repo_operation_for_session(&shared_op_id, Some(&repo_a), Some(1))
        .expect_err("cross-repo cancel against active repo_b op must fail");
    assert_eq!(cross_err.code, ipc::AppErrorCode::InvalidInput);
    assert!(!tok_b.is_cancelled());

    // 对同仓 repo_b 但不同会话代次 gen=2 发起取消同样必须拒绝
    let cross_gen_err = cancel_repo_operation_for_session(&shared_op_id, Some(&repo_b), Some(2))
        .expect_err("mismatched session generation cancel must fail");
    assert_eq!(cross_gen_err.code, ipc::AppErrorCode::InvalidInput);
    assert!(!tok_b.is_cancelled());
    finish_active_operation(&shared_op_id);

    // 3. repo_a 的新会话代次 gen=2 注册相同 operation_id：绝不可误消费 gen=1 的提前取消记录
    let (tok_a2, reg_a2) =
        register_active_operation_token_for_session(&shared_op_id, &repo_a, Some(2))
            .expect("repo_a gen 2 must register cleanly");
    assert!(reg_a2);
    assert!(
        !tok_a2.is_cancelled(),
        "repo_a gen 2 MUST NOT consume repo_a gen 1's pre-cancel record"
    );
    finish_active_operation(&shared_op_id);

    // 4. repo_a 的原会话代次 gen=1 最终注册时，准确消费其自身提前取消记录并立即取消
    let (tok_a1, reg_a1) =
        register_active_operation_token_for_session(&shared_op_id, &repo_a, Some(1))
            .expect("repo_a gen 1 must consume its own pre-cancel");
    assert!(!reg_a1);
    assert!(tok_a1.is_cancelled());
    assert!(!lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&shared_op_id));

    // 5. 会话关闭时 `cancel_operations_for_repo_session` 会自动清理该会话遗留的提前取消记录
    let cleanup_op = format!("op-cr1-p108-cleanup-{nonce}");
    assert_eq!(
        cancel_repo_operation_for_session(&cleanup_op, Some(&repo_a), Some(7))
            .expect("record pre-cancel for cleanup test"),
        OperationCancelStatus::RecordedPreCancel
    );
    assert!(lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&cleanup_op));
    let _ = cancel_operations_for_repo_session(&repo_a, 7);
    assert!(!lock_mutex(shared_active_operation_registry()).has_pre_cancel_for_op(&cleanup_op));
}

/// D-R1-P1-08：双端原生菜单必须默认启用 `file.clone_repo`（macOS Cmd+Shift+N / Windows Ctrl+Shift+N）并放行定向单次分发
#[test]
fn d_r1_p1_08_native_menu_enables_and_dispatches_file_clone_repo() {
    for (target, expected_accel) in [
        (crate::platform::PlatformTarget::MacOs, "Cmd+Shift+N"),
        (crate::platform::PlatformTarget::Windows, "Ctrl+Shift+N"),
    ] {
        let spec = build_native_menu_spec(target);
        let file_group = spec
            .groups
            .iter()
            .find(|g| g.title == "File")
            .expect("File menu group");
        let clone_entry = file_group
            .entries
            .iter()
            .find(|e| e.id.as_deref() == Some("file.clone_repo"))
            .expect("file.clone_repo entry");
        assert!(
            clone_entry.enabled,
            "file.clone_repo must be enabled for {target:?}"
        );
        assert_eq!(clone_entry.accelerator.as_deref(), Some(expected_accel));
    }

    assert!(is_dispatchable_native_menu_action("file.clone_repo"));
    let win_label = "win-d-r1-p1-08";
    clear_window_menu_context(Some(win_label));
    let targets = [ActionTargetWindow {
        label: win_label.to_string(),
        focused: true,
    }];
    let mut emitted = Vec::new();
    let delivery = handle_native_menu_event_to_targets("file.clone_repo", &targets, |l, e| {
        emitted.push((l.to_string(), e.clone()));
        Ok(())
    })
    .expect("dispatch file.clone_repo")
    .expect("file.clone_repo must produce single delivery");
    assert_eq!(delivery.target_window_label.as_deref(), Some(win_label));
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].1.payload.action_id, "file.clone_repo");
    clear_window_menu_context(Some(win_label));
}

/// D-R1-P1-07：窗口销毁时自动回收并取消归属该窗口的在途 Clone 操作（即使该窗口尚未绑定任何仓库）
#[test]
fn d_r1_p1_07_window_destroy_cancels_owned_clone_operation() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build runtime for window destroy clone recovery test");
    rt.block_on(async {
        let data_dir = crate::platform::ExclusiveTempDir::new("turret-d-r1-p1-07")
            .expect("create isolated app data dir");
        let state = AppState::with_data_dir(data_dir.path());
        let win_label = "win-clone-destroy-owner";
        let op_id = format!("op-win-destroy-{}", uuid::Uuid::new_v4().simple());

        let _guard = WindowCloneOperationGuard::register(Some(win_label), &op_id)
            .expect("register window-owned clone op");

        // 模拟窗口不可撤销销毁：释放窗口资源必须取出并取消归属该窗口的 Clone（记录提前取消标记）
        let closed = release_window_resources(&state, win_label).await;
        assert!(closed.is_none());

        // 若随后同 operation_id 启动克隆，因销毁阶段已发出取消记录，必须立即以 Cancelled 结束且零目录残留
        let target_dir = data_dir.path().join("should-not-exist-clone");
        let resp = commands::repo_clone_with_sink_for_window_in_state(
            &state,
            Some(win_label),
            ipc::CloneRepoRequest {
                remote_url: "file:///nonexistent/source.git".to_string(),
                target_path: target_dir.to_string_lossy().into_owned(),
                branch: None,
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: op_id.clone(),
            },
            |_frame| {},
        )
        .await
        .expect("pre-cancelled clone after window destroy returns Cancelled");
        assert_eq!(resp.terminal_kind, ipc::CloneTerminalKind::Cancelled);
        assert!(!target_dir.exists());
    });
}

/// D-R2-P1-05 & I-R1-P1-01 & I-R1-P2-01：从脱离 Tokio 运行时上下文的普通 `std::thread` 触发 Clone 断连取消派发绝不 panic，
/// 全程注入隔离 Git 环境并通过确定性 `oneshot` 屏障确认提前取消完成（零固定睡眠）
#[test]
fn d_r2_p1_05_clone_disconnect_cancel_from_plain_std_thread_never_panics_and_cancels_clone() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread runtime for disconnect cancel test");
    rt.block_on(async {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-d-r2-p1-05")
            .expect("create isolated temp dir");
        let app_data_dir = tmp.path().join("app-data");
        let home_dir = tmp.path().join("iso-home");
        let xdg_dir = tmp.path().join("iso-xdg");
        let global_cfg = tmp.path().join("global.gitconfig");
        let sys_cfg = tmp.path().join("system.gitconfig");
        std::fs::create_dir_all(&app_data_dir).expect("create app_data_dir");
        std::fs::create_dir_all(&home_dir).expect("create home_dir");
        std::fs::create_dir_all(&xdg_dir).expect("create xdg_dir");
        std::fs::write(&global_cfg, b"").expect("write global cfg");
        std::fs::write(&sys_cfg, b"").expect("write sys cfg");

        let state = AppState::with_data_dir(&app_data_dir);
        state.set_git_env_overrides(vec![
            (
                std::ffi::OsString::from("HOME"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("USERPROFILE"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_SYSTEM"),
                sys_cfg.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_NOSYSTEM"),
                std::ffi::OsString::from("1"),
            ),
        ]);
        let rt_handle = tokio::runtime::Handle::current();

        // 1. 携带捕获到的 Tokio Handle 在无 Tokio 上下文的裸 std::thread 中触发断连取消（oneshot 确定性屏障）
        let op_id_with_handle = format!("op-disconnect-handle-{}", uuid::Uuid::new_v4().simple());
        let op_clone_1 = op_id_with_handle.clone();
        let handle_for_thread = rt_handle.clone();
        let (ack_tx_1, ack_rx_1) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            assert!(
                tokio::runtime::Handle::try_current().is_err(),
                "plain std::thread must not have an ambient Tokio runtime context"
            );
            commands::dispatch_clone_disconnect_cancel_with_ack(
                Some(&handle_for_thread),
                op_clone_1,
                Some(ack_tx_1),
            );
        })
        .join()
        .expect("plain std::thread disconnect cancel with handle must not panic");

        tokio::time::timeout(std::time::Duration::from_secs(5), ack_rx_1)
            .await
            .expect("timed out waiting for handle-dispatched disconnect cancel ack")
            .expect("ack channel closed");
        let target_1 = tmp.path().join("cancelled-by-handle");
        let resp_1 = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: "file:///nonexistent/d-r2-p1-05-a.git".to_string(),
                target_path: target_1.to_string_lossy().into_owned(),
                branch: None,
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: op_id_with_handle,
            },
            |_frame| {},
        )
        .await
        .expect("pre-cancelled clone via handle dispatch must return Cancelled");
        assert_eq!(resp_1.terminal_kind, ipc::CloneTerminalKind::Cancelled);
        assert!(!target_1.exists());

        // 2. 兜底分支（无 Tokio Handle）同样在裸 std::thread 中安全运行且零 panic（oneshot 确定性屏障）
        let op_id_fallback = format!("op-disconnect-fallback-{}", uuid::Uuid::new_v4().simple());
        let op_clone_2 = op_id_fallback.clone();
        let (ack_tx_2, ack_rx_2) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            assert!(tokio::runtime::Handle::try_current().is_err());
            commands::dispatch_clone_disconnect_cancel_with_ack(None, op_clone_2, Some(ack_tx_2));
        })
        .join()
        .expect("plain std::thread disconnect cancel fallback must not panic");

        tokio::time::timeout(std::time::Duration::from_secs(5), ack_rx_2)
            .await
            .expect("timed out waiting for fallback disconnect cancel ack")
            .expect("ack channel closed");
        let target_2 = tmp.path().join("cancelled-by-fallback");
        let resp_2 = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: "file:///nonexistent/d-r2-p1-05-b.git".to_string(),
                target_path: target_2.to_string_lossy().into_owned(),
                branch: None,
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: op_id_fallback,
            },
            |_frame| {},
        )
        .await
        .expect("pre-cancelled clone via fallback thread must return Cancelled");
        assert_eq!(resp_2.terminal_kind, ipc::CloneTerminalKind::Cancelled);
        assert!(!target_2.exists());
    });
}

/// D-R2-P1-06 & I-R1-P1-04 & I-R1-P1-05 & I-R1-P1-06 & I-R1-P1-13：
/// 全平台无条件验证同路径物理目录替换（路径派生 repoId 相同但底层物理目录 FileIdentity 变化）在原生开窗前被后端交付上下文以 StaleState 拦截、
/// 纯净 requestId（不编入预期 repoId）生效、原会话与 watcher 按精确代次完整回收、bookmarks.json 零额外变更，且关闭重开新代次不受旧交付记录影响
#[test]
fn d_r2_p1_06_clone_delivery_repo_id_mismatch_blocks_before_native_window_side_effects() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread runtime for clone delivery drift guard test");
    rt.block_on(async {
        let tmp = crate::platform::ExclusiveTempDir::new("turret-d-r2-p1-06")
            .expect("create isolated temp dir");
        let app_data_dir = tmp.path().join("app-data");
        let home_dir = tmp.path().join("home");
        let xdg_dir = tmp.path().join("xdg");
        let global_cfg = tmp.path().join("global.gitconfig");
        let sys_cfg = tmp.path().join("system.gitconfig");
        std::fs::create_dir_all(&app_data_dir).expect("create app_data_dir");
        std::fs::create_dir_all(&home_dir).expect("create home_dir");
        std::fs::create_dir_all(&xdg_dir).expect("create xdg_dir");
        std::fs::write(
            &global_cfg,
            b"[user]\n\tname = Clone Guard\n\temail = clone-guard@turret.local\n",
        )
        .expect("write global cfg");
        std::fs::write(&sys_cfg, b"").expect("write sys cfg");

        let iso_envs = vec![
            (
                std::ffi::OsString::from("HOME"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("USERPROFILE"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_SYSTEM"),
                sys_cfg.as_os_str().to_os_string(),
            ),
            (
                std::ffi::OsString::from("GIT_CONFIG_NOSYSTEM"),
                std::ffi::OsString::from("1"),
            ),
        ];

        let run_git = |cwd: &Path, args: &[&str]| {
            let git_bin = crate::env_fix::EnvFixState::new().resolve_git_program(None);
            let template_spec = crate::platform::build_git_command_spec(
                crate::platform::current_platform(),
                Some(&git_bin),
                &[],
                None,
                crate::platform::AuthMode::BackgroundNonInteractive,
                crate::platform::PathResolutionMode::BuiltinFastPaths,
            );
            let os_spec = crate::platform::OsCommandSpec {
                program: std::ffi::OsString::from(git_bin),
                args: args.iter().map(std::ffi::OsString::from).collect(),
                cwd: Some(cwd.to_path_buf()),
                policy: template_spec.policy,
            };
            let mut cmd = crate::platform::build_std_command_os(&os_spec);
            cmd.env("GIT_TERMINAL_PROMPT", "0")
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .env("GIT_AUTHOR_DATE", "1720000000 +0000")
                .env("GIT_COMMITTER_DATE", "1720000000 +0000");
            for (k, v) in &iso_envs {
                cmd.env(k, v);
            }
            let out = cmd.output().expect("run isolated git setup");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };

        // 构造源仓与另一个独立的替代仓
        let src_repo = tmp.path().join("source-repo");
        let impostor_repo = tmp.path().join("impostor-repo");
        std::fs::create_dir_all(&src_repo).expect("create src_repo");
        std::fs::create_dir_all(&impostor_repo).expect("create impostor_repo");
        for (dir, content) in [
            (&src_repo, b"source\n".as_slice()),
            (&impostor_repo, b"impostor\n".as_slice()),
        ] {
            run_git(dir, &["init", "--template=", "-b", "main"]);
            std::fs::write(dir.join("README.md"), content).expect("write README.md");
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

        let state = AppState::with_data_dir(&app_data_dir);
        state.set_git_env_overrides(iso_envs.clone());

        // 场景 A（I-R2-P1-09 恢复异 repoId 漂移验收）：Clone 交付目录移走并替换为指向另一独立仓的符号链接/Windows 目录联接，
        // 规范 gitdir 变为 impostor_repo（actual_repo_id != delivered_repo_id），使用纯净 requestId 拦截且零建窗/零错仓句柄/零错仓绑定/零错仓 recent/原会话回收
        let diff_id_target = tmp.path().join("cloned-diff-id-target");
        let diff_clone = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: src_repo.to_string_lossy().into_owned(),
                target_path: diff_id_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: format!("op-p1-09-diff-id-{}", uuid::Uuid::new_v4().simple()),
            },
            |_frame| {},
        )
        .await
        .expect("clone source repo for diff-id drift");
        assert_eq!(diff_clone.terminal_kind, ipc::CloneTerminalKind::Completed);
        let diff_delivered_repo_id = diff_clone.repo_id.expect("diff delivered repo_id");
        let diff_delivered_wt = diff_clone.worktree_path.expect("diff delivered worktree_path");
        let diff_moved_aside = tmp.path().join("cloned-diff-id-moved-aside");
        std::fs::rename(&diff_id_target, &diff_moved_aside).expect("move diff_id_target aside");
        if crate::platform::current_platform() == crate::platform::PlatformTarget::Windows {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&diff_id_target)
                .arg(&impostor_repo)
                .status()
                .expect("mklink /J impostor repo to diff_id_target");
            assert!(status.success(), "Windows mklink /J must succeed");
        } else {
            let status = std::process::Command::new("/bin/ln")
                .arg("-s")
                .arg(&impostor_repo)
                .arg(&diff_id_target)
                .status()
                .expect("symlink impostor repo to diff_id_target");
            assert!(status.success(), "POSIX ln -s must succeed");
        }
        let diff_impostor_canonical_git =
            std::fs::canonicalize(diff_id_target.join(".git")).expect("canon impostor .git");
        let diff_impostor_repo_id =
            crate::repo_manager::derive_repo_id(&diff_impostor_canonical_git);
        assert_ne!(
            diff_impostor_repo_id, diff_delivered_repo_id,
            "symlink/junction to independent impostor_repo must yield a different repoId"
        );

        let diff_win_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let diff_win_cb = Arc::clone(&diff_win_calls);
        let diff_err = focus_or_open_repo_in_state_with_window_creator(
            &state,
            ipc::WindowFocusRequest {
                path: diff_delivered_wt,
                preferred_window_label: Some("main".to_string()),
                request_id: "clone-open-diff-id-1".to_string(),
            },
            move |_label, _title| {
                let c = Arc::clone(&diff_win_cb);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .expect_err("different-repoId clone delivery drift must be rejected before native window open");
        assert_eq!(diff_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            diff_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("clone_delivery_repo_id_mismatch")
        );
        assert_eq!(
            diff_err
                .details
                .as_ref()
                .and_then(|d| d.get("actualRepoId"))
                .and_then(serde_json::Value::as_str),
            Some(diff_impostor_repo_id.as_str())
        );
        assert_eq!(
            diff_win_calls.load(Ordering::SeqCst),
            0,
            "zero native windows may be created when clone delivery repoId drifts"
        );
        assert!(
            state
                .repo_manager
                .window_label_for_repo(&diff_impostor_repo_id)
                .is_none(),
            "impostor repo must have zero window bindings"
        );
        assert!(
            state.repo_manager.get_handle(&diff_impostor_repo_id).is_err(),
            "impostor repo must not be opened in RepoManager"
        );
        assert!(
            state.repo_manager.get_handle(&diff_delivered_repo_id).is_err(),
            "original unreferenced clone session must be reclaimed on diff-id drift"
        );
        let bm_after_diff = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after diff-id drift reject");
        assert!(
            bm_after_diff.recents.iter().all(|r| r.canonical_git_dir_path
                != diff_impostor_canonical_git.to_string_lossy()),
            "impostor repo must never be persisted into recents"
        );
        let _ = std::fs::remove_file(&diff_id_target)
            .or_else(|_| std::fs::remove_dir(&diff_id_target));

        // 场景 B（同 ID 物理替换）：规范路径与路径派生 repoId 相同，底层物理目录 FileIdentity 变化
        let delivered_dir = tmp.path().join("cloned-target");
        let clone_resp = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: src_repo.to_string_lossy().into_owned(),
                target_path: delivered_dir.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: format!("op-p1-06-{}", uuid::Uuid::new_v4().simple()),
            },
            |_frame| {},
        )
        .await
        .expect("clone source repo");
        assert_eq!(clone_resp.terminal_kind, ipc::CloneTerminalKind::Completed);
        let delivered_repo_id = clone_resp.repo_id.expect("delivered repo_id");
        let delivered_wt = clone_resp.worktree_path.expect("delivered worktree_path");
        let bm_file_path = app_data_dir.join("bookmarks.json");
        let bm_bytes_before_open =
            std::fs::read(&bm_file_path).expect("read bookmarks.json before drifted open");

        // 保持目标路径完全不变，将交付目录移走并把另一独立物理仓库移入相同路径
        let moved_aside = tmp.path().join("cloned-moved-aside");
        std::fs::rename(&delivered_dir, &moved_aside).expect("move cloned dir aside");
        std::fs::rename(&impostor_repo, &delivered_dir)
            .expect("move impostor repo onto identical delivered_dir path");

        let impostor_canonical_git =
            std::fs::canonicalize(delivered_dir.join(".git")).expect("canon impostor .git");
        let impostor_repo_id = crate::repo_manager::derive_repo_id(&impostor_canonical_git);
        assert_eq!(
            impostor_repo_id, delivered_repo_id,
            "same-path physical replacement must keep identical path-derived repoId to prove physical FileIdentity check"
        );

        // 使用纯净 requestId（无隐式后缀），完全依赖后端登记的物理交付上下文在建窗前拦截
        let window_create_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let window_create_cb = Arc::clone(&window_create_calls);
        let req = ipc::WindowFocusRequest {
            path: delivered_wt,
            preferred_window_label: Some("main".to_string()),
            request_id: "clone-open-1".to_string(),
        };

        let err = focus_or_open_repo_in_state_with_window_creator(
            &state,
            req,
            move |_label, _title| {
                let c = Arc::clone(&window_create_cb);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            },
        )
        .await
        .expect_err("same-path physical clone delivery drift must be rejected before native window open");

        assert_eq!(err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("clone_delivery_repo_id_mismatch")
        );
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("physicalIdentityDrifted"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            window_create_calls.load(Ordering::SeqCst),
            0,
            "zero native windows may be created when clone delivery physical identity drifts"
        );
        assert!(
            state
                .repo_manager
                .window_label_for_repo(&delivered_repo_id)
                .is_none(),
            "drifted repo must have zero window bindings"
        );
        assert!(
            state.repo_manager.get_handle(&delivered_repo_id).is_err(),
            "original unreferenced clone session must be cleanly detached and recycled on drift"
        );
        assert_eq!(
            std::fs::read(&bm_file_path).expect("read bookmarks.json after drift reject"),
            bm_bytes_before_open,
            "drifted window open must not mutate bookmarks.json"
        );

        // 场景 C（I-R2-P1-04 失败回滚恢复交付预期 + 复用 operation_id 隔离）：
        // C1：克隆仓 1 使用共享 op_id，首次开窗在 create_window 失败并回滚 -> 交付预期必须恢复，随后同路径掉包仍能被拦截；
        // C2：克隆仓 2 复用同一已终结 operation_id，绝不清除克隆仓 1 的活跃交付预期。
        let shared_op_id = format!("op-reused-{}", uuid::Uuid::new_v4().simple());
        let retry_dir_1 = tmp.path().join("cloned-retry-1");
        let retry_dir_2 = tmp.path().join("cloned-retry-2");
        let retry_impostor_1 = tmp.path().join("retry-impostor-1");
        std::fs::create_dir_all(&retry_impostor_1).expect("create retry_impostor_1");
        run_git(&retry_impostor_1, &["init", "--template=", "-b", "main"]);
        std::fs::write(retry_impostor_1.join("README.md"), b"retry-impostor\n")
            .expect("write retry impostor README");
        run_git(&retry_impostor_1, &["add", "README.md"]);
        run_git(
            &retry_impostor_1,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-m",
                "impostor init",
            ],
        );

        let c1 = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: src_repo.to_string_lossy().into_owned(),
                target_path: retry_dir_1.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: shared_op_id.clone(),
            },
            |_| {},
        )
        .await
        .expect("clone retry_dir_1");
        let c1_repo_id = c1.repo_id.expect("c1 repo id");
        let c1_wt = c1.worktree_path.expect("c1 wt");

        // 复用完全相同的 operation_id 克隆第二个独立仓 -> 不得覆盖或删除 c1 的活跃待交付预期
        let c2 = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: src_repo.to_string_lossy().into_owned(),
                target_path: retry_dir_2.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: shared_op_id,
            },
            |_| {},
        )
        .await
        .expect("clone retry_dir_2 reusing terminated op_id");
        let c2_repo_id = c2.repo_id.expect("c2 repo id");

        // c1 首次开窗在 create_window 瞬态失败并回滚 -> 预期记录必须恢复、原克隆会话仍存活
        let transient_err = focus_or_open_repo_in_state_with_window_creator(
            &state,
            ipc::WindowFocusRequest {
                path: c1_wt.clone(),
                preferred_window_label: Some("win-c1-fail".to_string()),
                request_id: "c1-open-fail".to_string(),
            },
            |_, _| async { Err(ipc::AppError::io_error("simulated transient webview failure")) },
        )
        .await
        .expect_err("simulated create_window failure must return error");
        assert_eq!(transient_err.code, ipc::AppErrorCode::IoError);
        assert!(
            state.repo_manager.get_handle(&c1_repo_id).is_ok(),
            "transient create_window rollback must preserve original unreferenced clone session"
        );

        // 现在在重试前将 retry_dir_1 同路径物理掉包 -> 恢复的交付预期仍必须拦截
        let retry_dir_1_aside = tmp.path().join("cloned-retry-1-aside");
        std::fs::rename(&retry_dir_1, &retry_dir_1_aside).expect("move retry_dir_1 aside");
        std::fs::rename(&retry_impostor_1, &retry_dir_1).expect("swap retry_impostor_1 in");
        let retry_drift_err = focus_or_open_repo_in_state_with_window_creator(
            &state,
            ipc::WindowFocusRequest {
                path: c1_wt,
                preferred_window_label: Some("win-c1-retry".to_string()),
                request_id: "c1-open-retry".to_string(),
            },
            |_, _| async { panic!("restored delivery expectation must reject before create_window") },
        )
        .await
        .expect_err("I-R2-P1-04: restored delivery expectation after rollback and reused op_id must still reject drift");
        assert_eq!(retry_drift_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            retry_drift_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("clone_delivery_repo_id_mismatch")
        );
        assert!(state.repo_manager.get_handle(&c1_repo_id).is_err());

        // 场景 D（I-R2-P1-05 异步建窗期间物理目录替换）：
        // 在 `create_window` 异步回调执行期间把 `retry_dir_2` 同路径物理掉包 -> `commit_with_cleanup` 必须拦截、销毁窗口并回收原会话
        let async_impostor = tmp.path().join("async-swap-impostor");
        std::fs::create_dir_all(&async_impostor).expect("create async_impostor");
        run_git(&async_impostor, &["init", "--template=", "-b", "main"]);
        std::fs::write(async_impostor.join("README.md"), b"async-impostor\n")
            .expect("write async impostor README");
        run_git(&async_impostor, &["add", "README.md"]);
        run_git(
            &async_impostor,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-m",
                "async impostor init",
            ],
        );
        let retry_dir_2_for_cb = retry_dir_2.clone();
        let retry_dir_2_aside = tmp.path().join("cloned-retry-2-aside");
        let async_swap_err = focus_or_open_repo_in_state_with_window_creator(
            &state,
            ipc::WindowFocusRequest {
                path: retry_dir_2.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-c2-async-swap".to_string()),
                request_id: "c2-open-async-swap".to_string(),
            },
            move |_label, _title| async move {
                std::fs::rename(&retry_dir_2_for_cb, &retry_dir_2_aside)
                    .expect("move retry_dir_2 aside during async create_window");
                std::fs::rename(&async_impostor, &retry_dir_2_for_cb)
                    .expect("swap async_impostor in during async create_window");
                Ok(())
            },
        )
        .await
        .expect_err("I-R2-P1-05: physical directory replacement during async create_window must be rejected at commit_with_cleanup");
        assert_eq!(async_swap_err.code, ipc::AppErrorCode::StaleState);
        assert_eq!(
            async_swap_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("clone_delivery_repo_id_mismatch")
        );
        assert_eq!(
            async_swap_err
                .details
                .as_ref()
                .and_then(|d| d.get("physicalIdentityDrifted"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(
            state.repo_manager.window_label_for_repo(&c2_repo_id).is_none(),
            "async commit drift must leave zero window binding"
        );
        assert!(
            state.repo_manager.get_handle(&c2_repo_id).is_err(),
            "async commit drift must cleanly detach and recycle original clone session"
        );

        // 场景 E（I-R1-P1-05 会话代次归属隔离）：Clone 交付会话关闭后重开新代次无窗口会话，
        // 旧交付记录随旧会话关闭自动清除，绝不误杀或干扰重开后的新代次会话
        let gen_target = tmp.path().join("cloned-gen-isolation");
        let gen_clone = commands::repo_clone_with_sink_in_state(
            &state,
            ipc::CloneRepoRequest {
                remote_url: src_repo.to_string_lossy().into_owned(),
                target_path: gen_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: ipc::SyncAuthMode::NonInteractive,
                operation_id: format!("op-p1-05-gen-{}", uuid::Uuid::new_v4().simple()),
            },
            |_frame| {},
        )
        .await
        .expect("clone for session generation isolation");
        let gen_repo_id = gen_clone.repo_id.expect("gen repo id");
        let gen_wt = gen_clone.worktree_path.expect("gen wt");
        let gen1 = state
            .repo_manager
            .get_handle(&gen_repo_id)
            .expect("handle gen 1")
            .session_generation();

        assert!(commands::repo_close_in_state(&state, gen_repo_id.clone())
            .await
            .expect("close gen 1"));
        let (reopened_h, _) = state
            .repo_manager
            .open_repo_handle(&gen_target, None)
            .await
            .expect("reopen unattached gen 2");
        let gen2 = reopened_h.session_generation();
        assert!(gen2 > gen1);

        // 无关路径解析失败绝不误删、也不误关 gen2
        let _ = focus_or_open_repo_in_state_with_window_creator(
            &state,
            ipc::WindowFocusRequest {
                path: tmp.path().join("nonexistent-unrelated").to_string_lossy().into_owned(),
                preferred_window_label: None,
                request_id: "unrelated-bad-path".to_string(),
            },
            |_, _| async { Ok(()) },
        )
        .await
        .expect_err("unrelated nonexistent path fails cleanly");
        assert_eq!(
            state
                .repo_manager
                .get_handle(&gen_repo_id)
                .expect("gen 2 must survive")
                .session_generation(),
            gen2
        );

        // 正常打开 gen2 顺利绑定窗口
        let opened_gen2 = focus_or_open_repo_in_state_with_window_creator(
            &state,
            ipc::WindowFocusRequest {
                path: gen_wt,
                preferred_window_label: Some("win-gen2".to_string()),
                request_id: "normal-open-gen2".to_string(),
            },
            |_, _| async { Ok(()) },
        )
        .await
        .expect("opening reopened gen 2 must succeed");
        assert_eq!(opened_gen2.outcome, ipc::WindowFocusOutcome::OpenedNew);
        assert_eq!(opened_gen2.window_label, "win-gen2");
        let _ = commands::repo_close_in_state(&state, gen_repo_id).await;
    });
}

/// RES-R1-P1-03：原生窗口 `show`/`set_focus` 失败时，必须销毁已建窗口、回滚绑定与无引用会话、不写最近记录并返回真实错误
#[test]
fn res_r2_p1_03_native_activation_failure_rolls_back_binding_session_and_recents() {
    use std::ffi::OsString;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread rt");
    rt.block_on(async {
        let tmp = crate::platform::ExclusiveTempDir::new("res-r2-p1-03-native-activation-rollback")
            .expect("create isolated tmp");
        let data_dir = tmp.path().join("app-data");
        let home_dir = tmp.path().join("home");
        std::fs::create_dir_all(&home_dir).expect("create isolated home");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).expect("create repo dir");

        let env_state = crate::env_fix::EnvFixState::new();
        let git_bin = env_state.resolve_git_program(None);
        let repo_dir_str = repo_dir.to_string_lossy().into_owned();
        let init_spec = crate::platform::build_git_command_spec(
            crate::platform::current_platform(),
            Some(&git_bin),
            &["init", "-b", "main"],
            Some(&repo_dir_str),
            crate::platform::AuthMode::BackgroundNonInteractive,
            crate::platform::PathResolutionMode::BuiltinFastPaths,
        );
        let mut init_cmd = crate::platform::build_std_command(&init_spec);
        init_cmd
            .env("HOME", &home_dir)
            .env("USERPROFILE", &home_dir)
            .env("XDG_CONFIG_HOME", &home_dir)
            .env("GIT_CONFIG_GLOBAL", home_dir.join("empty.gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
        assert!(init_cmd.status().expect("git init").success());

        let state = AppState::with_env_and_data_dir(env_state, &data_dir);
        state.set_git_env_overrides(vec![
            (OsString::from("HOME"), home_dir.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                home_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                home_dir.join("empty.gitconfig").into_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ]);

        let destroyed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let destroyed_for_cb = Arc::clone(&destroyed);
        let err = focus_or_open_repo_in_state_with_activation_hooks(
            &state,
            ipc::WindowFocusRequest {
                path: repo_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-activate-fail".to_string()),
                request_id: "req-activate-fail".to_string(),
            },
            |label, _title| async move { Ok(label) },
            |_created_win, _resp| {
                Err(ipc::AppError::internal_error(
                    "simulated native show/set_focus failure",
                ))
            },
            move |_created_win| {
                destroyed_for_cb.store(true, Ordering::SeqCst);
            },
        )
        .await
        .expect_err("native activation failure must propagate real error");

        assert_eq!(err.code, ipc::AppErrorCode::Internal);
        assert!(
            err.message
                .contains("simulated native show/set_focus failure"),
            "must return real activation error, got: {}",
            err.message
        );
        assert!(
            destroyed.load(Ordering::SeqCst),
            "created window must be destroyed on native activation failure"
        );
        assert!(
            state
                .repo_manager
                .repo_id_for_window("win-activate-fail")
                .is_none(),
            "window binding must be rolled back on native activation failure"
        );
        assert!(
            state.repo_manager.list_open_repo_ids().is_empty(),
            "unreferenced repo session must be closed on native activation failure"
        );
        let bookmarks = state
            .repo_manager
            .list_bookmarks()
            .expect("list bookmarks after rollback");
        assert!(
            bookmarks.recents.is_empty(),
            "failed native activation must not write recent repos"
        );
    });
}
