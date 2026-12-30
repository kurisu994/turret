use std::time::Instant;

use crate::ipc::AppErrorCode;
use crate::platform::{
    apply_posix_os_policy, apply_windows_os_policy_to, build_git_command_spec, build_std_command,
    configure_command_with_adapter, default_git_program, CancellationPolicy, ExclusiveTempDir,
    PlatformOsAdapter, ProcessCommandAdapter, ProcessPolicy, RecordingCommandAdapter,
    CREATE_NO_WINDOW,
};

use super::*;

struct TestWindowsAdapter;
impl PlatformOsAdapter for TestWindowsAdapter {
    fn target() -> PlatformTarget {
        PlatformTarget::Windows
    }

    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
        apply_windows_os_policy_to(cmd, policy);
    }
}

struct TestMacOsAdapter;
impl PlatformOsAdapter for TestMacOsAdapter {
    fn target() -> PlatformTarget {
        PlatformTarget::MacOs
    }

    fn configure_command<C: ProcessCommandAdapter>(cmd: &mut C, policy: &ProcessPolicy) {
        apply_posix_os_policy(cmd, policy);
    }
}

#[test]
fn slow_login_shell_keeps_initial_frame_nonblocking_and_updates_in_background() {
    let started = Instant::now();
    let state = EnvFixState::new();
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(500));

    let initial = state.snapshot();
    assert_eq!(initial.status, EnvPathStatus::Fallback);
    assert!(!initial.paths.is_empty());
    assert_eq!(initial.diagnostic, None);
    let fallback_paths = initial.paths.clone();

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. 慢登录 Shell 超时：保留回退路径，状态仍为 Fallback，记录脱敏诊断
        let slow_timeout = Duration::from_millis(25);
        let slow_handle = state.spawn_background_refresh_with(slow_timeout, || async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            Ok(vec![PathBuf::from("/never/applied/bin")])
        });
        let slow_status = slow_handle.await.expect("slow refresh task joined");
        assert_eq!(slow_status, EnvPathStatus::Fallback);
        let after_timeout = state.snapshot();
        assert_eq!(after_timeout.status, EnvPathStatus::Fallback);
        assert_eq!(after_timeout.paths, fallback_paths);
        let timeout_diag = after_timeout.diagnostic.as_deref().unwrap_or("");
        assert!(timeout_diag.contains("timed out"));

        // 2. 登录 Shell 失败：保留回退路径，状态标记为 Failed，并剥离凭据敏感信息
        let fail_timeout = Duration::from_millis(100);
        let fail_handle = state.spawn_background_refresh_with(fail_timeout, || async {
            Err(
                "shell failed: Bearer secret_shell_tok_999 https://alice:pass_999@host/repo"
                    .to_string(),
            )
        });
        let fail_status = fail_handle.await.expect("failed refresh task joined");
        assert_eq!(fail_status, EnvPathStatus::Failed);
        let after_fail = state.snapshot();
        assert_eq!(after_fail.status, EnvPathStatus::Failed);
        assert_eq!(after_fail.paths, fallback_paths);
        let diag = after_fail.diagnostic.as_deref().unwrap_or("");
        assert!(!diag.contains("secret_shell_tok_999"));
        assert!(!diag.contains("pass_999"));

        // 3. 登录 Shell 成功：融合前置新路径并转换状态为 Ready
        let ready_timeout = Duration::from_millis(100);
        let ready_handle = state.spawn_background_refresh_with(ready_timeout, || async {
            Ok(vec![PathBuf::from("/opt/turret-login/bin")])
        });
        let ready_status = ready_handle.await.expect("ready refresh task joined");
        assert_eq!(ready_status, EnvPathStatus::Ready);
        let after_ready = state.snapshot();
        assert_eq!(after_ready.status, EnvPathStatus::Ready);
        assert_eq!(after_ready.diagnostic, None);
        assert_eq!(
            after_ready.paths.first().map(PathBuf::as_path),
            Some(Path::new("/opt/turret-login/bin"))
        );
        let joined = state.merged_path_env();
        let has_login_bin =
            std::env::split_paths(&joined).any(|p| p == Path::new("/opt/turret-login/bin"));
        assert!(has_login_bin);
    });
}

