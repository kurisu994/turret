//! 波次 10A 端到端集成测试：验证环境进程修复 (10A.1)、仓库状态探针 (10A.2) 与夹具/模拟 SSE (10A.3)

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use support::fixtures::{FixtureHookKind, FixtureRepo};
use support::sse::{DisconnectReason, MockSseServer, SseScript};
use turret_lib::env_fix::{CancellationToken, EnvFixState, EnvPathStatus, ProcessRunner};
use turret_lib::git::state::{
    probe_repo_state, validate_state_action, OperationExitAction, StateAction,
};
use turret_lib::ipc::{AppErrorCode, HeadKind, RepoOperationKind};
use turret_lib::platform::{
    build_git_command_spec, current_platform, is_process_alive, path_buf_from_raw_bytes,
    prepare_process_group, set_executable_permissions, AuthMode, ExclusiveTempDir,
    PathResolutionMode, PlatformTarget,
};

fn has_env(envs: &[(String, String)], key: &str, value: &str) -> bool {
    envs.iter().any(|(k, v)| k == key && v == value)
}

async fn wait_for_pid_file_and_cancel(pid_file: &Path, cancel: &CancellationToken) -> u32 {
    for _ in 0..150 {
        if let Ok(raw) = fs::read_to_string(pid_file) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                if pid > 0 && is_process_alive(pid) {
                    cancel.cancel();
                    return pid;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cancel.cancel();
    0
}

async fn wait_until_process_exits(pid: u32) -> bool {
    for _ in 0..25 {
        if !is_process_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    !is_process_alive(pid)
}

async fn wait_until_process_exits_within(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !is_process_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn wave_10a_env_fix_fallback_refresh_auth_modes_and_spaced_args() {
    let env_state = EnvFixState::new();
    let initial = env_state.snapshot();
    assert_eq!(initial.status, EnvPathStatus::Fallback);
    assert!(!initial.paths.is_empty());
    assert!(!env_state.merged_path_env().is_empty());

    // 空白与空字符串 override 必须回退到内置/已发现 Git 路径，保留含空格真实路径
    let default_resolved = env_state.resolve_git_program(None);
    assert!(!default_resolved.is_empty());
    assert_eq!(env_state.resolve_git_program(Some("")), default_resolved);
    assert_eq!(env_state.resolve_git_program(Some("   ")), default_resolved);
    assert_eq!(
        env_state.resolve_git_program(Some("/path with spaces/custom git")),
        "/path with spaces/custom git"
    );

    let runner = ProcessRunner::new(env_state.clone());

    // 验证前后台 AuthMode 策略严格隔离
    let bg_spec = runner.build_git_spec(
        None,
        &["fetch", "--prune"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    assert!(bg_spec.policy.suppress_terminal_prompt);
    assert!(has_env(
        &bg_spec.policy.env_overrides,
        "GIT_TERMINAL_PROMPT",
        "0"
    ));
    assert!(has_env(
        &bg_spec.policy.env_overrides,
        "GCM_INTERACTIVE",
        "never"
    ));
    assert!(has_env(&bg_spec.policy.env_overrides, "GIT_ASKPASS", ""));
    assert!(has_env(&bg_spec.policy.env_overrides, "SSH_ASKPASS", ""));

    let fg_spec = runner.build_git_spec(
        None,
        &["push", "origin", "main"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    assert!(!fg_spec.policy.suppress_terminal_prompt);
    assert!(fg_spec.policy.env_overrides.is_empty());

    let repo = FixtureRepo::normal_repo(101);
    let spaced_dir = repo.path().join("spaced dir");
    fs::create_dir_all(&spaced_dir).expect("create spaced directory");

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 精确验证登录 Shell PATH 刷新三态（Ready / Failed / Fallback）
        let shell_dir = ExclusiveTempDir::new_or_panic("turret-10a-shell-refresh");
        let custom_bin_dir = shell_dir.path().join("custom bin");
        fs::create_dir_all(&custom_bin_dir).expect("create custom bin dir");
        let expected_git_name = match current_platform() {
            PlatformTarget::Windows => "git.exe",
            PlatformTarget::MacOs | PlatformTarget::Linux => "git",
        };
        let custom_git_bin = custom_bin_dir.join(expected_git_name);
        fs::write(&custom_git_bin, b"#!/bin/sh\nexit 0\n").expect("write custom git stub");
        set_executable_permissions(&custom_git_bin).expect("set custom git executable");

        match current_platform() {
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let custom_bin_str = custom_bin_dir.to_string_lossy().into_owned();
                let ok_script = shell_dir.path().join("shell_ok.sh");
                let ok_body = format!(
                    "#!/bin/sh\nprintf '__TURRET_PATH_START__%s:/usr/bin:/bin__TURRET_PATH_END__\\n' \"{}\"\n",
                    custom_bin_str.replace('"', "\\\"")
                );
                fs::write(&ok_script, ok_body).expect("write ok shell script");
                set_executable_permissions(&ok_script).expect("chmod ok shell");

                let env_ok = EnvFixState::new();
                let status_ok = env_ok
                    .spawn_background_refresh_with_shell(Duration::from_secs(5), Some(ok_script))
                    .await
                    .expect("join ok shell refresh");
                assert_eq!(status_ok, EnvPathStatus::Ready);
                assert_eq!(env_ok.snapshot().status, EnvPathStatus::Ready);
                assert_eq!(
                    PathBuf::from(env_ok.resolve_git_program(None)),
                    custom_git_bin
                );

                let fail_script = shell_dir.path().join("shell_fail.sh");
                fs::write(&fail_script, "#!/bin/sh\necho 'mock shell failure' >&2\nexit 1\n")
                    .expect("write fail shell script");
                set_executable_permissions(&fail_script).expect("chmod fail shell");

                let env_fail = EnvFixState::new();
                let status_fail = env_fail
                    .spawn_background_refresh_with_shell(Duration::from_secs(5), Some(fail_script))
                    .await
                    .expect("join fail shell refresh");
                assert_eq!(status_fail, EnvPathStatus::Failed);
                assert_eq!(env_fail.snapshot().status, EnvPathStatus::Failed);
                assert!(!env_fail.snapshot().paths.is_empty());

                let slow_script = shell_dir.path().join("shell_slow.sh");
                fs::write(&slow_script, "#!/bin/sh\nsleep 5\n").expect("write slow shell script");
                set_executable_permissions(&slow_script).expect("chmod slow shell");

                let env_slow = EnvFixState::new();
                let slow_started = Instant::now();
                let status_slow = env_slow
                    .spawn_background_refresh_with_shell(
                        Duration::from_millis(80),
                        Some(slow_script),
                    )
                    .await
                    .expect("join slow shell refresh");
                assert_eq!(status_slow, EnvPathStatus::Fallback);
                assert_eq!(env_slow.snapshot().status, EnvPathStatus::Fallback);
                assert!(slow_started.elapsed() < Duration::from_secs(2));
                assert!(!env_slow.snapshot().paths.is_empty());
            }
            PlatformTarget::Windows => {
                let injected_dir = custom_bin_dir.clone();
                let env_ok = EnvFixState::new();
                let status_ok = env_ok
                    .spawn_background_refresh_with(Duration::from_secs(5), move || async move {
                        Ok(vec![injected_dir])
                    })
                    .await
                    .expect("join windows ok refresh");
                assert_eq!(status_ok, EnvPathStatus::Ready);
                assert_eq!(
                    PathBuf::from(env_ok.resolve_git_program(None)),
                    custom_git_bin
                );

                let env_fail = EnvFixState::new();
                let status_fail = env_fail
                    .spawn_background_refresh_with(Duration::from_secs(5), || async {
                        Err("mock windows shell failure".to_string())
                    })
                    .await
                    .expect("join windows fail refresh");
                assert_eq!(status_fail, EnvPathStatus::Failed);
                assert!(!env_fail.snapshot().paths.is_empty());

                let env_slow = EnvFixState::new();
                let status_slow = env_slow
                    .spawn_background_refresh_with(Duration::from_millis(50), || async {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        Ok(vec![])
                    })
                    .await
                    .expect("join windows slow refresh");
                assert_eq!(status_slow, EnvPathStatus::Fallback);
                assert!(!env_slow.snapshot().paths.is_empty());
            }
        }

        // 真实执行带空格工作目录与带空格参数
        let git_log_spec = runner.build_git_spec(
            None,
            &["log", "-1", "--format=%s"],
            Some(&spaced_dir),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let log_out = runner
            .run(&git_log_spec, None, Some(Duration::from_secs(10)))
            .await
            .expect("run git log in spaced dir");
        assert!(log_out.success);
        assert_eq!(log_out.stdout_lossy().trim(), "feat: add main entrypoint");

        // 运行时按宿主平台选择外壳，验证 stdout / stderr 严格分离与带空格参数保留（零 #[cfg]）
        let mut echo_spec = match current_platform() {
            PlatformTarget::Windows => build_git_command_spec(
                PlatformTarget::Windows,
                Some("cmd.exe"),
                &[
                    "/C",
                    "echo out:arg with spaces& echo err:err with spaces>&2",
                ],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            ),
            PlatformTarget::MacOs | PlatformTarget::Linux => build_git_command_spec(
                current_platform(),
                Some("sh"),
                &[
                    "-c",
                    "printf 'out:%s' \"$1\"; printf 'err:%s' \"$2\" >&2",
                    "_",
                    "arg with spaces",
                    "err with spaces",
                ],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            ),
        };
        echo_spec.cwd = Some(spaced_dir.to_string_lossy().into_owned());
        let echo_out = runner
            .run(&echo_spec, None, Some(Duration::from_secs(10)))
            .await
            .expect("run stdout/stderr separation check");
        assert!(echo_out.success);
        assert_eq!(echo_out.stdout_lossy().trim_end(), "out:arg with spaces");
        assert_eq!(echo_out.stderr_lossy().trim_end(), "err:err with spaces");
    });
}

#[test]
fn wave_10a_process_tree_cancellation_kills_grandchild_and_drains_pipes() {
    match current_platform() {
        PlatformTarget::MacOs | PlatformTarget::Linux => {}
        PlatformTarget::Windows => return,
    }

    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state);
    let temp_dir = ExclusiveTempDir::new_or_panic("turret-10a-cancel");
    let pid_file_raw = temp_dir.path().join("grandchild-raw.pid");
    let pid_file_err = temp_dir.path().join("grandchild-err.pid");

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let cancel_raw = CancellationToken::new();
        let watcher_cancel = cancel_raw.clone();
        let watcher_pid_file = pid_file_raw.clone();
        let watcher = tokio::spawn(async move {
            wait_for_pid_file_and_cancel(&watcher_pid_file, &watcher_cancel).await
        });

        let pid_arg_raw = pid_file_raw.to_string_lossy().into_owned();
        let raw_spec = build_git_command_spec(
            current_platform(),
            Some("sh"),
            &[
                "-c",
                "sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; wait",
                "_",
                &pid_arg_raw,
            ],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );

        let started = Instant::now();
        let raw_output = runner
            .run_raw(&raw_spec, Some(&cancel_raw), Some(Duration::from_secs(15)))
            .await
            .expect("run_raw returns cancelled output");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "process-tree cancellation must not wait for 30s grandchild"
        );
        assert!(raw_output.cancelled);
        assert!(!raw_output.timed_out);

        let grandchild_pid = watcher.await.expect("join pid watcher");
        assert!(
            grandchild_pid > 0,
            "grandchild pid must be observed alive before cancel"
        );
        let exited = wait_until_process_exits(grandchild_pid).await;
        assert!(
            exited,
            "grandchild pid {grandchild_pid} should be terminated after process-tree cancellation"
        );

        // 验证 runner.run 在取消时返回 AppErrorCode::Cancelled 且清理孙进程
        let cancel_err = CancellationToken::new();
        let err_watcher_cancel = cancel_err.clone();
        let err_watcher_pid_file = pid_file_err.clone();
        let err_watcher = tokio::spawn(async move {
            wait_for_pid_file_and_cancel(&err_watcher_pid_file, &err_watcher_cancel).await
        });

        let pid_arg_err = pid_file_err.to_string_lossy().into_owned();
        let err_spec = build_git_command_spec(
            current_platform(),
            Some("sh"),
            &[
                "-c",
                "sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; wait",
                "_",
                &pid_arg_err,
            ],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );

        let err = runner
            .run(&err_spec, Some(&cancel_err), Some(Duration::from_secs(15)))
            .await
            .expect_err("runner.run must return Cancelled error");
        assert_eq!(err.code, AppErrorCode::Cancelled);
        assert!(err.retryable);

        let err_grandchild_pid = err_watcher.await.expect("join err pid watcher");
        assert!(
            err_grandchild_pid > 0,
            "second grandchild pid must be observed alive before cancel"
        );
        let err_exited = wait_until_process_exits(err_grandchild_pid).await;
        assert!(
            err_exited,
            "second grandchild pid {err_grandchild_pid} should be terminated after cancel"
        );
    });
}

#[test]
fn wave_10a_detached_pgid_descendant_is_killed_on_cancel() {
    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state);
    let temp_dir = ExclusiveTempDir::new_or_panic("turret-10a-detached-pgid");
    let pid_file = temp_dir.path().join("detached.pid");
    let root_done_file = temp_dir.path().join("root.done");
    let pid_file_str = pid_file.to_string_lossy().into_owned();
    let root_done_str = root_done_file.to_string_lossy().into_owned();

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args([
            "-c",
            "if command -v python3 >/dev/null 2>&1; then \
               python3 -c 'import os, sys, time; os.setsid(); p = sys.argv[1]; \
               open(p + \".tmp\", \"w\").write(str(os.getpid()) + \"\\n\"); \
               os.replace(p + \".tmp\", p); \
               sys.stdout.write(str(os.getpid()) + \"\\n\"); sys.stdout.flush(); \
               time.sleep(30)' \"$1\" & \
             elif command -v perl >/dev/null 2>&1; then \
               perl -MPOSIX -e 'POSIX::setsid(); my $p=$ARGV[0]; \
               open my $fh, \">\", \"$p.tmp\"; print $fh \"$$\\n\"; close $fh; \
               rename \"$p.tmp\", $p; $|=1; print \"$$\\n\"; sleep 30' \"$1\" & \
             else \
               set -m; \
               sh -c 'printf \"%s\\n\" \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
               printf \"%s\\n\" \"$$\"; exec sleep 30' _ \"$1\" & \
             fi; \
             printf 'done\\n' > \"$2\"; exit 0",
            "_",
            &pid_file_str,
            &root_done_str,
        ]);

        let cancel = CancellationToken::new();
        let runner_clone = runner.clone();
        let cancel_clone = cancel.clone();
        let task = tokio::spawn(async move {
            runner_clone
                .run_command_raw(cmd, Some(&cancel_clone), Some(Duration::from_secs(15)))
                .await
        });

        let mut detached_pid: Option<u32> = None;
        for _ in 0..150 {
            if root_done_file.exists() {
                if let Ok(raw) = fs::read_to_string(&pid_file) {
                    if let Ok(pid) = raw.trim().parse::<u32>() {
                        if pid > 0 && is_process_alive(pid) {
                            detached_pid = Some(pid);
                            break;
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let detached_pid =
            detached_pid.expect("detached-PGID descendant PID must be observed alive");
        assert!(is_process_alive(detached_pid));

        // 留出短暂窗口确保根进程已先行退出，再触发整树取消
        tokio::time::sleep(Duration::from_millis(40)).await;
        let started = Instant::now();
        cancel.cancel();

        let output = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("detached-PGID cancellation must converge promptly")
            .expect("join runner task")
            .expect("run_command_raw returns Ok on cancellation");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "detached-PGID cancellation took too long: {:?}",
            started.elapsed()
        );
        assert!(output.cancelled);
        assert!(!output.success);

        let exited = wait_until_process_exits(detached_pid).await;
        assert!(
            exited,
            "detached-PGID descendant pid {detached_pid} must be terminated after cancel"
        );
    });
}

#[test]
fn wave_10a_posix_setsid_cleared_env_orphan_holding_pipe_is_not_confirmed_exited() {
    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state);
    let temp_dir = ExclusiveTempDir::new_or_panic("turret-10a-setsid-env-clear");
    let helper_py = temp_dir.path().join("orphan_helper.py");
    let root_pid_file = temp_dir.path().join("root.pid");
    let orphan_pid_file = temp_dir.path().join("orphan.pid");
    let setup_err_file = temp_dir.path().join("setup.err");

    // 脱组孤儿脚本：校验自身为独立会话/进程组领导者且已清除 TURRET_* 环境变量，写 PID 后持管休眠
    fs::write(
        &helper_py,
        concat!(
            "import os, sys, time\n",
            "pid_path = sys.argv[1]\n",
            "err_path = sys.argv[2]\n",
            "pid = os.getpid()\n",
            "if os.getpgid(0) != pid or os.getsid(0) != pid:\n",
            "    with open(err_path + '.tmp', 'w') as ef:\n",
            "        ef.write(f'orphan not setsid leader: pid={pid} pgid={os.getpgid(0)} sid={os.getsid(0)}\\n')\n",
            "    os.replace(err_path + '.tmp', err_path)\n",
            "    sys.exit(2)\n",
            "if any(k.startswith('TURRET_') for k in os.environ):\n",
            "    with open(err_path + '.tmp', 'w') as ef:\n",
            "        ef.write('orphan still inherited TURRET_* env vars\\n')\n",
            "    os.replace(err_path + '.tmp', err_path)\n",
            "    sys.exit(3)\n",
            "with open(pid_path + '.tmp', 'w') as f:\n",
            "    f.write(str(pid) + '\\n')\n",
            "os.replace(pid_path + '.tmp', pid_path)\n",
            "time.sleep(1.2)\n",
        ),
    )
    .expect("write python orphan helper");

    let helper_py_str = helper_py.to_string_lossy().into_owned();
    let root_pid_str = root_pid_file.to_string_lossy().into_owned();
    let orphan_pid_str = orphan_pid_file.to_string_lossy().into_owned();
    let setup_err_str = setup_err_file.to_string_lossy().into_owned();

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 优先使用 python3 (os.setsid + env={}) 或 perl (POSIX::setsid + %ENV=()) 调用真实 setsid()，
        // 绝不静默回退到不可靠的 set -m；缺失全部 setsid 工具时写入明确诊断并失败退出
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args([
            "-c",
            "printf '%s\\n' \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; \
             if command -v python3 >/dev/null 2>&1; then \
               python3 -c 'import os, sys; os.setsid(); os.getsid(0) == os.getpid() or sys.exit(2); os.execve(sys.executable, [sys.executable, sys.argv[1], sys.argv[2], sys.argv[3]], {})' \"$2\" \"$3\" \"$4\" & \
             elif command -v perl >/dev/null 2>&1; then \
               perl -MPOSIX -e 'my $sid = POSIX::setsid(); die \"setsid failed: $!\" unless defined($sid) && $sid == $$; %ENV = (); exec $^X, \"-e\", q{use POSIX; my ($p, $e) = @ARGV; if (POSIX::getpgrp() != $$ || exists($ENV{TURRET_PROCESS_TREE_ID}) || exists($ENV{TURRET_PROCESS_TREE_NONCE})) { open my $ef, \">\", \"$e.tmp\"; print $ef \"perl orphan not detached or env not cleared\\n\"; close $ef; rename \"$e.tmp\", $e; exit 2; } open my $fh, \">\", \"$p.tmp\" or die $!; print $fh \"$$\\n\"; close $fh; rename \"$p.tmp\", $p or die $!; select(undef, undef, undef, 1.2)}, $ARGV[0], $ARGV[1] or die \"exec failed: $!\"' \"$3\" \"$4\" & \
             elif command -v setsid >/dev/null 2>&1; then \
               setsid env -i /bin/sh -c 'printf \"%s\\n\" \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && exec sleep 2' _ \"$3\" & \
             else \
               printf 'POSIX setsid orphan test requires python3, perl, or setsid to create a detached session\\n' > \"$4.tmp\" && mv \"$4.tmp\" \"$4\"; \
               exit 127; \
             fi; \
             exit 0",
            "_",
            &root_pid_str,
            &helper_py_str,
            &orphan_pid_str,
            &setup_err_str,
        ]);

        let cancel = CancellationToken::new();
        let runner_clone = runner.clone();
        let cancel_clone = cancel.clone();
        let task = tokio::spawn(async move {
            runner_clone
                .run_command_raw(cmd, Some(&cancel_clone), Some(Duration::from_secs(15)))
                .await
        });

        let mut observed_root_pid: Option<u32> = None;
        let mut observed_orphan_pid: Option<u32> = None;
        for _ in 0..150 {
            if let Ok(setup_err) = fs::read_to_string(&setup_err_file) {
                let trimmed = setup_err.trim();
                if !trimmed.is_empty() {
                    panic!("setsid cleared-env orphan setup failed: {trimmed}");
                }
            }
            if observed_root_pid.is_none() {
                observed_root_pid = fs::read_to_string(&root_pid_file)
                    .ok()
                    .and_then(|raw| raw.trim().parse::<u32>().ok())
                    .filter(|&pid| pid > 0);
            }
            if observed_orphan_pid.is_none() {
                observed_orphan_pid = fs::read_to_string(&orphan_pid_file)
                    .ok()
                    .and_then(|raw| raw.trim().parse::<u32>().ok())
                    .filter(|&pid| pid > 0 && is_process_alive(pid));
            }
            if observed_root_pid.is_some() && observed_orphan_pid.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let root_pid = observed_root_pid.expect("root shell PID must be observed");
        let orphan_pid =
            observed_orphan_pid.expect("setsid + cleared-env orphan PID must be observed alive");
        assert_ne!(
            orphan_pid, root_pid,
            "detached orphan pid must differ from root shell pid"
        );

        // 轮询确认根进程已真实退出并被 run_command_raw 的 child.wait() 收割，绝不靠固定 sleep 猜测
        let root_exited = wait_until_process_exits_within(root_pid, Duration::from_secs(2)).await;
        assert!(
            root_exited,
            "root process pid {root_pid} must genuinely exit before triggering cancellation"
        );
        assert!(
            is_process_alive(orphan_pid),
            "setsid + cleared-env orphan pid {orphan_pid} must still be alive holding pipes before cancel"
        );

        cancel.cancel();

        let err = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("run_command_raw cancellation must converge promptly")
            .expect("join runner task")
            .expect_err("untracked orphan holding pipe must not yield Ok");
        assert_eq!(err.code, AppErrorCode::IoError);

        // 精确校验 env_fix.rs 透传的 platform.rs ExitUnconfirmed 管道未 EOF 诊断，绝不做宽泛模糊匹配
        let expected_prefix = format!(
            "Failed to terminate process tree for '/bin/sh': POSIX process tree pid {root_pid} exit unconfirmed: all tracked processes exited, but stdout/stderr pipes did not reach EOF within "
        );
        assert!(
            err.message.starts_with(&expected_prefix),
            "expected precise ExitUnconfirmed pipe-EOF prefix '{expected_prefix}', got: {}",
            err.message
        );
        assert!(
            err.message.contains(
                "(stdout_eof=false, stderr_eof=false, untracked descendants may still hold pipes)"
            ),
            "expected stdout_eof=false & stderr_eof=false diagnostic detail, got: {}",
            err.message
        );

        let exited = wait_until_process_exits_within(orphan_pid, Duration::from_secs(3)).await;
        assert!(
            exited,
            "short-lived orphan pid {orphan_pid} must exit within 3s"
        );
    });
}

#[test]
fn wave_10a_fixture_repo_rejects_boundary_escapes_and_leaf_symlinks() {
    // 反例 A：夹具仓内 child/.git 指向外部哨兵仓 S，-C child 写操作必须被拒绝且不污染 S
    let sentinel = FixtureRepo::normal_repo(10_021);
    let repo = FixtureRepo::normal_repo(10_022);

    let child_dir = repo.path().join("child");
    fs::create_dir_all(&child_dir).expect("create child dir inside fixture");
    let sentinel_git = sentinel.path().join(".git");
    fs::write(
        child_dir.join(".git"),
        format!("gitdir: {}\n", sentinel_git.display()),
    )
    .expect("write adversarial child/.git pointer");

    let err_a = repo
        .try_git_command(&["-C", "child", "config", "--local", "test.marker", "1"])
        .expect_err("-C child pointing to external sentinel repo must be rejected");
    assert!(!err_a.is_empty());

    let err_a_attached = repo
        .try_git_command(&["-Cchild", "config", "--local", "test.marker", "1"])
        .expect_err("-Cchild pointing to external sentinel repo must be rejected");
    assert!(!err_a_attached.is_empty());

    let sentinel_marker = sentinel
        .git_command(&["config", "--local", "--get", "test.marker"])
        .output()
        .expect("query sentinel test.marker");
    assert!(
        !sentinel_marker.status.success() && sentinel_marker.stdout.is_empty(),
        "external sentinel repo config test.marker must remain unset"
    );

    // 反例 B：子命令路径与全局配置越界全部被拒绝，且外部目标未创建或未被修改
    let ext_dir = ExclusiveTempDir::new_or_panic("turret-10a-p002-external");
    let ext_template = ext_dir.path().join("ext_template");
    let ext_file = ext_dir.path().join("ext.gitconfig");
    let ext_file_bytes = b"[sentinel]\n\tuntouched = true\n";
    fs::write(&ext_file, ext_file_bytes).expect("write external sentinel gitconfig");
    let ext_hooks = ext_dir.path().join("ext_hooks");
    let ext_archive = ext_dir.path().join("ext_archive.tar");
    let ext_bundle = ext_dir.path().join("ext.bundle");
    let ext_patch_dir = ext_dir.path().join("ext_patches");
    let ext_clone_dir = ext_dir.path().join("ext_clone");
    let ext_wt_dir = ext_dir.path().join("ext_worktree");

    let ext_template_str = ext_template.to_string_lossy().into_owned();
    let ext_file_str = ext_file.to_string_lossy().into_owned();
    let ext_hooks_cfg = format!("core.hooksPath={}", ext_hooks.to_string_lossy());
    let ext_archive_str = ext_archive.to_string_lossy().into_owned();
    let ext_bundle_str = ext_bundle.to_string_lossy().into_owned();
    let ext_patch_str = ext_patch_dir.to_string_lossy().into_owned();
    let ext_clone_str = ext_clone_dir.to_string_lossy().into_owned();
    let ext_wt_str = ext_wt_dir.to_string_lossy().into_owned();

    let forbidden_cases: Vec<Vec<&str>> = vec![
        vec!["init", "--template=", &ext_template_str],
        vec!["init", "--template", &ext_template_str],
        vec!["config", "--file", &ext_file_str, "test.k", "1"],
        vec!["config", "--global", "test.k", "1"],
        vec!["-c", &ext_hooks_cfg, "status"],
        vec!["archive", "-o", &ext_archive_str, "HEAD"],
        vec!["bundle", "create", &ext_bundle_str, "HEAD"],
        vec!["format-patch", "-1", "-o", &ext_patch_str],
        vec!["clone", ".", &ext_clone_str],
        vec!["worktree", "add", "--orphan", &ext_wt_str],
    ];
    for args in &forbidden_cases {
        assert!(
            repo.try_git_command(args).is_err(),
            "expected boundary rejection for git args: {:?}",
            args
        );
    }

    assert!(!ext_template.exists(), "ext_template must not be created");
    assert_eq!(
        fs::read(&ext_file).expect("read ext_file"),
        ext_file_bytes,
        "ext.gitconfig must remain unmodified"
    );
    assert!(!ext_hooks.exists(), "ext_hooks must not be created");
    assert!(!ext_archive.exists(), "ext_archive must not be created");
    assert!(!ext_bundle.exists(), "ext_bundle must not be created");
    assert!(!ext_patch_dir.exists(), "ext_patch_dir must not be created");
    assert!(!ext_clone_dir.exists(), "ext_clone_dir must not be created");
    assert!(!ext_wt_dir.exists(), "ext_wt_dir must not be created");

    // 末级符号链接写入拒绝（POSIX 通过 ln -s 构造，无 #[cfg] 与 std::os::unix::*）
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let ext_leaf_sentinel = ext_dir.path().join("leaf_sentinel.txt");
        let leaf_sentinel_bytes = b"external-leaf-sentinel-bytes\n";
        fs::write(&ext_leaf_sentinel, leaf_sentinel_bytes).expect("write external leaf sentinel");
        let ext_dangling_target = ext_dir.path().join("dangling_target.txt");

        let link_inside = repo.path().join("escape_leaf.txt");
        let dangling_inside = repo.path().join("dangling_leaf.txt");

        let ln_real = std::process::Command::new("ln")
            .arg("-s")
            .arg(&ext_leaf_sentinel)
            .arg(&link_inside)
            .status()
            .expect("invoke ln -s for leaf sentinel");
        assert!(ln_real.success(), "ln -s leaf sentinel failed");

        let ln_dangling = std::process::Command::new("ln")
            .arg("-s")
            .arg(&ext_dangling_target)
            .arg(&dangling_inside)
            .status()
            .expect("invoke ln -s for dangling sentinel");
        assert!(ln_dangling.success(), "ln -s dangling sentinel failed");

        assert!(
            repo.try_write_repo_file("escape_leaf.txt", b"poisoned\n")
                .is_err(),
            "try_write_repo_file must reject leaf symlink pointing outside repo"
        );
        assert!(
            repo.try_write_repo_file("dangling_leaf.txt", b"poisoned\n")
                .is_err(),
            "try_write_repo_file must reject dangling leaf symlink pointing outside repo"
        );
        assert_eq!(
            fs::read(&ext_leaf_sentinel).expect("read external leaf sentinel after write"),
            leaf_sentinel_bytes
        );
        assert!(
            !ext_dangling_target.exists(),
            "dangling symlink target must not be created"
        );
    }

    // 祖先路径符号链接回归（如 macOS /var -> private/var）：夹具根内绝对路径必须放行且可执行，父级越界必须拒绝
    let inside_via_root = repo.root_dir().join("inside_via_root.gitconfig");
    let inside_via_root_str = inside_via_root.to_string_lossy().into_owned();
    let mut inside_cmd = repo
        .try_git_command(&["config", "--file", &inside_via_root_str, "test.inside", "1"])
        .expect("path inside repo.root_dir() via ancestor symlink must be allowed");
    let inside_out = inside_cmd
        .output()
        .expect("execute git config --file inside_via_root");
    assert!(
        inside_out.status.success(),
        "git config --file inside_via_root failed: {}",
        String::from_utf8_lossy(&inside_out.stderr)
    );
    assert!(inside_via_root.is_file());

    let outside_via_parent = repo
        .root_dir()
        .parent()
        .expect("fixture root_dir has parent")
        .join("outside_via_parent.gitconfig");
    let outside_via_parent_str = outside_via_parent.to_string_lossy().into_owned();
    assert!(
        repo.try_git_command(&[
            "config",
            "--file",
            &outside_via_parent_str,
            "test.outside",
            "1",
        ])
        .is_err(),
        "path under repo.root_dir().parent() must be rejected"
    );
    assert!(!outside_via_parent.exists());
}