#[test]
fn spaced_executable_path_and_spaced_arguments_execute_properly() {
    let dir_guard = ExclusiveTempDir::new_or_panic("turret-spaced-dir");
    let spaced_subdir = dir_guard.path().join("bin with spaces");
    std::fs::create_dir_all(&spaced_subdir).expect("spaced subdir created");

    let state = EnvFixState::new();
    assert_eq!(
        state.resolve_git_program(Some("/path/with spaces/git")),
        "/path/with spaces/git"
    );
    let default_prog = default_git_program(platform::current_platform());
    assert!(!state.resolve_git_program(Some("")).is_empty());
    assert!(!state.resolve_git_program(Some("   ")).is_empty());
    assert!(!state.resolve_git_program(None).is_empty());

    let fake_git_path = spaced_subdir.join(default_prog);
    std::fs::write(&fake_git_path, "stub").expect("write stub git");
    platform::set_executable_permissions(&fake_git_path)
        .expect("set executable permission on stub git");
    let custom_state = EnvFixState {
        inner: Arc::new(RwLock::new(EnvFixInner {
            status: EnvPathStatus::Ready,
            paths: vec![spaced_subdir.clone()],
            initial_fallback_paths: vec![spaced_subdir.clone()],
            applied_generation: 0,
            diagnostic: None,
        })),
        initial_system_path: OsString::new(),
        generation: Arc::new(AtomicU64::new(0)),
        refresh_started: Arc::new(AtomicBool::new(false)),
        isolated_mode: Arc::new(AtomicBool::new(false)),
        isolated_git_env_overrides: Arc::new(RwLock::new(Vec::new())),
        isolation_init_error: Arc::new(RwLock::new(None)),
    };
    assert_eq!(
        custom_state.resolve_git_program(None),
        fake_git_path.to_string_lossy()
    );
    assert_eq!(
        custom_state.resolve_git_program(Some("  ")),
        fake_git_path.to_string_lossy()
    );

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let runner = ProcessRunner::new(custom_state);
        let (program_path, args) = match platform::current_platform() {
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let script_path = spaced_subdir.join("echo args tool.sh");
                std::fs::write(
                    &script_path,
                    "#!/bin/sh\nprintf 'A=%s|B=%s\\n' \"$1\" \"$2\"\n",
                )
                .expect("write spaced script");
                platform::set_executable_permissions(&script_path)
                    .expect("set executable permission");
                (
                    script_path.to_string_lossy().into_owned(),
                    vec!["hello world".to_string(), "two  spaces".to_string()],
                )
            }
            PlatformTarget::Windows => {
                let script_path = spaced_subdir.join("echo args tool.cmd");
                std::fs::write(&script_path, "@echo off\r\necho A=%~1^|B=%~2\r\n")
                    .expect("write spaced cmd");
                (
                    "cmd.exe".to_string(),
                    vec![
                        "/C".to_string(),
                        script_path.to_string_lossy().into_owned(),
                        "hello world".to_string(),
                        "two  spaces".to_string(),
                    ],
                )
            }
        };

        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let spec = build_git_command_spec(
            platform::current_platform(),
            Some(&program_path),
            &arg_refs,
            Some(&spaced_subdir.to_string_lossy()),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let output = runner
            .run(&spec, None, Some(Duration::from_secs(5)))
            .await
            .expect("spaced executable should run cleanly");
        assert!(output.success);
        assert_eq!(output.stdout_lossy().trim(), "A=hello world|B=two  spaces");
    });
}

#[test]
fn stdout_and_stderr_are_strictly_separated_and_sanitized() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let runner = ProcessRunner::new(EnvFixState::new());
        let (program, args): (&str, Vec<&str>) = match platform::current_platform() {
            PlatformTarget::MacOs | PlatformTarget::Linux => (
                "/bin/sh",
                vec![
                    "-c",
                    "printf 'stdout-only-line\\n'; \
                     printf 'stderr-Bearer sk-test-1234567890abcdef\\n' >&2; exit 2",
                ],
            ),
            PlatformTarget::Windows => (
                "cmd.exe",
                vec![
                    "/C",
                    "echo stdout-only-line& \
                     echo stderr-Bearer sk-test-1234567890abcdef 1>&2& exit /b 2",
                ],
            ),
        };

        let spec = build_git_command_spec(
            platform::current_platform(),
            Some(program),
            &args,
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let output = runner
            .run_raw(&spec, None, Some(Duration::from_secs(5)))
            .await
            .expect("run_raw should return non-zero exit output");
        assert!(!output.success);
        assert_eq!(output.status_code, Some(2));
        assert!(!output.cancelled);
        assert!(!output.timed_out);

        let stdout_text = output.stdout_lossy();
        let stderr_text = output.stderr_lossy();
        assert!(stdout_text.contains("stdout-only-line"));
        assert!(!stdout_text.contains("stderr-Bearer"));
        assert!(stderr_text.contains("stderr-Bearer"));
        assert!(!stderr_text.contains("stdout-only-line"));

        let sanitized = output.sanitized_stderr();
        assert!(!sanitized.contains("sk-test-1234567890abcdef"));
        let git_err = output.to_git_error("git probe", Some("op-sep-1".to_string()));
        assert_eq!(git_err.code, AppErrorCode::GitCliFailed);
        assert!(!git_err.message.contains("sk-test-1234567890abcdef"));
    });
}

#[test]
fn auth_modes_and_windows_macos_command_pipeline_preserve_create_no_window() {
    let runner = ProcessRunner::new(EnvFixState::new());
    let bg_spec = runner.build_git_spec(
        Some("git"),
        &["fetch", "--prune"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    assert!(bg_spec.policy.suppress_terminal_prompt);
    assert_eq!(bg_spec.policy.cancellation, CancellationPolicy::ProcessTree);
    for (expected_k, expected_v) in [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GCM_INTERACTIVE", "never"),
        ("GIT_ASKPASS", ""),
        ("SSH_ASKPASS", ""),
        ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes"),
    ] {
        let has_override = bg_spec
            .policy
            .env_overrides
            .iter()
            .any(|(k, v)| k == expected_k && v == expected_v);
        assert!(has_override);
    }

    let fg_spec = runner.build_git_spec(
        Some("git"),
        &["push", "origin", "main"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    assert!(!fg_spec.policy.suppress_terminal_prompt);
    assert!(fg_spec.policy.env_overrides.is_empty());

    type Rec = RecordingCommandAdapter;

    let win_spec = build_git_command_spec(
        PlatformTarget::Windows,
        None,
        &["status"],
        Some(r"C:\repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let win_rec: Rec = configure_command_with_adapter::<TestWindowsAdapter, Rec>(&win_spec);
    assert_eq!(win_rec.program, "git.exe");
    assert_eq!(win_rec.creation_flags, Some(CREATE_NO_WINDOW));
    let win_has_prompt = win_rec
        .env
        .iter()
        .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == "0");
    assert!(win_has_prompt);

    let mut std_win_cmd = std::process::Command::new("git.exe");
    apply_windows_os_policy_to(&mut std_win_cmd, &win_spec.policy);

    let mac_spec = build_git_command_spec(
        PlatformTarget::MacOs,
        None,
        &["status"],
        Some("/tmp/repo"),
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    let mac_rec: Rec = configure_command_with_adapter::<TestMacOsAdapter, Rec>(&mac_spec);
    assert_eq!(mac_rec.program, "git");
    assert_eq!(mac_rec.creation_flags, None);
    assert!(mac_rec.env.is_empty());

    let host_std_cmd = build_std_command(&bg_spec);
    let host_has_prompt = host_std_cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
    });
    assert!(host_has_prompt);

    let tokio_cmd = runner
        .build_tokio_command(&bg_spec)
        .expect("non-isolated build_tokio_command must succeed");
    let tokio_has_path = tokio_cmd
        .as_std()
        .get_envs()
        .any(|(k, v)| k == std::ffi::OsStr::new("PATH") && v.is_some_and(|val| !val.is_empty()));
    assert!(tokio_has_path);
}

#[test]
fn cancellation_terminates_process_tree_and_closes_pipes() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let runner = ProcessRunner::new(EnvFixState::new());

        // 1. 已触发的 CancellationToken 立即返回取消状态
        let pre_cancelled = CancellationToken::new();
        pre_cancelled.cancel();
        pre_cancelled.cancel();
        assert!(pre_cancelled.is_cancelled());
        let spec_quick = build_git_command_spec(
            platform::current_platform(),
            Some(default_git_program(platform::current_platform())),
            &["--version"],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let pre_err = runner
            .run(&spec_quick, Some(&pre_cancelled), None)
            .await
            .expect_err("pre-cancelled token must return Cancelled");
        assert_eq!(pre_err.code, AppErrorCode::Cancelled);

        // 2. 真实子进程 + 孙进程整树取消校验（含 stdout/stderr 管道干净关闭）
        if matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let dir_guard = ExclusiveTempDir::new_or_panic("turret-cancel-tree");
            let pid_file = dir_guard.path().join("grandchild.pid");
            let pid_file_str = pid_file.to_string_lossy().into_owned();

            let spec = build_git_command_spec(
                platform::current_platform(),
                Some("/bin/sh"),
                &[
                    "-c",
                    "sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; \
                     printf 'ready\\n'; printf 'err-ready\\n' >&2; wait",
                    "_",
                    &pid_file_str,
                ],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );

            let token = CancellationToken::new();
            let runner_clone = runner.clone();
            let token_clone = token.clone();
            let task = tokio::spawn(async move {
                runner_clone
                    .run_raw(&spec, Some(&token_clone), Some(Duration::from_secs(10)))
                    .await
            });

            let mut grandchild_pid: Option<u32> = None;
            for _ in 0..150 {
                if let Ok(content) = std::fs::read_to_string(&pid_file) {
                    if let Ok(parsed) = content.trim().parse::<u32>() {
                        if parsed > 0 {
                            grandchild_pid = Some(parsed);
                            break;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
            assert!(
                platform::is_process_alive(grandchild_pid),
                "grandchild {grandchild_pid} should be alive before cancellation"
            );

            token.cancel();

            let output = tokio::time::timeout(Duration::from_secs(5), task)
                .await
                .expect("cancelled process should exit promptly")
                .expect("runner task joined")
                .expect("run_raw returns Ok with cancelled=true");
            assert!(output.cancelled);
            assert!(!output.success);
            assert!(!output.timed_out);
            assert!(output.stdout_lossy().contains("ready"));
            assert!(output.stderr_lossy().contains("err-ready"));

            for _ in 0..25 {
                if !platform::is_process_alive(grandchild_pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !platform::is_process_alive(grandchild_pid),
                "grandchild {grandchild_pid} must be terminated after process-tree cancel"
            );

            // 3. 验证 run() 在取消时返回 AppErrorCode::Cancelled
            let token_run = CancellationToken::new();
            let spec_run = build_git_command_spec(
                platform::current_platform(),
                Some("/bin/sh"),
                &["-c", "sleep 30"],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let token_trigger = token_run.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(40)).await;
                token_trigger.cancel();
            });
            let run_err = runner
                .run(&spec_run, Some(&token_run), Some(Duration::from_secs(5)))
                .await
                .expect_err("run() must return Err(Cancelled)");
            assert_eq!(run_err.code, AppErrorCode::Cancelled);
        }
    });
}

#[test]
fn cancellation_sigkills_term_trapping_detached_stdio_grandchild_without_race() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let runner = ProcessRunner::new(EnvFixState::new());
        let dir_guard = ExclusiveTempDir::new_or_panic("turret-trap-term-race");
        let pid_file = dir_guard.path().join("grandchild.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();

        // 孙进程先安装 trap '' TERM 再原子写入自身 PID 并重定向 >/dev/null 2>&1；父进程收到 TERM 时立刻退出使 child.wait() 和管道 EOF 立即返回
        let mut std_cmd = std::process::Command::new("/bin/sh");
        std_cmd.args([
            "-c",
            "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\" > \"$1.tmp\"; \
             mv \"$1.tmp\" \"$1\"; exec sleep 30' _ \"$1\" >/dev/null 2>&1 & \
             trap 'exit 0' TERM; while :; do sleep 1; done",
            "_",
            &pid_file_str,
        ]);

        let token = CancellationToken::new();
        let runner_clone = runner.clone();
        let token_clone = token.clone();
        let task = tokio::spawn(async move {
            runner_clone
                .run_command_raw(std_cmd, Some(&token_clone), Some(Duration::from_secs(10)))
                .await
        });

        let mut grandchild_pid: Option<u32> = None;
        for _ in 0..150 {
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                if let Ok(parsed) = content.trim().parse::<u32>() {
                    if parsed > 0 {
                        grandchild_pid = Some(parsed);
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
        assert!(
            platform::is_process_alive(grandchild_pid),
            "grandchild {grandchild_pid} should be alive before cancel"
        );

        token.cancel();

        let output = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("run_command_raw must converge after SIGKILL")
            .expect("task joined")
            .expect("run_command_raw returns Ok");
        assert!(output.cancelled);
        assert!(!output.success);

        assert!(
            !platform::is_process_alive(grandchild_pid),
            "trap '' TERM grandchild {grandchild_pid} with >/dev/null 2>&1 must be SIGKILLed"
        );
    });
}

#[test]
fn dropping_run_command_raw_future_cleans_up_entire_process_tree() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let runner = ProcessRunner::new(EnvFixState::new());
        let dir_guard = ExclusiveTempDir::new_or_panic("turret-drop-guard");
        let pid_file = dir_guard.path().join("grandchild.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();

        let mut std_cmd = std::process::Command::new("/bin/sh");
        std_cmd.args([
            "-c",
            "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\" > \"$1.tmp\"; \
             mv \"$1.tmp\" \"$1\"; exec sleep 30' _ \"$1\" >/dev/null 2>&1 & wait",
            "_",
            &pid_file_str,
        ]);

        let run_fut = runner.run_command_raw(std_cmd, None, Some(Duration::from_secs(30)));
        let mut boxed_fut = Box::pin(run_fut);

        // 轮询推进 Future 直到孙进程 PID 落盘，然后模拟 select!/timeout 提前 Drop Future
        let mut grandchild_pid: Option<u32> = None;
        for _ in 0..150 {
            if tokio::time::timeout(Duration::from_millis(20), &mut boxed_fut)
                .await
                .is_ok()
            {
                panic!("sleep 30 command should not finish early");
            }
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                if let Ok(parsed) = content.trim().parse::<u32>() {
                    if parsed > 0 {
                        grandchild_pid = Some(parsed);
                        break;
                    }
                }
            }
        }
        let grandchild_pid = grandchild_pid.expect("grandchild pid should be recorded");
        assert!(
            platform::is_process_alive(grandchild_pid),
            "grandchild {grandchild_pid} should be alive before future drop"
        );

        drop(boxed_fut);

        for _ in 0..60 {
            if !platform::is_process_alive(grandchild_pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !platform::is_process_alive(grandchild_pid),
            "Drop guard must terminate trap '' TERM grandchild {grandchild_pid}"
        );
    });
}

#[test]
fn resolve_git_program_skips_non_executable_files_and_picks_later_executable() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let dir_guard = ExclusiveTempDir::new_or_panic("turret-exec-perm");
    let dir_first = dir_guard.path().join("first");
    let dir_second = dir_guard.path().join("second");
    std::fs::create_dir_all(&dir_first).expect("first dir created");
    std::fs::create_dir_all(&dir_second).expect("second dir created");

    let default_prog = default_git_program(platform::current_platform());
    let non_exec_git = dir_first.join(default_prog);
    std::fs::write(&non_exec_git, "#!/bin/sh\necho fake\n").expect("write non-exec file");

    let exec_git = dir_second.join(default_prog);
    std::fs::write(&exec_git, "#!/bin/sh\necho real\n").expect("write exec file");
    platform::set_executable_permissions(&exec_git).expect("chmod +x second git");

    let state = EnvFixState {
        inner: Arc::new(RwLock::new(EnvFixInner {
            status: EnvPathStatus::Ready,
            paths: vec![dir_first.clone(), dir_second.clone()],
            initial_fallback_paths: vec![dir_first, dir_second],
            applied_generation: 0,
            diagnostic: None,
        })),
        initial_system_path: OsString::new(),
        generation: Arc::new(AtomicU64::new(0)),
        refresh_started: Arc::new(AtomicBool::new(false)),
        isolated_mode: Arc::new(AtomicBool::new(false)),
        isolated_git_env_overrides: Arc::new(RwLock::new(Vec::new())),
        isolation_init_error: Arc::new(RwLock::new(None)),
    };

    assert_eq!(state.resolve_git_program(None), exec_git.to_string_lossy());
    assert_eq!(state.resolve_git_program_os(None), exec_git.as_os_str());
}

#[test]
fn concurrent_late_refresh_does_not_overwrite_newer_ready_or_accumulate_old_paths() {
    let state = EnvFixState::new();
    let initial_paths = state.snapshot().paths;

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. 较旧慢刷新（会失败且返回旧路径）与较新快刷新（成功 Ready）并发
        let late_fail_handle =
            state.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(120)).await;
                Err("late stale failure".to_string())
            });

        let fast_ready_handle =
            state.spawn_background_refresh_with(Duration::from_millis(300), || async {
                tokio::time::sleep(Duration::from_millis(15)).await;
                Ok(vec![PathBuf::from("/opt/turret-fresh-v1/bin")])
            });

        let fast_status = fast_ready_handle.await.expect("fast refresh joined");
        assert_eq!(fast_status, EnvPathStatus::Ready);

        let late_status = late_fail_handle.await.expect("late refresh joined");
        assert_eq!(late_status, EnvPathStatus::Ready);

        let snap_after_race = state.snapshot();
        assert_eq!(snap_after_race.status, EnvPathStatus::Ready);
        assert_eq!(snap_after_race.diagnostic, None);
        assert_eq!(
            snap_after_race.paths.first().map(PathBuf::as_path),
            Some(Path::new("/opt/turret-fresh-v1/bin"))
        );

        // 2. 再次刷新成功时，基于 initial_fallback_paths + 新路径重建，绝不叠加旧 login_paths
        let second_ready = state
            .spawn_background_refresh_with(Duration::from_millis(300), || async {
                Ok(vec![PathBuf::from("/opt/turret-fresh-v2/bin")])
            });
        assert_eq!(
            second_ready.await.expect("second refresh joined"),
            EnvPathStatus::Ready
        );
        let snap_v2 = state.snapshot();
        assert_eq!(
            snap_v2.paths.first().map(PathBuf::as_path),
            Some(Path::new("/opt/turret-fresh-v2/bin"))
        );
        let v1_path = Path::new("/opt/turret-fresh-v1/bin");
        let has_v1 = snap_v2.paths.iter().any(|p| p == v1_path);
        assert!(
            !has_v1,
            "old login_paths must not accumulate across refreshes"
        );
        for base_path in &initial_paths {
            assert!(snap_v2.paths.contains(base_path));
        }
    });
}