fn snapshot_dir_tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn collect(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(dir).expect("read snapshot dir") {
            let entry = entry.expect("read snapshot dir entry");
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip snapshot base")
                .to_path_buf();
            let file_type = entry.file_type().expect("read snapshot entry file type");
            if file_type.is_dir() {
                out.insert(rel, None);
                collect(base, &path, out);
            } else if file_type.is_file() {
                let bytes = fs::read(&path).expect("read snapshot file");
                out.insert(rel, Some(bytes));
            }
        }
    }

    let mut out = BTreeMap::new();
    collect(root, root, &mut out);
    out
}

#[test]
fn wave_10a_fixture_repo_rejects_init_reinit_option_abbrevs_and_format_output_dir() {
    let sentinel = FixtureRepo::normal_repo(10_031);
    let repo = FixtureRepo::normal_repo(10_032);
    let ext_dir = ExclusiveTempDir::new_or_panic("turret-10a-p002-r4-external");

    // 1. -C child init --template= --shared=group（child/.git 指向外部哨兵仓 S）必须拦截且不修改 S
    let child_dir = repo.path().join("child");
    fs::create_dir_all(&child_dir).expect("create child dir inside fixture");
    let sentinel_git = sentinel.path().join(".git");
    fs::write(
        child_dir.join(".git"),
        format!("gitdir: {}\n", sentinel_git.display()),
    )
    .expect("write adversarial child/.git pointer for init reinit test");

    let sentinel_config_path = sentinel_git.join("config");
    let sentinel_config_before =
        fs::read(&sentinel_config_path).expect("read sentinel .git/config before");
    let sentinel_config_mtime_before = fs::metadata(&sentinel_config_path)
        .and_then(|meta| meta.modified())
        .expect("read sentinel .git/config mtime before");
    let sentinel_git_tree_before = snapshot_dir_tree(&sentinel_git);
    assert!(!sentinel_git_tree_before.is_empty());

    let err_reinit = repo
        .try_git_command(&["-C", "child", "init", "--template=", "--shared=group"])
        .expect_err("-C child init pointing to external sentinel repo S must be rejected");
    assert!(
        err_reinit.contains("--git-dir") && err_reinit.contains("escaped fixture root"),
        "expected external --git-dir boundary rejection for -C child init, got: {err_reinit}"
    );

    let sentinel_config_after =
        fs::read(&sentinel_config_path).expect("read sentinel .git/config after");
    let sentinel_config_mtime_after = fs::metadata(&sentinel_config_path)
        .and_then(|meta| meta.modified())
        .expect("read sentinel .git/config mtime after");
    let sentinel_git_tree_after = snapshot_dir_tree(&sentinel_git);
    assert_eq!(
        sentinel_config_after, sentinel_config_before,
        "external sentinel .git/config bytes must remain unchanged"
    );
    assert_eq!(
        sentinel_config_mtime_after, sentinel_config_mtime_before,
        "external sentinel .git/config mtime must remain unchanged"
    );
    assert_eq!(
        sentinel_git_tree_after, sentinel_git_tree_before,
        "external sentinel .git directory contents must remain completely unchanged"
    );

    let shared_repo_out = sentinel
        .git_command(&["config", "--local", "--get", "core.sharedRepository"])
        .output()
        .expect("query sentinel core.sharedRepository");
    assert!(
        !shared_repo_out.status.success() && shared_repo_out.stdout.is_empty(),
        "external sentinel core.sharedRepository must remain unset"
    );

    // 正向防误杀验证：夹具根内全新空子目录合法执行 git init --template= 必须继续放行
    let fresh_repo_dir = repo.root_dir().join("fresh_subrepo");
    fs::create_dir_all(&fresh_repo_dir).expect("create fresh empty dir inside fixture root");
    let fresh_init_out = repo
        .try_git_command_in(&fresh_repo_dir, &["init", "--template="])
        .expect("legitimate git init inside fresh fixture root dir must succeed")
        .output()
        .expect("execute legitimate git init in fresh fixture dir");
    assert!(
        fresh_init_out.status.success(),
        "legitimate git init failed: {}",
        String::from_utf8_lossy(&fresh_init_out.stderr)
    );
    assert!(fresh_repo_dir.join(".git").exists());

    // 2. config --fil=<外部配置文件>（Git 长选项前缀缩写）必须拦截且外部文件未被修改/创建
    let ext_existing_cfg = ext_dir.path().join("ext_abbrev_existing.gitconfig");
    let ext_existing_bytes = b"[sentinel]\n\tabbrev_untouched = true\n";
    fs::write(&ext_existing_cfg, ext_existing_bytes)
        .expect("write external existing gitconfig for abbreviation test");
    let ext_new_cfg = ext_dir.path().join("ext_abbrev_new.gitconfig");
    let ext_existing_arg = format!("--fil={}", ext_existing_cfg.to_string_lossy());
    let ext_new_arg = format!("--fil={}", ext_new_cfg.to_string_lossy());
    let ext_new_str = ext_new_cfg.to_string_lossy().into_owned();

    let err_fil_existing = repo
        .try_git_command(&["config", &ext_existing_arg, "test.marker", "1"])
        .expect_err("config --fil=<existing external file> must be rejected");
    assert!(
        err_fil_existing.contains("config --file=") && err_fil_existing.contains("escaped root"),
        "expected config --file= boundary rejection for --fil=, got: {err_fil_existing}"
    );

    let err_fil_new = repo
        .try_git_command(&["config", &ext_new_arg, "test.marker", "1"])
        .expect_err("config --fil=<new external file> must be rejected");
    assert!(
        err_fil_new.contains("config --file=") && err_fil_new.contains("escaped root"),
        "expected config --file= boundary rejection for --fil= new file, got: {err_fil_new}"
    );

    let err_fil_split = repo
        .try_git_command(&["config", "--fil", &ext_new_str, "test.marker", "1"])
        .expect_err("config --fil <new external file> must be rejected");
    assert!(
        err_fil_split.contains("config --file") && err_fil_split.contains("escaped root"),
        "expected config --file boundary rejection for --fil split arg, got: {err_fil_split}"
    );

    assert_eq!(
        fs::read(&ext_existing_cfg).expect("read external existing gitconfig after"),
        ext_existing_bytes,
        "external gitconfig must remain unmodified after rejected --fil= write"
    );
    assert!(
        !ext_new_cfg.exists(),
        "external gitconfig must not be created after rejected --fil write"
    );

    // 3. -c format.outputDirectory=<外部目录> format-patch -1 HEAD 必须拦截且外部目录未被创建
    let ext_c_dir = ext_dir.path().join("ext_format_patch_c");
    let ext_c_kv = format!("format.outputDirectory={}", ext_c_dir.to_string_lossy());
    let ext_c_attached = format!("-c{ext_c_kv}");

    let err_c_patch = repo
        .try_git_command(&["-c", &ext_c_kv, "format-patch", "-1", "HEAD"])
        .expect_err("-c format.outputDirectory=<external> format-patch must be rejected");
    assert!(
        err_c_patch.contains("config format.outputdirectory")
            && err_c_patch.contains("escaped root"),
        "expected format.outputdirectory boundary rejection for -c, got: {err_c_patch}"
    );

    let err_c_attached = repo
        .try_git_command(&[&ext_c_attached, "format-patch", "-1", "HEAD"])
        .expect_err("-cformat.outputDirectory=<external> format-patch must be rejected");
    assert!(
        err_c_attached.contains("config format.outputdirectory")
            && err_c_attached.contains("escaped root"),
        "expected format.outputdirectory boundary rejection for attached -c, got: {err_c_attached}"
    );
    assert!(
        !ext_c_dir.exists(),
        "external format.outputDirectory must not be created via -c"
    );

    // 4. --config-env=format.outputDirectory=OUT format-patch -1 HEAD 必须直接拒绝受保护键且外部目录未被创建
    let ext_patch_env_dir = ext_dir.path().join("ext_format_patch_env");
    let expected_cfg_env_err =
        "git --config-env is forbidden for protected config key 'format.outputdirectory'";

    let err_cfg_env_eq = repo
        .try_git_command(&[
            "--config-env=format.outputDirectory=OUT",
            "format-patch",
            "-1",
            "HEAD",
        ])
        .expect_err("--config-env=format.outputDirectory=OUT format-patch must be rejected");
    assert_eq!(
        err_cfg_env_eq, expected_cfg_env_err,
        "expected direct protected-key rejection for --config-env="
    );

    let err_cfg_env_split = repo
        .try_git_command(&[
            "--config-env",
            "format.outputDirectory=OUT",
            "format-patch",
            "-1",
            "HEAD",
        ])
        .expect_err("--config-env format.outputDirectory=OUT format-patch must be rejected");
    assert_eq!(
        err_cfg_env_split, expected_cfg_env_err,
        "expected direct protected-key rejection for split --config-env"
    );

    let err_cfg_env_abbrev = repo
        .try_git_command(&[
            "--config-e=format.outputDirectory=OUT",
            "format-patch",
            "-1",
            "HEAD",
        ])
        .expect_err("abbreviated --config-e=format.outputDirectory=OUT must be rejected");
    assert_eq!(
        err_cfg_env_abbrev, expected_cfg_env_err,
        "expected direct protected-key rejection for abbreviated --config-e="
    );

    // 若当前进程已存在常用目录环境变量，同步验证即使引用已定义变量也同样直接拒绝（不修改全局进程环境）
    let candidate_env_vars = [
        "CARGO_MANIFEST_DIR",
        "HOME",
        "USERPROFILE",
        "TMPDIR",
        "TEMP",
        "PATH",
    ];
    if let Some(existing_var) = candidate_env_vars
        .into_iter()
        .find(|var| std::env::var_os(var).is_some())
    {
        let cfg_env_defined = format!("--config-env=format.outputDirectory={existing_var}");
        let err_cfg_env_defined = repo
            .try_git_command(&[&cfg_env_defined, "format-patch", "-1", "HEAD"])
            .expect_err("--config-env referencing an existing env var must still be rejected");
        assert_eq!(
            err_cfg_env_defined, expected_cfg_env_err,
            "expected direct protected-key rejection even when env var {existing_var} is set"
        );
    }

    assert!(
        !ext_patch_env_dir.exists(),
        "external format.outputDirectory must not be created via --config-env"
    );
}