#[test]
fn triple_concurrent_refresh_preserves_gen2_ready_against_late_gen1_and_gen3_fail_timeout() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 场景 A：gen 1 慢失败 + gen 2 快成功 Ready（此时已有 gen 3 在途）+ gen 3 慢超时
        let state = EnvFixState::new();
        let h1 = state.spawn_background_refresh_with(Duration::from_millis(300), || async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            Err("gen1 late failure".to_string())
        });
        let h2 = state.spawn_background_refresh_with(Duration::from_millis(300), || async {
            tokio::time::sleep(Duration::from_millis(15)).await;
            Ok(vec![PathBuf::from("/opt/turret-gen2-ready/bin")])
        });
        let h3 = state.spawn_background_refresh_with(Duration::from_millis(80), || async {
            tokio::time::sleep(Duration::from_millis(250)).await;
            Ok(vec![PathBuf::from("/opt/turret-gen3-never/bin")])
        });

        assert_eq!(h2.await.expect("gen2 joined"), EnvPathStatus::Ready);
        assert_eq!(h3.await.expect("gen3 joined"), EnvPathStatus::Ready);
        assert_eq!(h1.await.expect("gen1 joined"), EnvPathStatus::Ready);

        let snap = state.snapshot();
        assert_eq!(snap.status, EnvPathStatus::Ready);
        assert_eq!(snap.diagnostic, None);
        assert_eq!(
            snap.paths.first().map(PathBuf::as_path),
            Some(Path::new("/opt/turret-gen2-ready/bin"))
        );

        // 场景 B：gen 1 慢成功（迟到）+ gen 2 快成功 Ready + gen 3 慢失败，仍保留 gen 2 Ready 路径
        let state_b = EnvFixState::new();
        let b1 = state_b.spawn_background_refresh_with(Duration::from_millis(300), || async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            Ok(vec![PathBuf::from("/opt/turret-gen1-stale/bin")])
        });
        let b2 = state_b.spawn_background_refresh_with(Duration::from_millis(300), || async {
            tokio::time::sleep(Duration::from_millis(15)).await;
            Ok(vec![PathBuf::from("/opt/turret-gen2-winner/bin")])
        });
        let b3 = state_b.spawn_background_refresh_with(Duration::from_millis(300), || async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            Err("gen3 late failure".to_string())
        });

        assert_eq!(b2.await.expect("b2 joined"), EnvPathStatus::Ready);
        assert_eq!(b1.await.expect("b1 joined"), EnvPathStatus::Ready);
        assert_eq!(b3.await.expect("b3 joined"), EnvPathStatus::Ready);

        let snap_b = state_b.snapshot();
        assert_eq!(snap_b.status, EnvPathStatus::Ready);
        assert_eq!(snap_b.diagnostic, None);
        assert_eq!(
            snap_b.paths.first().map(PathBuf::as_path),
            Some(Path::new("/opt/turret-gen2-winner/bin"))
        );
        let stale_path = Path::new("/opt/turret-gen1-stale/bin");
        assert!(!snap_b.paths.iter().any(|p| p == stale_path));
    });
}

#[test]
fn async_process_group_signal_and_bounded_pipe_drain_behave_deterministically() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. 已退出 PID 的进程组信号与探活明确返回 AlreadyExited / false
        let mut quick = tokio::process::Command::new("/bin/sh");
        quick.args(["-c", "exit 0"]);
        let mut child = quick.spawn().expect("spawn quick child");
        let dead_pid = child.id().expect("child pid");
        let _ = child.wait().await;

        let alive = platform::is_process_group_alive_async(dead_pid)
            .await
            .expect("probe dead pgid should return Ok(false)");
        assert!(!alive);
        let outcome = platform::terminate_process_tree_step_async(dead_pid, false)
            .await
            .expect("signaling dead pgid should return Ok(AlreadyExited)");
        assert_eq!(outcome, platform::ProcessSignalOutcome::AlreadyExited);

        // 2. 子进程退出但派生后台孙进程持住 stdout 不关时，有界排流在 ~1.5s 超时 abort 读流任务、保留已读字节并自动终止持管后代
        let dir_guard = ExclusiveTempDir::new_or_panic("turret-drain-timeout");
        let pid_file = dir_guard.path().join("holder.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();
        let runner = ProcessRunner::new(EnvFixState::new());
        let mut holder_cmd = std::process::Command::new("/bin/sh");
        holder_cmd.args([
            "-c",
            "printf 'partial-stdout\\n'; sleep 10 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; exit 0",
            "_",
            &pid_file_str,
        ]);

        let started = Instant::now();
        let output = runner
            .run_command_raw(holder_cmd, None, None)
            .await
            .expect("bounded drain must return Ok instead of hanging");
        let elapsed = started.elapsed();
        assert!(output.stream_drain_timed_out);
        assert!(output.timed_out);
        assert!(!output.success);
        assert!(
            output.stdout_lossy().contains("partial-stdout"),
            "expected partial stdout to be preserved on drain timeout, got {:?}",
            output.stdout_lossy()
        );
        assert!(
            elapsed >= Duration::from_millis(1_300) && elapsed < Duration::from_secs(5),
            "expected bounded ~1.5s pipe drain timeout, got {elapsed:?}"
        );

        let holder_pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("holder pid file should be written")
            .trim()
            .parse()
            .expect("holder pid should be valid u32");
        assert!(
            !platform::is_process_alive(holder_pid),
            "pipe-holding descendant {holder_pid} must be terminated automatically on drain timeout"
        );

        // 3. spawn_background_refresh_with_shell 无损提取非 UTF-8 PATH 与超时进程清理
        let shell_script = dir_guard.path().join("mock_shell.sh");
        std::fs::write(
            &shell_script,
            format!(
                "#!/bin/sh\nprintf '{LOGIN_PATH_START_MARKER}/opt/mock-shell-bin:/opt/nonutf8-\\377-dir{LOGIN_PATH_END_MARKER}'\n"
            ),
        )
        .expect("write mock shell");
        platform::set_executable_permissions(&shell_script).expect("chmod +x mock shell");

        let state = EnvFixState::new();
        let status = state
            .spawn_background_refresh_with_shell(Duration::from_secs(3), Some(shell_script))
            .await
            .expect("shell refresh joined");
        assert_eq!(status, EnvPathStatus::Ready);
        let snap = state.snapshot();
        let mock_bin = Path::new("/opt/mock-shell-bin");
        assert!(snap.paths.iter().any(|p| p == mock_bin));
        let paths = &snap.paths;
        let has_non_utf8 = paths
            .iter()
            .any(|p| p.as_os_str().as_encoded_bytes() == b"/opt/nonutf8-\xff-dir");
        assert!(has_non_utf8);
    });
}