struct BystanderProcessGuard {
    child: Option<std::process::Child>,
    pid: u32,
    cleaned: bool,
}

impl BystanderProcessGuard {
    fn new(child: std::process::Child) -> Self {
        let pid = child.id();
        Self {
            child: Some(child),
            pid,
            cleaned: false,
        }
    }

    /// 轮询旁观子进程真实退出态（仅 `Ok(None)` 表明进程仍在运行且未进入僵尸态）
    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Err(std::io::Error::other("bystander child already cleaned up")),
        }
    }

    /// 严格一次性幂等清理：仅首次调用终止旁观进程组并回收子进程，随后清空 `pid` 与 `child`
    fn cleanup(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        let pid = std::mem::take(&mut self.pid);
        if pid > 1 {
            let pgid_arg = format!("-{pid}");
            let pid_arg = pid.to_string();
            let _ = std::process::Command::new("/bin/sh")
                .args([
                    "-c",
                    "kill -KILL \"$1\" \"$2\" 2>/dev/null || true",
                    "_",
                    &pgid_arg,
                    &pid_arg,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for BystanderProcessGuard {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[test]
fn wave_10a_posix_bystander_with_argv_decoy_survives_cancellation() {
    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state);
    let temp_dir = ExclusiveTempDir::new_or_panic("turret-10a-bystander-decoy");
    let tree_tokens_file = temp_dir.path().join("supervised.tree_tokens");
    let bystander_pid_file = temp_dir.path().join("bystander.pid");
    let term_marker_file = temp_dir.path().join("bystander.term_marker");
    let tree_tokens_file_str = tree_tokens_file.to_string_lossy().into_owned();
    let bystander_pid_file_str = bystander_pid_file.to_string_lossy().into_owned();
    let term_marker_file_str = term_marker_file.to_string_lossy().into_owned();

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let mut supervised_cmd = std::process::Command::new("/bin/sh");
        supervised_cmd.args([
            "-c",
            "printf '%s\\n%s\\n' \"$TURRET_PROCESS_TREE_ID\" \"$TURRET_PROCESS_TREE_NONCE\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && exec sleep 30",
            "_",
            &tree_tokens_file_str,
        ]);

        let cancel = CancellationToken::new();
        let runner_clone = runner.clone();
        let cancel_clone = cancel.clone();
        let cmd_timeout = Duration::from_secs(15);
        let task = tokio::spawn(async move {
            runner_clone
                .run_command_raw(supervised_cmd, Some(&cancel_clone), Some(cmd_timeout))
                .await
        });

        let mut observed_tokens: Option<(String, String)> = None;
        for _ in 0..150 {
            if let Ok(raw) = fs::read_to_string(&tree_tokens_file) {
                let mut lines = raw.lines().map(str::trim);
                if let Some((id, nonce)) = lines
                    .next()
                    .zip(lines.next())
                    .filter(|(id, nonce)| !id.is_empty() && !nonce.is_empty())
                {
                    observed_tokens = Some((id.to_string(), nonce.to_string()));
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (tree_id, tree_nonce) = observed_tokens
            .expect("supervised must write TURRET_PROCESS_TREE_ID and TURRET_PROCESS_TREE_NONCE");
        let decoy_id_arg = format!("TURRET_PROCESS_TREE_ID={tree_id}");
        let decoy_nonce_arg = format!("TURRET_PROCESS_TREE_NONCE={tree_nonce}");

        // 旁观进程显式移除监管环境变量，仅在 argv 携带双令牌诱饵，并安装 SIGTERM trap 写标记文件以直接检测误发 TERM
        let mut bystander_cmd = std::process::Command::new("/bin/sh");
        prepare_process_group(&mut bystander_cmd);
        bystander_cmd
            .env_remove("TURRET_PROCESS_TREE_ID")
            .env_remove("TURRET_PROCESS_TREE_NONCE")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .args([
                "-c",
                "term_marker=\"$2\"; \
                 spid=\"\"; \
                 trap 'printf \"TERM\\n\" > \"$term_marker\"; if [ -n \"$spid\" ]; then kill \"$spid\" 2>/dev/null || true; fi; exit 0' TERM; \
                 sleep 30 & \
                 spid=$!; \
                 printf '%s\\n' \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; \
                 wait \"$spid\"",
                "_",
                &bystander_pid_file_str,
                &term_marker_file_str,
                &decoy_id_arg,
                &decoy_nonce_arg,
            ]);

        let bystander_child = bystander_cmd.spawn().expect("spawn bystander process");
        let bystander_pid = bystander_child.id();
        let mut bystander_guard = BystanderProcessGuard::new(bystander_child);

        let mut bystander_ready = false;
        for _ in 0..150 {
            let early_exit = bystander_guard
                .try_wait()
                .expect("poll bystander child before cancellation");
            assert!(
                early_exit.is_none(),
                "bystander pid {bystander_pid} exited prematurely before cancellation: {early_exit:?}"
            );
            let observed_pid = fs::read_to_string(&bystander_pid_file)
                .ok()
                .and_then(|raw| raw.trim().parse::<u32>().ok());
            if observed_pid == Some(bystander_pid) {
                bystander_ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            bystander_ready,
            "bystander process pid {bystander_pid} must be ready before cancellation"
        );

        cancel.cancel();

        let output = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("supervised cancellation must converge promptly")
            .expect("join supervised runner task")
            .expect("run_command_raw returns Ok on cancellation");
        assert!(output.cancelled);
        assert!(!output.success);

        // 直接调用 Child::try_wait() 严格断言返回 Ok(None)，彻底杜绝 kill(pid, 0) 对僵尸进程的假阳性
        let bystander_status = bystander_guard
            .try_wait()
            .expect("try_wait bystander child after cancellation");
        assert!(
            bystander_status.is_none(),
            "unrelated bystander pid {bystander_pid} with argv decoy must survive cancellation (try_wait={bystander_status:?})"
        );
        assert!(
            !term_marker_file.exists(),
            "unrelated bystander pid {bystander_pid} must not receive SIGTERM (marker {} exists)",
            term_marker_file.display()
        );

        bystander_guard.cleanup();
        assert!(
            bystander_guard.cleaned && bystander_guard.pid == 0 && bystander_guard.child.is_none(),
            "bystander guard cleanup must mark cleaned=true and clear pid/child"
        );
        // 再次调用 cleanup 必须保持严格幂等空操作，Drop 时同样不再向已退出的旧 PID/PGID 发送强杀信号
        bystander_guard.cleanup();
        assert!(
            wait_until_process_exits_within(bystander_pid, Duration::from_secs(2)).await,
            "bystander pid {bystander_pid} must exit cleanly during teardown"
        );
    });
}

#[test]
fn wave_10a_git_state_probe_covers_all_seven_states_and_linked_worktree() {
    // 1. Unborn
    let unborn = FixtureRepo::empty_unborn(10);
    let unborn_probe = probe_repo_state(unborn.path()).expect("probe unborn repo");
    assert_eq!(unborn_probe.head_kind, HeadKind::Unborn);
    assert_eq!(unborn_probe.head_oid, None);
    assert_eq!(unborn_probe.operation_kind, RepoOperationKind::None);
    assert!(!unborn_probe.allowed_actions.can_create_branch_at_head);
    assert!(validate_state_action(&unborn_probe, StateAction::CreateBranchAtHead).is_err());

    // 2. Normal
    let normal = FixtureRepo::normal_repo(11);
    let normal_probe = probe_repo_state(normal.path()).expect("probe normal repo");
    assert_eq!(normal_probe.head_kind, HeadKind::Normal);
    assert_eq!(normal_probe.head_branch.as_deref(), Some("main"));
    assert!(normal_probe.head_oid.is_some());
    assert_eq!(normal_probe.operation_kind, RepoOperationKind::None);
    assert!(normal_probe.allowed_actions.can_create_branch_at_head);
    assert!(validate_state_action(&normal_probe, StateAction::CreateBranchAtHead).is_ok());

    // 3. Detached HEAD
    let detached = FixtureRepo::detached_head(12);
    let detached_probe = probe_repo_state(detached.path()).expect("probe detached repo");
    assert_eq!(detached_probe.head_kind, HeadKind::Detached);
    assert_eq!(detached_probe.head_branch, None);
    assert!(detached_probe.head_oid.is_some());
    assert_eq!(detached_probe.operation_kind, RepoOperationKind::None);
    assert!(detached_probe.allowed_actions.can_create_branch_at_head);
    assert!(validate_state_action(&detached_probe, StateAction::CreateBranchAtHead).is_ok());

    // 4. Partial staged (A->B staged + B->C unstaged, untracked, added, modified, deleted, renamed)
    let partial = FixtureRepo::partial_staged(13);
    let partial_probe = probe_repo_state(partial.path()).expect("probe partial_staged repo");
    assert_eq!(partial_probe.head_kind, HeadKind::Normal);
    assert_eq!(partial_probe.operation_kind, RepoOperationKind::None);
    assert_eq!(partial_probe.conflict_count, 0);
    assert!(partial_probe.has_staged_changes);
    assert!(partial_probe.has_unstaged_changes);
    assert!(partial_probe.allowed_actions.can_commit);
    assert!(partial_probe.allowed_actions.can_stage);
    assert!(partial_probe.allowed_actions.can_unstage);

    // 5. Merging conflict (禁止 Skip，冲突路径字典序排列)
    let merging = FixtureRepo::merge_conflict(14);
    let merging_probe = probe_repo_state(merging.path()).expect("probe merge_conflict repo");
    assert_eq!(merging_probe.operation_kind, RepoOperationKind::Merging);
    assert_eq!(merging_probe.conflict_count, 2);
    assert_eq!(
        merging_probe.conflicted_paths,
        vec!["a_conflict.txt".to_string(), "z_conflict.txt".to_string()]
    );
    assert!(!merging_probe.allowed_actions.can_skip_operation);
    assert!(merging_probe.allowed_actions.can_abort_operation);
    let merge_skip_action = StateAction::Operation(OperationExitAction::Skip);
    let merge_abort_action = StateAction::Operation(OperationExitAction::Abort);
    assert!(validate_state_action(&merging_probe, merge_skip_action).is_err());
    assert!(validate_state_action(&merging_probe, merge_abort_action).is_ok());
    assert!(validate_state_action(&merging_probe, StateAction::Commit).is_err());

    // 6. Rebasing conflict (含步数进度与允许 Skip)
    let rebasing = FixtureRepo::rebase_conflict(15);
    let rebasing_probe = probe_repo_state(rebasing.path()).expect("probe rebase_conflict repo");
    assert_eq!(rebasing_probe.operation_kind, RepoOperationKind::Rebasing);
    assert_eq!(rebasing_probe.operation_step, Some(2));
    assert_eq!(rebasing_probe.operation_total, Some(2));
    assert_eq!(rebasing_probe.conflict_count, 1);
    assert_eq!(
        rebasing_probe.conflicted_paths,
        vec!["conflict.txt".to_string()]
    );
    assert!(rebasing_probe.allowed_actions.can_skip_operation);
    assert!(rebasing_probe.allowed_actions.can_abort_operation);
    let rebase_skip_action = StateAction::Operation(OperationExitAction::Skip);
    assert!(validate_state_action(&rebasing_probe, rebase_skip_action).is_ok());

    // 7. Cherry-picking conflict
    let cherry = FixtureRepo::cherry_pick_conflict(16);
    let cherry_probe = probe_repo_state(cherry.path()).expect("probe cherry_pick_conflict repo");
    assert_eq!(
        cherry_probe.operation_kind,
        RepoOperationKind::CherryPicking
    );
    assert_eq!(cherry_probe.conflict_count, 1);
    assert_eq!(
        cherry_probe.conflicted_paths,
        vec!["conflict.txt".to_string()]
    );
    assert!(cherry_probe.allowed_actions.can_abort_operation);

    // 8. Reverting conflict
    let reverting = FixtureRepo::revert_conflict(17);
    let reverting_probe = probe_repo_state(reverting.path()).expect("probe revert_conflict repo");
    assert_eq!(reverting_probe.operation_kind, RepoOperationKind::Reverting);
    assert_eq!(reverting_probe.conflict_count, 1);
    assert_eq!(
        reverting_probe.conflicted_paths,
        vec!["conflict.txt".to_string()]
    );
    assert!(reverting_probe.allowed_actions.can_abort_operation);

    // 9. Linked worktree
    let linked = FixtureRepo::linked_worktree(18);
    assert_ne!(linked.path(), linked.main_repo_path());
    let linked_probe = probe_repo_state(linked.path()).expect("probe linked_worktree repo");
    assert!(linked_probe.paths.is_linked_worktree);
    assert_ne!(linked_probe.paths.git_dir, linked_probe.paths.common_dir);
    assert_eq!(linked_probe.head_kind, HeadKind::Normal);
    assert_eq!(linked_probe.head_branch.as_deref(), Some("wt-branch"));
    assert!(linked_probe.head_oid.is_some());

    // 10. 多提交 Cherry-pick 冲突（真实生成 .git/sequencer/todo）
    let multi_cp = FixtureRepo::multi_cherry_pick_conflict(19);
    let cp_todo = multi_cp.path().join(".git/sequencer/todo");
    assert!(
        cp_todo.is_file(),
        "multi cherry-pick must generate sequencer/todo"
    );
    let cp_todo_text = fs::read_to_string(&cp_todo).expect("read cherry-pick sequencer/todo");
    assert!(
        cp_todo_text.contains("pick "),
        "expected pick entry in sequencer/todo: {cp_todo_text}"
    );
    let multi_cp_probe = probe_repo_state(multi_cp.path()).expect("probe multi cherry-pick repo");
    assert_eq!(
        multi_cp_probe.operation_kind,
        RepoOperationKind::CherryPicking
    );
    assert_eq!(multi_cp_probe.conflict_count, 1);
    assert!(multi_cp_probe.allowed_actions.can_abort_operation);

    // 11. 多提交 Revert 冲突（真实生成 .git/sequencer/todo）
    let multi_rev = FixtureRepo::multi_revert_conflict(20);
    let rev_todo = multi_rev.path().join(".git/sequencer/todo");
    assert!(
        rev_todo.is_file(),
        "multi revert must generate sequencer/todo"
    );
    let rev_todo_text = fs::read_to_string(&rev_todo).expect("read revert sequencer/todo");
    assert!(
        rev_todo_text.contains("revert "),
        "expected revert entry in sequencer/todo: {rev_todo_text}"
    );
    let multi_rev_probe = probe_repo_state(multi_rev.path()).expect("probe multi revert repo");
    assert_eq!(multi_rev_probe.operation_kind, RepoOperationKind::Reverting);
    assert_eq!(multi_rev_probe.conflict_count, 1);
    assert!(multi_rev_probe.allowed_actions.can_abort_operation);

    // 12. git rebase --apply 冲突（生成 .git/rebase-apply/rebasing 而非 rebase-merge）
    let rebase_apply = FixtureRepo::rebase_apply_conflict(21);
    let rebasing_file = rebase_apply.path().join(".git/rebase-apply/rebasing");
    assert!(rebasing_file.is_file());
    assert!(!rebase_apply.path().join(".git/rebase-merge").exists());
    let rebase_apply_probe =
        probe_repo_state(rebase_apply.path()).expect("probe rebase-apply repo");
    assert_eq!(
        rebase_apply_probe.operation_kind,
        RepoOperationKind::Rebasing
    );
    assert_eq!(rebase_apply_probe.operation_step, Some(2));
    assert_eq!(rebase_apply_probe.operation_total, Some(2));
    assert_eq!(rebase_apply_probe.conflict_count, 1);
    assert!(rebase_apply_probe.allowed_actions.can_skip_operation);
}

#[test]
fn wave_10a_fixtures_are_deterministic_isolated_and_cleaned_up() {
    let repo_a = FixtureRepo::normal_repo(2026);
    let repo_b = FixtureRepo::normal_repo(2026);
    let repo_c = FixtureRepo::normal_repo(2027);

    assert_ne!(repo_a.path(), repo_b.path());
    assert_ne!(repo_a.root_dir(), repo_b.root_dir());

    let oid_a = String::from_utf8_lossy(
        &repo_a
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse A")
            .stdout,
    )
    .trim()
    .to_string();
    let oid_b = String::from_utf8_lossy(
        &repo_b
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse B")
            .stdout,
    )
    .trim()
    .to_string();
    let oid_c = String::from_utf8_lossy(
        &repo_c
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse C")
            .stdout,
    )
    .trim()
    .to_string();

    assert_eq!(
        oid_a, oid_b,
        "identical seed must produce identical HEAD OID"
    );
    assert_ne!(oid_a, oid_c, "distinct seed must produce distinct HEAD OID");

    let tree_a = repo_a
        .git_command(&["ls-tree", "-r", "HEAD"])
        .output()
        .expect("ls-tree A")
        .stdout;
    let tree_b = repo_b
        .git_command(&["ls-tree", "-r", "HEAD"])
        .output()
        .expect("ls-tree B")
        .stdout;
    assert_eq!(tree_a, tree_b);

    // 验证 large_repo 规模、分叉合并历史、工作区变更与确定性
    let large_a = FixtureRepo::large_repo(88, 24, 10);
    let large_b = FixtureRepo::large_repo(88, 24, 10);
    let large_oid_a = String::from_utf8_lossy(
        &large_a
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("large rev-parse A")
            .stdout,
    )
    .trim()
    .to_string();
    let large_oid_b = String::from_utf8_lossy(
        &large_b
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("large rev-parse B")
            .stdout,
    )
    .trim()
    .to_string();
    assert_eq!(large_oid_a, large_oid_b);
    let commit_count = String::from_utf8_lossy(
        &large_a
            .git_command(&["rev-list", "--count", "HEAD"])
            .output()
            .expect("large rev-list")
            .stdout,
    )
    .trim()
    .to_string();
    assert_eq!(commit_count, "10");

    let merge_count: usize = String::from_utf8_lossy(
        &large_a
            .git_command(&["rev-list", "--merges", "--count", "HEAD"])
            .output()
            .expect("large merge count")
            .stdout,
    )
    .trim()
    .parse()
    .expect("parse merge count");
    assert!(merge_count >= 1, "large_repo must contain merge commits");

    let first_merge_sha = String::from_utf8_lossy(
        &large_a
            .git_command(&["rev-list", "--merges", "-n", "1", "HEAD"])
            .output()
            .expect("find merge commit")
            .stdout,
    )
    .trim()
    .to_string();
    let parents_line = String::from_utf8_lossy(
        &large_a
            .git_command(&["rev-list", "--parents", "-n", "1", &first_merge_sha])
            .output()
            .expect("read merge parents")
            .stdout,
    )
    .trim()
    .to_string();
    let parent_tokens: Vec<&str> = parents_line.split_whitespace().collect();
    assert_eq!(
        parent_tokens.len(),
        3,
        "merge commit must have exactly 2 parents (commit + 2 parents = 3 tokens): {parents_line}"
    );

    let large_status_z = large_a
        .git_command(&["status", "--porcelain=v1", "-z"])
        .output()
        .expect("large status -z")
        .stdout;
    let large_entries = parse_porcelain_z_entries(&large_status_z);
    assert!(
        large_entries.len() >= 500,
        "large_repo must produce >= 500 workspace change paths, got {}",
        large_entries.len()
    );
    assert!(large_entries
        .iter()
        .any(|entry| entry == "A  worktree_staged.txt"));
    assert!(large_entries
        .iter()
        .any(|entry| entry == "A  worktree_binary.bin"));
    assert!(large_entries
        .iter()
        .any(|entry| entry.starts_with("A  worktree_staged/")));
    assert!(large_entries
        .iter()
        .any(|entry| entry.starts_with("A  worktree_binary/")));
    assert!(large_entries
        .iter()
        .any(|entry| entry == " M files/batch_0/file_00000.txt"));
    assert!(large_entries
        .iter()
        .any(|entry| entry == "?? worktree_untracked.txt"));
    assert!(large_entries
        .iter()
        .any(|entry| entry.starts_with("?? worktree_untracked_")));

    let tracked_long_line =
        fs::read_to_string(large_a.path().join("files/long_line.txt")).expect("read tracked long");
    assert!(
        tracked_long_line.lines().any(|line| line.len() > 10_000),
        "files/long_line.txt must contain a single line > 10,000 chars"
    );
    let worktree_long_line = fs::read_to_string(large_a.path().join("worktree_long_line.txt"))
        .expect("read worktree long");
    assert!(
        worktree_long_line.lines().any(|line| line.len() > 10_000),
        "worktree_long_line.txt must contain a single line > 10,000 chars"
    );

    let large_numstat = String::from_utf8_lossy(
        &large_a
            .git_command(&["diff", "--cached", "--numstat"])
            .output()
            .expect("large cached numstat")
            .stdout,
    )
    .into_owned();
    assert!(large_numstat.contains("-\t-\tworktree_binary.bin"));

    // 验证 media_and_metadata 全 6 种格式在 HEAD / Index / Worktree 三版本均具有不同体积与尺寸，及纯权限/纯重命名/改名同时改内容变更
    let media = FixtureRepo::media_and_metadata(55);

    // 1) PNG: 2x2 (HEAD) / 4x3 (Index) / 6x5 (Worktree)
    let png_head = git_show_bytes(&media, "HEAD:assets/sample.png");
    let png_index = git_show_bytes(&media, ":assets/sample.png");
    let png_worktree = fs::read(media.path().join("assets/sample.png")).expect("read worktree png");
    assert_distinct_three_sizes("assets/sample.png", &png_head, &png_index, &png_worktree);
    assert_eq!(parse_png_dimensions(&png_head), Some((2, 2)));
    assert_eq!(parse_png_dimensions(&png_index), Some((4, 3)));
    assert_eq!(parse_png_dimensions(&png_worktree), Some((6, 5)));

    // 2) JPEG: 6x5 (HEAD) / 12x10 (Index) / 20x18 (Worktree)
    let jpg_head = git_show_bytes(&media, "HEAD:assets/sample.jpg");
    let jpg_index = git_show_bytes(&media, ":assets/sample.jpg");
    let jpg_worktree = fs::read(media.path().join("assets/sample.jpg")).expect("read worktree jpg");
    assert_distinct_three_sizes("assets/sample.jpg", &jpg_head, &jpg_index, &jpg_worktree);
    assert_eq!(parse_jpeg_sof0_dimensions(&jpg_head), Some((6, 5)));
    assert_eq!(parse_jpeg_sof0_dimensions(&jpg_index), Some((12, 10)));
    assert_eq!(parse_jpeg_sof0_dimensions(&jpg_worktree), Some((20, 18)));

    // 3) SVG: 16x16 (HEAD) / 24x20 (Index) / 32x28 (Worktree)
    let svg_head = git_show_bytes(&media, "HEAD:assets/sample.svg");
    let svg_index = git_show_bytes(&media, ":assets/sample.svg");
    let svg_worktree = fs::read(media.path().join("assets/sample.svg")).expect("read worktree svg");
    assert_distinct_three_sizes("assets/sample.svg", &svg_head, &svg_index, &svg_worktree);
    assert_eq!(parse_svg_dimensions(&svg_head), Some((16, 16)));
    assert_eq!(parse_svg_dimensions(&svg_index), Some((24, 20)));
    assert_eq!(parse_svg_dimensions(&svg_worktree), Some((32, 28)));

    // 4) WebP: 4x4 (HEAD) / 8x6 (Index) / 16x12 (Worktree)
    let webp_head = git_show_bytes(&media, "HEAD:assets/sample.webp");
    let webp_index = git_show_bytes(&media, ":assets/sample.webp");
    let webp_worktree =
        fs::read(media.path().join("assets/sample.webp")).expect("read worktree webp");
    assert_distinct_three_sizes(
        "assets/sample.webp",
        &webp_head,
        &webp_index,
        &webp_worktree,
    );
    assert_eq!(parse_webp_dimensions(&webp_head), Some((4, 4)));
    assert_eq!(parse_webp_dimensions(&webp_index), Some((8, 6)));
    assert_eq!(parse_webp_dimensions(&webp_worktree), Some((16, 12)));

    // 5) GIF: 2x2 (HEAD) / 5x4 (Index) / 9x7 (Worktree)
    let gif_head = git_show_bytes(&media, "HEAD:assets/sample.gif");
    let gif_index = git_show_bytes(&media, ":assets/sample.gif");
    let gif_worktree = fs::read(media.path().join("assets/sample.gif")).expect("read worktree gif");
    assert_distinct_three_sizes("assets/sample.gif", &gif_head, &gif_index, &gif_worktree);
    assert_eq!(parse_gif_dimensions(&gif_head), Some((2, 2)));
    assert_eq!(parse_gif_dimensions(&gif_index), Some((5, 4)));
    assert_eq!(parse_gif_dimensions(&gif_worktree), Some((9, 7)));

    // 6) ICO: 1 entry (HEAD) / 2 entries (Index) / 3 entries (Worktree)
    let ico_head = git_show_bytes(&media, "HEAD:assets/sample.ico");
    let ico_index = git_show_bytes(&media, ":assets/sample.ico");
    let ico_worktree = fs::read(media.path().join("assets/sample.ico")).expect("read worktree ico");
    assert_distinct_three_sizes("assets/sample.ico", &ico_head, &ico_index, &ico_worktree);
    assert_eq!(parse_ico_entry_count(&ico_head), Some(1));
    assert_eq!(parse_ico_entry_count(&ico_index), Some(2));
    assert_eq!(parse_ico_entry_count(&ico_worktree), Some(3));

    let cached_summary = String::from_utf8_lossy(
        &media
            .git_command(&["diff", "--cached", "--summary"])
            .output()
            .expect("diff cached summary")
            .stdout,
    )
    .into_owned();
    assert!(cached_summary.contains("mode change 100644 => 100755 scripts/run.sh"));
    assert!(cached_summary.contains("mode change 100644 => 100755 assets/mode_only.gif"));
    assert!(cached_summary.contains("rename docs/{original.md => renamed.md}"));

    // 验证图片纯权限变更后在 HEAD / Index / Worktree 字节内容与 OID 零改动
    let head_gif_blob = String::from_utf8_lossy(
        &media
            .git_command(&["rev-parse", "HEAD:assets/mode_only.gif"])
            .output()
            .expect("rev-parse HEAD mode_only.gif")
            .stdout,
    )
    .trim()
    .to_string();
    let index_gif_blob = String::from_utf8_lossy(
        &media
            .git_command(&["rev-parse", ":assets/mode_only.gif"])
            .output()
            .expect("rev-parse index mode_only.gif")
            .stdout,
    )
    .trim()
    .to_string();
    let worktree_gif_blob = String::from_utf8_lossy(
        &media
            .git_command(&["hash-object", "assets/mode_only.gif"])
            .output()
            .expect("hash-object mode_only.gif")
            .stdout,
    )
    .trim()
    .to_string();
    assert_eq!(head_gif_blob, index_gif_blob);
    assert_eq!(head_gif_blob, worktree_gif_blob);
    assert_eq!(
        git_show_bytes(&media, "HEAD:assets/mode_only.gif"),
        fs::read(media.path().join("assets/mode_only.gif")).expect("read worktree mode_only.gif")
    );

    let cached_name_status = String::from_utf8_lossy(
        &media
            .git_command(&["diff", "--cached", "--name-status", "-M"])
            .output()
            .expect("diff cached name-status")
            .stdout,
    )
    .into_owned();
    assert!(cached_name_status.contains("R100\tdocs/original.md\tdocs/renamed.md"));
    let has_modified_rename = cached_name_status.lines().any(|line| {
        let mut cols = line.split('\t');
        let Some(status) = cols.next() else {
            return false;
        };
        let Some(old_path) = cols.next() else {
            return false;
        };
        let Some(new_path) = cols.next() else {
            return false;
        };
        let score = status
            .strip_prefix('R')
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(100);
        status.starts_with('R')
            && score < 100
            && old_path == "docs/modify_rename_old.md"
            && new_path == "docs/modify_rename_new.md"
    });
    assert!(
        has_modified_rename,
        "expected R<100 rename-with-modify entry in:\n{cached_name_status}"
    );

    // 验证 with_hook 与 with_index_lock
    let hook_repo = FixtureRepo::with_hook(56, FixtureHookKind::PreCommitModifyIndexAndReject);
    let commit_out = hook_repo
        .git_command(&["commit", "-m", "should be rejected"])
        .output()
        .expect("run hooked commit");
    assert!(!commit_out.status.success());
    assert!(hook_repo.path().join("hook_generated.txt").exists());

    let lock_repo = FixtureRepo::with_index_lock(57);
    assert!(lock_repo.path().join(".git/index.lock").exists());

    // 验证 Drop 后隔离临时目录被彻底清理
    let dropped_root: PathBuf = {
        let ephemeral = FixtureRepo::normal_repo(999);
        let p = ephemeral.root_dir().to_path_buf();
        assert!(p.exists());
        p
    };
    assert!(!dropped_root.exists());
}

#[test]
fn wave_10a_mock_sse_server_handles_utf8_frame_splits_recording_and_hang() {
    let sse_payload = concat!(
        ": keepalive\n",
        "\n",
        "data: {\"delta\":\"```gitcommit\\nfeat(sse): 校验中文🚀分片\\n\\n",
        "第一段说明。\\n第二段补充。\\n```\"}\n\n",
        "data: [DONE]\n\n"
    );

    // 使用切片长度序列强制在 "data:" 关键字内部与 UTF-8 多字节字符中间切断
    let split_sizes = [2, 3, 1, 5, 2, 2, 3, 2];
    let script = SseScript::new()
        .with_status(200, "OK")
        .with_header("X-Mock-Stream", "turret-10a3")
        .push_split_str(sse_payload, &split_sizes, Duration::from_millis(2));

    let server = MockSseServer::start(script).expect("start mock sse server");
    let body_json = r#"{"model":"gpt-test","stream":true}"#;
    let addr = server.addr();
    let body_len = body_json.len();
    let req_head = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer test-key\r\n"
    );
    let req_tail = format!(
        "Content-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n"
    );
    let raw_req = format!("{req_head}{req_tail}{body_json}");

    let mut client = TcpStream::connect(server.addr()).expect("connect mock sse server");
    client
        .write_all(raw_req.as_bytes())
        .expect("send HTTP POST request");
    client.flush().expect("flush HTTP POST");

    let mut raw_response = Vec::new();
    client
        .read_to_end(&mut raw_response)
        .expect("read full SSE response");

    let split_idx = raw_response
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("HTTP response header terminator");
    let response_head = String::from_utf8_lossy(&raw_response[..split_idx]);
    assert!(response_head.starts_with("HTTP/1.1 200 OK"));
    assert!(response_head.contains("X-Mock-Stream: turret-10a3"));

    let response_body =
        std::str::from_utf8(&raw_response[split_idx + 4..]).expect("valid reconstructed UTF-8");
    assert_eq!(response_body, sse_payload);

    let sent_chunks = server.sent_chunks();
    assert!(
        sent_chunks.len() > 3,
        "expected multiple SSE chunks written, got {}",
        sent_chunks.len()
    );
    assert!(
        has_split_inside_keyword(&sent_chunks, b"data:"),
        "expected at least one split inside \"data:\" keyword across chunks"
    );
    assert!(
        sent_chunks
            .iter()
            .any(|chunk| std::str::from_utf8(chunk).is_err()),
        "expected at least one chunk split inside a multi-byte UTF-8 sequence"
    );

    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].path, "/v1/chat/completions");
    assert_eq!(recorded[0].header("authorization"), Some("Bearer test-key"));
    assert_eq!(recorded[0].body_utf8(), body_json);

    // 验证 hang_after_chunks 在发送首包后挂起直到客户端主动断连
    let hang_script = SseScript::new()
        .push_chunk_str("data: initial-chunk\n\n", Duration::ZERO)
        .with_hang_after_chunks(true);
    let mut hang_server = MockSseServer::start(hang_script).expect("start hanging sse server");
    {
        let mut hang_client = TcpStream::connect(hang_server.addr()).expect("connect hang server");
        hang_client
            .set_read_timeout(Some(Duration::from_millis(120)))
            .expect("set read timeout");
        let get_req = format!(
            "GET /events HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            hang_server.addr()
        );
        hang_client
            .write_all(get_req.as_bytes())
            .expect("send hang GET");
        hang_client.flush().expect("flush hang GET");

        let mut received = Vec::new();
        let mut buf = [0_u8; 256];
        loop {
            match hang_client.read(&mut buf) {
                Ok(0) => {
                    panic!("server closed connection unexpectedly while hang_after_chunks=true");
                }
                Ok(n) => {
                    received.extend_from_slice(&buf[..n]);
                    if String::from_utf8_lossy(&received).contains("data: initial-chunk\n\n") {
                        break;
                    }
                }
                Err(err) => {
                    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) {
                        panic!("timed out before receiving initial chunk");
                    }
                    panic!("unexpected read error: {err}");
                }
            }
        }

        // 确认服务端继续保持连接打开而不是立即 EOF
        let next_read = hang_client.read(&mut buf);
        assert!(matches!(
            next_read,
            Err(ref err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
        ));
    }

    let observed_disconnect = hang_server
        .wait_for_disconnect(0, Duration::from_secs(2))
        .expect("server must observe client disconnect before shutdown");
    assert!(
        matches!(
            observed_disconnect,
            DisconnectReason::ClientClosed | DisconnectReason::ClientReset
        ),
        "expected ClientClosed or ClientReset, got {observed_disconnect:?}"
    );

    let shutdown_started = Instant::now();
    hang_server.shutdown();
    assert!(shutdown_started.elapsed() < Duration::from_secs(2));
    assert_eq!(hang_server.recorded_requests().len(), 1);
    assert_eq!(hang_server.disconnect_reasons(), vec![observed_disconnect]);
}

#[test]
fn wave_10a_mock_sse_server_records_timeout_on_stalled_client() {
    let script = SseScript::new().with_io_timeout(Duration::from_millis(120));
    let mut server = MockSseServer::start(script).expect("start sse timeout test server");

    let mut client = TcpStream::connect(server.addr()).expect("connect timeout server");
    // 故意只发送未终止的不完整 HTTP 请求头（缺少 \r\n\r\n），并保持连接不发送也不关闭
    let partial_req = format!("GET /events HTTP/1.1\r\nHost: {}\r\n", server.addr());
    client
        .write_all(partial_req.as_bytes())
        .expect("write partial request headers");
    client.flush().expect("flush partial request headers");

    let observed = server
        .wait_for_disconnect(0, Duration::from_secs(3))
        .expect("server must record timeout disconnect");
    assert_eq!(
        observed,
        DisconnectReason::Timeout,
        "stalled client must be classified as DisconnectReason::Timeout, not ClientClosed"
    );
    assert_eq!(server.disconnect_reasons(), vec![DisconnectReason::Timeout]);

    drop(client);
    server.shutdown();
}

#[test]
fn wave_10a_fixtures_and_probe_never_pollute_inherited_sentinel_repo() {
    let sentinel = FixtureRepo::normal_repo(31415);
    let sentinel_oid = String::from_utf8_lossy(
        &sentinel
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("sentinel rev-parse")
            .stdout,
    )
    .trim()
    .to_string();
    let sentinel_status_before = String::from_utf8_lossy(
        &sentinel
            .git_command(&["status", "--porcelain=v1"])
            .output()
            .expect("sentinel status before")
            .stdout,
    )
    .into_owned();
    assert!(sentinel_status_before.is_empty());

    let sentinel_index_before =
        fs::read(sentinel.path().join(".git/index")).expect("read sentinel .git/index before");
    let sentinel_workspace_before = snapshot_workspace_files(sentinel.path());
    assert!(!sentinel_workspace_before.is_empty());

    // 构造带毒化 hook 与标记文件的 GIT_TEMPLATE_DIR
    let poisoned_template = ExclusiveTempDir::new_or_panic("turret-10a-poison-template");
    let poisoned_hooks_dir = poisoned_template.path().join("hooks");
    fs::create_dir_all(&poisoned_hooks_dir).expect("create poisoned template hooks dir");
    let poisoned_hook = poisoned_hooks_dir.join("pre-commit");
    fs::write(&poisoned_hook, b"#!/bin/sh\necho poisoned >&2\nexit 1\n")
        .expect("write poisoned hook");
    set_executable_permissions(&poisoned_hook).expect("chmod poisoned hook");
    fs::write(
        poisoned_template.path().join("poison_marker.txt"),
        b"poisoned-template-marker\n",
    )
    .expect("write poison marker");

    let exe = std::env::current_exe().expect("locate test binary");
    let child_out = std::process::Command::new(&exe)
        .args([
            "--exact",
            "wave_10a_sentinel_child_entrypoint",
            "--ignored",
            "--nocapture",
        ])
        .env("RUST_TEST_THREADS", "1")
        .env("GIT_DIR", sentinel.path().join(".git"))
        .env("GIT_WORK_TREE", sentinel.path())
        .env("GIT_INDEX_FILE", sentinel.path().join(".git/index"))
        .env("GIT_CONFIG", "/dev/null")
        .env("GIT_TEMPLATE_DIR", poisoned_template.path())
        .env("GIT_TRACE", "1")
        .env("TURRET_TEST_SENTINEL_REPO", sentinel.path())
        .env("TURRET_TEST_SENTINEL_OID", &sentinel_oid)
        .output()
        .expect("run isolated sentinel child test");

    assert!(
        child_out.status.success(),
        "sentinel child test failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&child_out.stdout),
        String::from_utf8_lossy(&child_out.stderr)
    );

    let sentinel_oid_after = String::from_utf8_lossy(
        &sentinel
            .git_command(&["rev-parse", "HEAD"])
            .output()
            .expect("sentinel rev-parse after")
            .stdout,
    )
    .trim()
    .to_string();
    assert_eq!(sentinel_oid_after, sentinel_oid);

    let sentinel_status_after = String::from_utf8_lossy(
        &sentinel
            .git_command(&["status", "--porcelain=v1"])
            .output()
            .expect("sentinel status after")
            .stdout,
    )
    .into_owned();
    assert_eq!(sentinel_status_after, sentinel_status_before);

    let sentinel_index_after =
        fs::read(sentinel.path().join(".git/index")).expect("read sentinel .git/index after");
    assert_eq!(
        sentinel_index_after, sentinel_index_before,
        "sentinel .git/index bytes must remain byte-for-byte identical"
    );

    let sentinel_workspace_after = snapshot_workspace_files(sentinel.path());
    assert_eq!(
        sentinel_workspace_after, sentinel_workspace_before,
        "sentinel workspace file raw bytes must remain byte-for-byte identical"
    );
}

#[test]
#[ignore = "invoked in isolated child process by wave_10a_fixtures_and_probe_never_pollute_inherited_sentinel_repo"]
fn wave_10a_sentinel_child_entrypoint() {
    let sentinel_repo =
        std::env::var_os("TURRET_TEST_SENTINEL_REPO").expect("TURRET_TEST_SENTINEL_REPO env");
    let sentinel_oid =
        std::env::var("TURRET_TEST_SENTINEL_OID").expect("TURRET_TEST_SENTINEL_OID env");

    let target_normal = FixtureRepo::normal_repo(9001);
    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state.clone());
    let expected_target_git_dir =
        fs::canonicalize(target_normal.path().join(".git")).expect("canonical target .git");

    // 1. 在全部 6 个 GIT_* 污染环境变量生效时，依次验证通用 ProcessRunner::run / run_raw / run_command
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        let rev_parse_spec = runner.build_git_spec(
            None,
            &["rev-parse", "--git-dir"],
            Some(target_normal.path()),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let rev_parse_out = runner
            .run(&rev_parse_spec, None, Some(Duration::from_secs(10)))
            .await
            .expect("ProcessRunner::run rev-parse under polluted git env");
        assert!(rev_parse_out.success);
        assert!(
            !rev_parse_out.stderr_lossy().contains("trace:"),
            "GIT_TRACE must be stripped: {}",
            rev_parse_out.stderr_lossy()
        );
        let trimmed_stdout = rev_parse_out.stdout.trim_ascii();
        let resolved_git_dir =
            path_buf_from_raw_bytes(trimmed_stdout).expect("parse git-dir raw bytes");
        let resolved_git_dir_abs = if resolved_git_dir.is_relative() {
            target_normal.path().join(resolved_git_dir)
        } else {
            resolved_git_dir
        };
        assert_eq!(
            fs::canonicalize(&resolved_git_dir_abs).expect("canonical resolved git-dir"),
            expected_target_git_dir
        );

        let config_spec = runner.build_git_spec(
            None,
            &["config", "--local", "--get", "core.bare"],
            Some(target_normal.path()),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let config_out = runner
            .run_raw(&config_spec, None, Some(Duration::from_secs(10)))
            .await
            .expect("ProcessRunner::run_raw git config --local under GIT_CONFIG=/dev/null");
        assert!(
            config_out.success,
            "git config --local must not fail (e.g. exit 129 from GIT_CONFIG=/dev/null): status={:?} stderr={}",
            config_out.status_code,
            config_out.stderr_lossy()
        );
        assert_eq!(config_out.stdout_lossy().trim(), "false");
        assert!(!config_out.stderr_lossy().contains("trace:"));

        let mut raw_status_cmd = std::process::Command::new(env_state.resolve_git_program_os(None));
        raw_status_cmd
            .args(["status", "--porcelain=v1", "-z"])
            .current_dir(target_normal.path());
        let status_out = runner
            .run_command(raw_status_cmd, None, Some(Duration::from_secs(10)))
            .await
            .expect("ProcessRunner::run_command git status under polluted git env");
        assert!(status_out.success);
        assert!(status_out.stdout.is_empty());
        assert!(!status_out.stderr_lossy().contains("trace:"));
    });

    // 2. 验证 RepoStateProbe 覆盖 normal_repo / partial_staged / merge_conflict
    let target_probe = probe_repo_state(target_normal.path()).expect("probe target normal repo");
    assert_eq!(target_probe.head_kind, HeadKind::Normal);
    assert_eq!(target_probe.head_branch.as_deref(), Some("main"));
    assert_ne!(
        target_probe.head_oid.as_deref(),
        Some(sentinel_oid.as_str())
    );

    let target_partial = FixtureRepo::partial_staged(9002);
    let partial_probe = probe_repo_state(target_partial.path()).expect("probe target partial repo");
    assert!(partial_probe.has_staged_changes);
    assert!(partial_probe.has_unstaged_changes);

    let target_conflict = FixtureRepo::merge_conflict(9003);
    let conflict_probe =
        probe_repo_state(target_conflict.path()).expect("probe target conflict repo");
    assert_eq!(conflict_probe.operation_kind, RepoOperationKind::Merging);
    assert_eq!(conflict_probe.conflict_count, 2);

    // 3. 验证 FixtureRepo 写操作（init + add + commit）不被 GIT_TEMPLATE_DIR / GIT_* 污染且不触碰哨兵仓
    let write_repo = FixtureRepo::empty_unborn(9004);
    assert!(
        !write_repo.path().join(".git/poison_marker.txt").exists(),
        "poisoned GIT_TEMPLATE_DIR marker must not leak into fixture init"
    );
    assert!(
        !write_repo.path().join(".git/hooks/pre-commit").exists(),
        "poisoned GIT_TEMPLATE_DIR hook must not leak into fixture init"
    );
    fs::write(
        write_repo.path().join("isolated_write.txt"),
        b"isolated write payload\n",
    )
    .expect("write isolated_write.txt");
    let add_out = write_repo
        .git_command(&["add", "isolated_write.txt"])
        .output()
        .expect("run fixture add");
    assert!(
        add_out.status.success(),
        "fixture add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let commit_out = write_repo
        .git_command(&["commit", "-m", "chore: verify isolated fixture write"])
        .output()
        .expect("run fixture commit");
    assert!(
        commit_out.status.success(),
        "fixture commit failed: {}",
        String::from_utf8_lossy(&commit_out.stderr)
    );
    let write_probe = probe_repo_state(write_repo.path()).expect("probe write_repo");
    assert_eq!(write_probe.head_kind, HeadKind::Normal);
    assert_ne!(write_probe.head_oid.as_deref(), Some(sentinel_oid.as_str()));

    let sentinel_probe =
        probe_repo_state(Path::new(&sentinel_repo)).expect("probe sentinel repo itself");
    assert_eq!(
        sentinel_probe.head_oid.as_deref(),
        Some(sentinel_oid.as_str())
    );
    assert!(!sentinel_probe.has_staged_changes);
    assert!(!sentinel_probe.has_unstaged_changes);
    assert_eq!(sentinel_probe.conflict_count, 0);
}

fn snapshot_workspace_files(repo_root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn collect(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .expect("read workspace dir")
            .map(|res| res.expect("read dir entry"))
            .collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type().expect("read entry file type");
            if file_type.is_dir() {
                collect(base, &path, out);
            } else if file_type.is_file() {
                let rel = path.strip_prefix(base).expect("strip base").to_path_buf();
                let bytes = fs::read(&path).expect("read workspace file");
                out.insert(rel, bytes);
            }
        }
    }

    let mut out = BTreeMap::new();
    collect(repo_root, repo_root, &mut out);
    out
}

fn git_show_bytes(repo: &FixtureRepo, rev_spec: &str) -> Vec<u8> {
    let out = repo
        .git_command(&["show", rev_spec])
        .output()
        .unwrap_or_else(|err| panic!("git show {rev_spec} failed to spawn: {err}"));
    assert!(
        out.status.success(),
        "git show {rev_spec} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn assert_distinct_three_sizes(label: &str, head: &[u8], index: &[u8], worktree: &[u8]) {
    assert_ne!(
        head.len(),
        index.len(),
        "{label}: HEAD ({}) and Index ({}) must have distinct byte sizes",
        head.len(),
        index.len()
    );
    assert_ne!(
        index.len(),
        worktree.len(),
        "{label}: Index ({}) and Worktree ({}) must have distinct byte sizes",
        index.len(),
        worktree.len()
    );
    assert_ne!(
        head.len(),
        worktree.len(),
        "{label}: HEAD ({}) and Worktree ({}) must have distinct byte sizes",
        head.len(),
        worktree.len()
    );
}

fn parse_porcelain_z_entries(raw: &[u8]) -> Vec<String> {
    let mut entries = Vec::new();
    let mut parts = raw.split(|&b| b == 0);
    while let Some(part) = parts.next() {
        if part.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(part).into_owned();
        if matches!(part.first(), Some(b'R' | b'C')) || matches!(part.get(1), Some(b'R' | b'C')) {
            let _ = parts.next();
        }
        entries.push(text);
    }
    entries
}

fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24
        || !bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
        || &bytes[12..16] != b"IHDR"
    {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

fn parse_svg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(bytes).ok()?;
    if !text.contains("<svg") || !text.contains("</svg>") || !text.contains("viewBox=\"") {
        return None;
    }
    let w_start = text.find("width=\"")? + "width=\"".len();
    let w_end = w_start + text[w_start..].find('"')?;
    let h_start = text.find("height=\"")? + "height=\"".len();
    let h_end = h_start + text[h_start..].find('"')?;
    let width = text[w_start..w_end].parse::<u32>().ok()?;
    let height = text[h_start..h_end].parse::<u32>().ok()?;
    let expected_viewbox = format!("viewBox=\"0 0 {width} {height}\"");
    if !text.contains(&expected_viewbox) {
        return None;
    }
    Some((width, height))
}

fn parse_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 43
        || &bytes[0..4] != b"RIFF"
        || &bytes[8..12] != b"WEBP"
        || &bytes[12..16] != b"VP8X"
    {
        return None;
    }
    let w_vp8x = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
    let h_vp8x = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
    if &bytes[30..34] != b"VP8L" || bytes[38] != 0x2f {
        return None;
    }
    let packed = u32::from_le_bytes([bytes[39], bytes[40], bytes[41], bytes[42]]);
    let w_vp8l = (packed & 0x3fff) + 1;
    let h_vp8l = ((packed >> 14) & 0x3fff) + 1;
    if (w_vp8x, h_vp8x) != (w_vp8l, h_vp8l) {
        return None;
    }
    Some((w_vp8l, h_vp8l))
}

fn parse_gif_dimensions(bytes: &[u8]) -> Option<(u16, u16)> {
    if bytes.len() < 12 || !bytes.starts_with(b"GIF89a") || *bytes.last()? != 0x3b {
        return None;
    }
    let width = u16::from_le_bytes([bytes[6], bytes[7]]);
    let height = u16::from_le_bytes([bytes[8], bytes[9]]);
    Some((width, height))
}

fn parse_ico_entry_count(bytes: &[u8]) -> Option<u16> {
    if bytes.len() < 6 || bytes[0..4] != [0x00, 0x00, 0x01, 0x00] {
        return None;
    }
    let count = u16::from_le_bytes([bytes[4], bytes[5]]);
    let dir_end = 6usize + usize::from(count) * 16;
    if count == 0 || bytes.len() < dir_end {
        return None;
    }
    for idx in 0..usize::from(count) {
        let entry_off = 6 + idx * 16;
        let payload_len = u32::from_le_bytes([
            bytes[entry_off + 8],
            bytes[entry_off + 9],
            bytes[entry_off + 10],
            bytes[entry_off + 11],
        ]) as usize;
        let payload_off = u32::from_le_bytes([
            bytes[entry_off + 12],
            bytes[entry_off + 13],
            bytes[entry_off + 14],
            bytes[entry_off + 15],
        ]) as usize;
        if payload_off < dir_end || payload_off.checked_add(payload_len)? > bytes.len() {
            return None;
        }
        let png_slice = &bytes[payload_off..payload_off + payload_len];
        if !png_slice.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
            return None;
        }
    }
    Some(count)
}

fn has_split_inside_keyword(chunks: &[Vec<u8>], keyword: &[u8]) -> bool {
    if chunks.len() < 2 || keyword.len() < 2 {
        return false;
    }
    for split_idx in 0..(chunks.len() - 1) {
        let mut prefix_tail = Vec::new();
        for chunk in &chunks[..=split_idx] {
            prefix_tail.extend_from_slice(chunk);
        }
        let mut suffix_head = Vec::new();
        for chunk in &chunks[(split_idx + 1)..] {
            suffix_head.extend_from_slice(chunk);
        }
        for k in 1..keyword.len() {
            if prefix_tail.ends_with(&keyword[..k]) && suffix_head.starts_with(&keyword[k..]) {
                return true;
            }
        }
    }
    false
}

fn parse_jpeg_sof0_dimensions(bytes: &[u8]) -> Option<(u16, u16)> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut i = 2usize;
    while i + 3 < bytes.len() {
        if bytes[i] != 0xff {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xff {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if i + 1 >= bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if marker == 0xc0 && seg_len >= 7 && i + 6 < bytes.len() {
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]);
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]);
            return Some((width, height));
        }
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        i += seg_len;
    }
    None
}