#[test]
fn login_shell_refresh_isolates_initial_system_path_across_consecutive_runs() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let dir_guard = ExclusiveTempDir::new_or_panic("turret-shell-isolation");
    let shell_script = dir_guard.path().join("mock_login_shell.sh");
    let shell_tmp = dir_guard.path().join("mock_login_shell.sh.tmp");

    let write_mock_shell = |prefix_dir: &str| {
        let script = format!(
            "#!/bin/sh\nPATH=\"{prefix_dir}:$PATH\"\nexport PATH\nexec /bin/sh -c \"$2\"\n"
        );
        std::fs::write(&shell_tmp, script).expect("write mock shell tmp");
        platform::set_executable_permissions(&shell_tmp).expect("chmod mock shell tmp");
        std::fs::rename(&shell_tmp, &shell_script).expect("rename mock shell");
    };

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let state = EnvFixState::new_with_initial_system_path(OsString::from("/usr/bin:/bin"));

        write_mock_shell("/pass1-dir");
        let status1 = state
            .spawn_background_refresh_with_shell(Duration::from_secs(3), Some(shell_script.clone()))
            .await
            .expect("pass 1 refresh joined");
        assert_eq!(status1, EnvPathStatus::Ready);
        let snap1 = state.snapshot();
        assert!(snap1.paths.iter().any(|p| p == Path::new("/pass1-dir")));

        write_mock_shell("/pass2-dir");
        let status2 = state
            .spawn_background_refresh_with_shell(Duration::from_secs(3), Some(shell_script.clone()))
            .await
            .expect("pass 2 refresh joined");
        assert_eq!(status2, EnvPathStatus::Ready);
        let snap2 = state.snapshot();
        assert!(snap2.paths.iter().any(|p| p == Path::new("/pass2-dir")));
        assert!(
            !snap2.paths.iter().any(|p| p == Path::new("/pass1-dir")),
            "pass 1 /pass1-dir must not leak into pass 2 PATH refresh: {:?}",
            snap2.paths
        );
    });
}

#[test]
fn resolve_git_program_os_rejects_0641_owned_non_executable_and_picks_0755() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }
    if !platform::os_adapter::is_non_root_user() {
        return;
    }

    let dir_guard = ExclusiveTempDir::new_or_panic("turret-exec-0641");
    let dir_first = dir_guard.path().join("first");
    let dir_second = dir_guard.path().join("second");
    std::fs::create_dir_all(&dir_first).expect("first dir created");
    std::fs::create_dir_all(&dir_second).expect("second dir created");

    let default_prog = default_git_program(platform::current_platform());
    let git_0641 = dir_first.join(default_prog);
    std::fs::write(&git_0641, "#!/bin/sh\necho nope\n").expect("write 0641 file");
    platform::os_adapter::set_file_mode(&git_0641, 0o641).expect("set 0641 permissions");

    let git_0755 = dir_second.join(default_prog);
    std::fs::write(&git_0755, "#!/bin/sh\necho ok\n").expect("write 0755 file");
    platform::set_executable_permissions(&git_0755).expect("set 0755 permissions");

    let state = EnvFixState {
        inner: Arc::new(RwLock::new(EnvFixInner {
            status: EnvPathStatus::Ready,
            paths: vec![dir_first.clone(), dir_second.clone()],
            initial_fallback_paths: vec![dir_first, dir_second],
            applied_generation: 0,
            diagnostic: None,
        })),
        initial_system_path: OsString::new(),
        generation: Arc::new(AtomicU64::new(0)),
        refresh_started: Arc::new(AtomicBool::new(false)),
        isolated_mode: Arc::new(AtomicBool::new(false)),
        isolated_git_env_overrides: Arc::new(RwLock::new(Vec::new())),
        isolation_init_error: Arc::new(RwLock::new(None)),
    };

    assert_eq!(state.resolve_git_program_os(None), git_0755.as_os_str());
}

#[test]
fn cancellation_kills_detached_pgid_descendant_after_root_exits() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let runner = ProcessRunner::new(EnvFixState::new());
        let dir_guard = ExclusiveTempDir::new_or_panic("turret-detached-pgid");
        let pid_file = dir_guard.path().join("detached.pid");
        let root_done_file = dir_guard.path().join("root.done");
        let pid_file_str = pid_file.to_string_lossy().into_owned();
        let root_done_str = root_done_file.to_string_lossy().into_owned();

        let mut std_cmd = std::process::Command::new("/bin/sh");
        std_cmd.args([
            "-c",
            "if command -v python3 >/dev/null 2>&1; then \
               python3 -c 'import os, sys, time; os.setsid(); p = sys.argv[1]; \
               open(p + \".tmp\", \"w\").write(str(os.getpid()) + \"\\n\"); \
               os.replace(p + \".tmp\", p); \
               sys.stdout.write(\"detached-ready\\n\"); sys.stdout.flush(); \
               time.sleep(30)' \"$1\" & \
             elif command -v perl >/dev/null 2>&1; then \
               perl -MPOSIX -e 'POSIX::setsid(); my $p=$ARGV[0]; \
               open my $fh, \">\", \"$p.tmp\"; print $fh \"$$\\n\"; close $fh; \
               rename \"$p.tmp\", $p; $|=1; print \"detached-ready\\n\"; sleep 30' \"$1\" & \
             else \
               set -m; \
               sh -c 'printf \"%s\\n\" \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
               printf \"detached-ready\\n\"; exec sleep 30' _ \"$1\" & \
             fi; \
             printf 'done\\n' > \"$2\"; exit 0",
            "_",
            &pid_file_str,
            &root_done_str,
        ]);

        let token = CancellationToken::new();
        let runner_clone = runner.clone();
        let token_clone = token.clone();
        let task = tokio::spawn(async move {
            runner_clone
                .run_command_raw(std_cmd, Some(&token_clone), Some(Duration::from_secs(10)))
                .await
        });

        let mut desc_pid: Option<u32> = None;
        for _ in 0..150 {
            if root_done_file.exists() {
                if let Ok(content) = std::fs::read_to_string(&pid_file) {
                    if let Ok(parsed) = content.trim().parse::<u32>() {
                        if parsed > 0 {
                            desc_pid = Some(parsed);
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let desc_pid = desc_pid.expect("detached-PGID descendant pid should be recorded");
        assert!(
            platform::is_process_alive(desc_pid),
            "detached descendant {desc_pid} should be alive before cancel"
        );

        // 等待短暂片刻确认根进程已退出后再触发取消
        tokio::time::sleep(Duration::from_millis(40)).await;
        token.cancel();

        let output = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("run_command_raw must converge after killing detached descendant")
            .expect("task joined")
            .expect("run_command_raw returns Ok on cancellation");
        assert!(output.cancelled);
        assert!(!output.success);

        assert!(
            !platform::is_process_alive(desc_pid),
            "detached-PGID descendant {desc_pid} must be killed after cancel"
        );
    });
}

#[test]
fn single_threaded_runtime_early_drop_synchronously_kills_descendant() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let dir_guard = ExclusiveTempDir::new_or_panic("turret-single-rt-drop");
    let pid_file = dir_guard.path().join("grandchild.pid");
    let pid_file_str = pid_file.to_string_lossy().into_owned();

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("single-threaded tokio runtime");

    let grandchild_pid = rt.block_on(async {
        let runner = ProcessRunner::new(EnvFixState::new());
        let mut std_cmd = std::process::Command::new("/bin/sh");
        std_cmd.args([
            "-c",
            "sh -c 'trap \"\" TERM; printf \"%s\\n\" \"$$\" > \"$1.tmp\"; \
             mv \"$1.tmp\" \"$1\"; exec sleep 30' _ \"$1\" >/dev/null 2>&1 & wait",
            "_",
            &pid_file_str,
        ]);

        let mut boxed_fut =
            Box::pin(runner.run_command_raw(std_cmd, None, Some(Duration::from_secs(30))));
        let mut found_pid: Option<u32> = None;
        for _ in 0..150 {
            if tokio::time::timeout(Duration::from_millis(20), &mut boxed_fut)
                .await
                .is_ok()
            {
                panic!("sleep 30 command should not finish early");
            }
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                if let Ok(parsed) = content.trim().parse::<u32>() {
                    if parsed > 0 {
                        found_pid = Some(parsed);
                        break;
                    }
                }
            }
        }
        let pid = found_pid.expect("grandchild pid should be recorded");
        assert!(
            platform::is_process_alive(pid),
            "grandchild {pid} must be alive before dropping future"
        );

        drop(boxed_fut);
        pid
    });

    drop(rt);

    for _ in 0..50 {
        if !platform::is_process_alive(grandchild_pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !platform::is_process_alive(grandchild_pid),
        "ProcessTreeGuard::drop must synchronously kill descendant {grandchild_pid} even when single-threaded runtime is immediately dropped"
    );
}

#[test]
fn poll_stream_task_marks_failure_never_eof_on_error_cancel_or_missing_eof() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. 读取错误：标记失败且绝不置 EOF
        let err_monitor = platform::PipeEofMonitor::new(true, false);
        let mut err_task = Some(tokio::spawn(async {
            Err::<(), std::io::Error>(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected async stream read error",
            ))
        }));
        let err = poll_stream_task(
            &mut err_task,
            tokio::time::Instant::now() + Duration::from_secs(2),
            false,
            || err_monitor.is_stdout_eof(),
            || err_monitor.mark_stdout_failed(),
        )
        .await
        .expect_err("stream read error must return IoError");
        assert_eq!(err.code, AppErrorCode::IoError);
        assert!(!err_monitor.is_stdout_eof());
        assert!(err_monitor.is_stdout_failed());
        assert!(err_monitor.has_read_failure());
        assert!(!err_monitor.all_pipes_eof());

        // 2. 未达真实 EOF 却提前返回 Ok(())：标记失败且报错
        let premature_monitor = platform::PipeEofMonitor::new(true, false);
        let mut premature_task = Some(tokio::spawn(async { Ok::<(), std::io::Error>(()) }));
        let premature_err = poll_stream_task(
            &mut premature_task,
            tokio::time::Instant::now() + Duration::from_secs(2),
            false,
            || premature_monitor.is_stdout_eof(),
            || premature_monitor.mark_stdout_failed(),
        )
        .await
        .expect_err("reader finishing without EOF must fail");
        assert_eq!(premature_err.code, AppErrorCode::IoError);
        assert!(!premature_monitor.is_stdout_eof());
        assert!(premature_monitor.is_stdout_failed());
        assert!(!premature_monitor.all_pipes_eof());

        // 3. 任务被意外取消（abort_on_timeout=false）：标记失败且报错
        let cancel_monitor = platform::PipeEofMonitor::new(false, true);
        let handle = tokio::spawn(async {
            std::future::pending::<()>().await;
            Ok::<(), std::io::Error>(())
        });
        handle.abort();
        let mut cancel_task = Some(handle);
        let cancel_err = poll_stream_task(
            &mut cancel_task,
            tokio::time::Instant::now() + Duration::from_secs(2),
            false,
            || cancel_monitor.is_stderr_eof(),
            || cancel_monitor.mark_stderr_failed(),
        )
        .await
        .expect_err("unexpected task cancellation must return IoError");
        assert_eq!(cancel_err.code, AppErrorCode::IoError);
        assert!(!cancel_monitor.is_stderr_eof());
        assert!(cancel_monitor.is_stderr_failed());
        assert!(!cancel_monitor.all_pipes_eof());

        // 4. 超时并主动 abort（abort_on_timeout=true）：标记失败而非 EOF
        let timeout_monitor = platform::PipeEofMonitor::new(true, false);
        let mut hanging_task = Some(tokio::spawn(async {
            std::future::pending::<()>().await;
            Ok::<(), std::io::Error>(())
        }));
        let timed_out = poll_stream_task(
            &mut hanging_task,
            tokio::time::Instant::now() + Duration::from_millis(20),
            true,
            || timeout_monitor.is_stdout_eof(),
            || timeout_monitor.mark_stdout_failed(),
        )
        .await
        .expect("abort_on_timeout returns Ok(true)");
        assert!(timed_out);
        assert!(!timeout_monitor.is_stdout_eof());
        assert!(timeout_monitor.is_stdout_failed());
        assert!(!timeout_monitor.all_pipes_eof());

        // 5. 真正观测到 EOF 后返回 Ok(())：保持 EOF 且无失败
        let ok_monitor = platform::PipeEofMonitor::new(true, false);
        let ok_monitor_clone = ok_monitor.clone();
        let mut ok_task = Some(tokio::spawn(async move {
            ok_monitor_clone.mark_stdout_eof();
            Ok::<(), std::io::Error>(())
        }));
        let ok_timed_out = poll_stream_task(
            &mut ok_task,
            tokio::time::Instant::now() + Duration::from_secs(2),
            false,
            || ok_monitor.is_stdout_eof(),
            || ok_monitor.mark_stdout_failed(),
        )
        .await
        .expect("true EOF must succeed");
        assert!(!ok_timed_out);
        assert!(ok_monitor.is_stdout_eof());
        assert!(!ok_monitor.is_stdout_failed());
        assert!(ok_monitor.all_pipes_eof());
    });
}

#[test]
fn drain_failure_after_normal_exit_triggers_explicit_tree_termination_and_propagates_error() {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let dir_guard = ExclusiveTempDir::new_or_panic("turret-drain-fail-cleanup");
        let pid_file = dir_guard.path().join("desc.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();

        // 根进程派生长期存活的孙进程后原子落盘 PID 并立刻正常 exit 0
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args([
            "-c",
            "sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exit 0",
            "_",
            &pid_file_str,
        ]);
        let (mut child, mut tree) =
            platform::spawn_supervised_async(cmd).expect("spawn supervised child");

        let mut desc_pid: Option<u32> = None;
        for _ in 0..150 {
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                if let Ok(parsed) = content.trim().parse::<u32>() {
                    if parsed > 0 {
                        desc_pid = Some(parsed);
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let desc_pid = desc_pid.expect("descendant pid should be recorded");
        assert!(
            platform::is_process_alive(desc_pid),
            "descendant {desc_pid} should be alive before drain failure"
        );

        let stdout_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let stderr_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let pipe_monitor = platform::PipeEofMonitor::new(true, true);

        // 剥离真实 stdout 读取句柄交由隔离哑监控器持有，用故障任务注入排流读取错误
        let dummy_sink = Arc::new(std::sync::Mutex::new(Vec::new()));
        let dummy_monitor = platform::PipeEofMonitor::new(true, false);
        let dummy_stdout_task = child.spawn_stdout_reader(dummy_sink, dummy_monitor);

        let failing_stdout_task = Some(tokio::spawn(async {
            Err::<(), std::io::Error>(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "injected drain read failure",
            ))
        }));
        let stderr_task = child.spawn_stderr_reader(Arc::clone(&stderr_sink), pipe_monitor.clone());
        if stderr_task.is_none() {
            pipe_monitor.mark_stderr_eof();
        }
        tree.set_pipe_eof_monitor(pipe_monitor.clone());

        let err = ProcessRunner::drive_supervised_command(
            SupervisedRunParts {
                program_label: "/bin/sh".to_string(),
                child,
                tree,
                stdout_sink,
                stderr_sink,
                pipe_monitor,
                stdout_task: failing_stdout_task,
                stderr_task,
            },
            None,
            Some(Duration::from_secs(5)),
        )
        .await
        .expect_err("drain failure must propagate IoError after explicit tree termination");

        if let Some(handle) = dummy_stdout_task {
            handle.abort();
            let _ = handle.await;
        }

        assert_eq!(err.code, AppErrorCode::IoError);
        assert!(
            err.message.contains("injected drain read failure"),
            "expected original drain error to be propagated, got: {}",
            err.message
        );
        assert!(
            err.message.contains("process tree termination"),
            "expected explicit process tree termination diagnostic, got: {}",
            err.message
        );
        assert!(
            !platform::is_process_alive(desc_pid),
            "descendant {desc_pid} must be killed by explicit tree termination after drain failure"
        );
    });
}
