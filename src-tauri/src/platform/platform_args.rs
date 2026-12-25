use super::env::build_windows_env_block_from_wide;
use super::env::parse_macos_procargs2_has_tree_tokens;
use super::env::parse_proc_environ_has_tree_tokens;
#[cfg(not(platform_branch_harness))]
use super::process_io::read_tokio_stream_into;
use super::process_probe::{
    compute_posix_descendants, is_unix_mode_world_writable, parse_windows_system_directory,
    query_windows_system_directory_wide_with,
};
#[cfg(not(platform_branch_harness))]
use super::process_termination::TaskAbortGuard;
use super::process_termination::{finalize_termination_with_pipes, PosixPipeConfirmationTracker};
use super::process_tree_identity::{
    can_admit_macos_sip_stripped_candidate, classify_process_identity_state,
    decide_tracked_target_action, evaluate_root_pgid_exit_state, parse_linux_proc_stat_starttime,
    parse_linux_uptime_to_jiffies, parse_ps_tree_output, resolve_effective_reap_wall_bound,
    should_signal_root_pgid, verify_candidate_descendant_identity, CandidateIdentityCheck,
    ProcessStartTime, RootPgidExitCheck, TrackedTargetDecision,
};
use super::text_path::strip_windows_verbatim_prefix_for_cmd;
use super::*;

fn has_env(envs: &[(String, String)], key: &str, value: &str) -> bool {
    envs.iter().any(|(k, v)| k == key && v == value)
}

#[test]
fn windows_command_spec_enforces_create_no_window_and_auth_separation() {
    let bg = build_git_command_spec(
        PlatformTarget::Windows,
        None,
        &["fetch", "--prune", "origin"],
        Some("C:\\Users\\dev\\repo"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    assert_eq!(bg.program, "git.exe");
    assert_eq!(bg.args, vec!["fetch", "--prune", "origin"]);
    assert_eq!(bg.cwd.as_deref(), Some("C:\\Users\\dev\\repo"));
    assert_eq!(bg.policy.target, PlatformTarget::Windows);
    assert_eq!(bg.policy.creation_flags, Some(CREATE_NO_WINDOW));
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    assert!(bg.policy.suppress_terminal_prompt);
    assert_eq!(bg.policy.cancellation, CancellationPolicy::ProcessTree);
    assert_eq!(bg.policy.path_mode, PathResolutionMode::BuiltinFastPaths);
    assert!(has_env(
        &bg.policy.env_overrides,
        "GIT_TERMINAL_PROMPT",
        "0"
    ));
    assert!(has_env(
        &bg.policy.env_overrides,
        "GCM_INTERACTIVE",
        "never"
    ));
    assert!(has_env(&bg.policy.env_overrides, "GIT_ASKPASS", ""));
    assert!(has_env(&bg.policy.env_overrides, "SSH_ASKPASS", ""));

    let fg = build_git_command_spec(
        PlatformTarget::Windows,
        Some("C:\\Program Files\\Git\\cmd\\git.exe"),
        &["push", "origin", "main"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    assert_eq!(fg.program, "C:\\Program Files\\Git\\cmd\\git.exe");
    assert_eq!(fg.policy.creation_flags, Some(CREATE_NO_WINDOW));
    assert!(!fg.policy.suppress_terminal_prompt);
    assert!(fg.policy.env_overrides.is_empty());
}

#[test]
fn macos_command_spec_omits_creation_flags_and_supports_async_shell() {
    let bg = build_git_command_spec(
        PlatformTarget::MacOs,
        None,
        &["fetch", "--all"],
        Some("/Users/dev/repo with space"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    assert_eq!(bg.program, "git");
    assert_eq!(bg.policy.target, PlatformTarget::MacOs);
    assert_eq!(bg.policy.creation_flags, None);
    assert!(bg.policy.suppress_terminal_prompt);
    assert_eq!(bg.policy.path_mode, PathResolutionMode::AsyncLoginShell);
    assert_eq!(bg.policy.cancellation, CancellationPolicy::ProcessTree);
    assert!(has_env(
        &bg.policy.env_overrides,
        "GIT_TERMINAL_PROMPT",
        "0"
    ));
    assert!(has_env(
        &bg.policy.env_overrides,
        "GIT_SSH_COMMAND",
        "ssh -o BatchMode=yes",
    ));

    let fg = build_git_command_spec(
        PlatformTarget::MacOs,
        Some("/opt/homebrew/bin/git"),
        &["commit", "-S"],
        None,
        AuthMode::ForegroundInteractive,
        PathResolutionMode::AsyncLoginShell,
    );
    assert_eq!(fg.program, "/opt/homebrew/bin/git");
    assert_eq!(fg.policy.creation_flags, None);
    assert!(!fg.policy.suppress_terminal_prompt);
    assert!(fg.policy.env_overrides.is_empty());
}

#[test]
fn recording_and_std_adapters_share_production_flag_application() {
    assert_eq!(default_git_program(PlatformTarget::Windows), "git.exe");
    assert_eq!(default_git_program(PlatformTarget::MacOs), "git");
    assert_eq!(default_git_program(PlatformTarget::Linux), "git");
    assert_eq!(current_platform(), os_adapter::CurrentOsAdapter::target());

    let spec = build_git_command_spec(
        current_platform(),
        None,
        &["--version"],
        Some("/tmp/turret-cwd"),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    let recorded: RecordingCommandAdapter = configure_command_with_adapter::<
        os_adapter::CurrentOsAdapter,
        RecordingCommandAdapter,
    >(&spec);
    assert_eq!(recorded.program, spec.program);
    assert_eq!(recorded.args, vec!["--version"]);
    assert_eq!(recorded.cwd.as_deref(), Some("/tmp/turret-cwd"));
    assert_eq!(recorded.apply_count, 1);
    assert!(has_env(&recorded.env, "GIT_TERMINAL_PROMPT", "0"));
    assert_eq!(recorded.creation_flags, spec.policy.creation_flags);

    let mut direct_sink = RecordingCommandAdapter::new_command("git.exe");
    let win_spec = build_git_command_spec(
        PlatformTarget::Windows,
        None,
        &["--version"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    apply_windows_os_policy_to(&mut direct_sink, &win_spec.policy);
    assert_eq!(direct_sink.creation_flags, Some(CREATE_NO_WINDOW));

    let mut std_win_cmd = std::process::Command::new("git.exe");
    apply_windows_os_policy_to(&mut std_win_cmd, &win_spec.policy);

    let std_cmd = build_std_command(&spec);
    let applied_prompt = std_cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
    });
    assert!(applied_prompt);
}

#[test]
fn text_normalization_roundtrips_lf_crlf_and_mixed_line_endings() {
    let cases = [
        ("", LineEnding::Lf, false),
        ("alpha\nbeta", LineEnding::Lf, false),
        ("alpha\nbeta\n", LineEnding::Lf, true),
        ("alpha\r\nbeta", LineEnding::Crlf, false),
        ("alpha\r\nbeta\r\n", LineEnding::Crlf, true),
        ("\r\n", LineEnding::Crlf, true),
        ("a\r\nb\nc", LineEnding::Mixed, false),
        ("a\nb\r\n", LineEnding::Mixed, true),
    ];

    for (raw, expected_ending, expected_trailing) in cases {
        let norm = normalize_text(raw);
        assert_eq!(norm.line_ending, expected_ending);
        assert_eq!(norm.has_trailing_newline, expected_trailing);
        assert!(!norm.content.contains("\r\n"));
        assert_eq!(restore_text(&norm), raw);
    }

    let extra_cr = normalize_text("a\r\r\n");
    assert_eq!(extra_cr.line_ending, LineEnding::Crlf);
    assert!(extra_cr.has_trailing_newline);
    assert_eq!(restore_text(&extra_cr), "a\r\r\n");
}

#[test]
fn path_normalization_preserves_windows_roots_and_git_raw_path_is_lossless() {
    let win = normalize_os_path(
        "C:\\Users\\开发者\\repo//src\\main.rs\\",
        PlatformTarget::Windows,
    );
    assert_eq!(win.git_path, "C:/Users/开发者/repo/src/main.rs");
    assert_eq!(win.display_path, "C:\\Users\\开发者\\repo\\src\\main.rs");

    let win_root = normalize_os_path("C:\\", PlatformTarget::Windows);
    assert_eq!(win_root.git_path, "C:/");
    assert_eq!(win_root.display_path, "C:\\");

    let win_ext_root = normalize_os_path("\\\\?\\C:\\", PlatformTarget::Windows);
    assert_eq!(win_ext_root.git_path, "//?/C:/");
    assert_eq!(win_ext_root.display_path, "\\\\?\\C:\\");

    let win_ext_sub = normalize_os_path("\\\\?\\C:\\repo\\sub\\", PlatformTarget::Windows);
    assert_eq!(win_ext_sub.git_path, "//?/C:/repo/sub");
    assert_eq!(win_ext_sub.display_path, "\\\\?\\C:\\repo\\sub");

    let win_unc_root = normalize_os_path("\\\\server\\share\\", PlatformTarget::Windows);
    assert_eq!(win_unc_root.git_path, "//server/share/");
    assert_eq!(win_unc_root.display_path, "\\\\server\\share\\");

    let win_ext_unc_prefix = normalize_os_path("\\\\?\\UNC\\", PlatformTarget::Windows);
    assert_eq!(win_ext_unc_prefix.git_path, "//?/UNC/");
    assert_eq!(win_ext_unc_prefix.display_path, "\\\\?\\UNC\\");

    let win_ext_unc_root =
        normalize_os_path("\\\\?\\UNC\\fileserver\\share\\", PlatformTarget::Windows);
    assert_eq!(win_ext_unc_root.git_path, "//?/UNC/fileserver/share/");
    assert_eq!(
        win_ext_unc_root.display_path,
        "\\\\?\\UNC\\fileserver\\share\\"
    );

    let win_ext_unc_slash_root =
        normalize_os_path("//?/UNC/fileserver/share/", PlatformTarget::Windows);
    assert_eq!(win_ext_unc_slash_root.git_path, "//?/UNC/fileserver/share/");
    assert_eq!(
        win_ext_unc_slash_root.display_path,
        "\\\\?\\UNC\\fileserver\\share\\"
    );

    let win_ext_unc_lower =
        normalize_os_path("\\\\?\\unc\\fileserver\\share\\", PlatformTarget::Windows);
    assert_eq!(win_ext_unc_lower.git_path, "//?/unc/fileserver/share/");
    assert_eq!(
        win_ext_unc_lower.display_path,
        "\\\\?\\unc\\fileserver\\share\\"
    );

    let win_ext_unc_sub = normalize_os_path(
        "\\\\?\\UNC\\fileserver\\share\\dir\\",
        PlatformTarget::Windows,
    );
    assert_eq!(win_ext_unc_sub.git_path, "//?/UNC/fileserver/share/dir");
    assert_eq!(
        win_ext_unc_sub.display_path,
        "\\\\?\\UNC\\fileserver\\share\\dir"
    );

    let slash_raw = GitRawPath::from_git_str("a/b");
    let backslash_raw = GitRawPath::from_git_str("a\\b");
    assert_ne!(slash_raw, backslash_raw);
    assert_eq!(slash_raw.to_bytes().unwrap(), b"a/b");
    assert_eq!(backslash_raw.to_bytes().unwrap(), b"a\\b");
}

#[test]
fn strip_inherited_git_env_removes_all_13_variables() {
    assert_eq!(INHERITED_GIT_ENV_VARS.len(), 13);
    let mut cmd = std::process::Command::new("git");
    for var in INHERITED_GIT_ENV_VARS {
        cmd.env(var, "contaminated");
    }
    cmd.env("KEEP_ME", "ok");
    strip_inherited_git_env(&mut cmd);

    let envs: Vec<(String, Option<String>)> = cmd
        .get_envs()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.map(|val| val.to_string_lossy().into_owned()),
            )
        })
        .collect();

    for var in INHERITED_GIT_ENV_VARS {
        assert!(
            envs.iter().any(|(k, v)| k == var && v.is_none()),
            "Expected {var} to be marked env_remove"
        );
    }
    assert!(envs
        .iter()
        .any(|(k, v)| k == "KEEP_ME" && v.as_deref() == Some("ok")));
}

#[test]
fn split_os_path_bytes_and_executable_check_work_across_platforms() {
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let paths = split_os_path_bytes(b"/usr/bin::/opt/\xff/bin:");
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0].as_os_str().as_encoded_bytes(), b"/usr/bin");
        assert_eq!(paths[1].as_os_str().as_encoded_bytes(), b"/opt/\xff/bin");
    } else {
        let paths = split_os_path_bytes(br"C:\Windows\System32;C:\Program Files\Git\cmd");
        assert_eq!(paths.len(), 2);
    }

    let tmp_dir = ExclusiveTempDir::new_or_panic("turret-platform-exec-check");
    assert!(!is_executable_file(tmp_dir.path()));

    let file_path = tmp_dir.path().join("tool");
    std::fs::write(&file_path, "#!/bin/sh\n").expect("write temp file");
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        assert!(!is_executable_file(&file_path));

        // 0o641（owner 无执行位、other 有执行位）文件在非 root 下必须判定为不可执行
        let file_0641 = tmp_dir.path().join("tool_0641");
        std::fs::write(&file_0641, "#!/bin/sh\n").expect("write 0641 file");
        os_adapter::set_file_mode(&file_0641, 0o641).expect("set 0641 mode");
        if os_adapter::is_non_root_user() {
            assert!(
                !is_executable_file(&file_0641),
                "0o641 owned by current non-root user must not pass access(X_OK)"
            );
        }
    }
    set_executable_permissions(&file_path).expect("set exec permissions");
    assert!(is_executable_file(&file_path));
}

#[test]
fn strip_inherited_git_env_and_windows_collision_boundary_work_case_insensitively() {
    assert!(is_git_env_key(std::ffi::OsStr::new("GIT_TRACE")));
    assert!(is_git_env_key(std::ffi::OsStr::new("git_config")));
    assert!(is_git_env_key(std::ffi::OsStr::new("Git_Template_Dir")));
    assert!(!is_git_env_key(std::ffi::OsStr::new("MY_GIT_VAR")));

    // 验证 build_std_command 与 build_std_command_os 均在注入策略变量前执行清理，不会误删 GIT_TERMINAL_PROMPT
    let spec = build_git_command_spec(
        current_platform(),
        None,
        &["status"],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let cmd = build_std_command(&spec);
    assert!(cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
    }));
    assert!(cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_ASKPASS") && v == Some(std::ffi::OsStr::new(""))
    }));

    let os_spec = OsCommandSpec {
        program: std::ffi::OsString::from("git"),
        args: vec![std::ffi::OsString::from("status")],
        cwd: None,
        policy: spec.policy.clone(),
    };
    let os_cmd = build_std_command_os(&os_spec);
    assert!(os_cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
    }));

    // 验证 strip_unconfigured_inherited_git_env 保留显式设置的 GIT_TERMINAL_PROMPT
    let mut raw_cmd = std::process::Command::new("git");
    raw_cmd.env("GIT_TERMINAL_PROMPT", "0");
    raw_cmd.env("CUSTOM_VAR", "keep");
    strip_unconfigured_inherited_git_env(&mut raw_cmd);
    assert!(raw_cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(std::ffi::OsStr::new("0"))
    }));
    assert!(raw_cmd.get_envs().any(|(k, v)| {
        k == std::ffi::OsStr::new("CUSTOM_VAR") && v == Some(std::ffi::OsStr::new("keep"))
    }));

    // 校验 Windows EnvKey 大小写折叠冲突场景与 POSIX 大小写精确匹配场景
    assert!(env_keys_match_for_target(
        PlatformTarget::Windows,
        std::ffi::OsStr::new("Git_Terminal_Prompt"),
        std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
    ));
    assert!(!env_keys_match_for_target(
        PlatformTarget::MacOs,
        std::ffi::OsStr::new("Git_Terminal_Prompt"),
        std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
    ));
    assert!(!env_keys_match_for_target(
        PlatformTarget::Linux,
        std::ffi::OsStr::new("Git_Terminal_Prompt"),
        std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
    ));
}

#[test]
fn windows_supervision_policy_fault_injection_covers_all_branches() {
    struct MockWinOps {
        terminate_job_results: std::collections::VecDeque<std::io::Result<ProcessSignalOutcome>>,
        fallback_results: std::collections::VecDeque<std::io::Result<ProcessSignalOutcome>>,
        alive_results: std::collections::VecDeque<std::io::Result<bool>>,
        job_calls: usize,
        fallback_calls: usize,
        alive_calls: usize,
    }

    impl WindowsSupervisionOps for MockWinOps {
        fn terminate_job(&mut self) -> std::io::Result<ProcessSignalOutcome> {
            self.job_calls += 1;
            self.terminate_job_results
                .pop_front()
                .unwrap_or(Ok(ProcessSignalOutcome::Signaled))
        }

        fn terminate_root_fallback(&mut self, _pid: u32) -> std::io::Result<ProcessSignalOutcome> {
            self.fallback_calls += 1;
            self.fallback_results
                .pop_front()
                .unwrap_or(Ok(ProcessSignalOutcome::Signaled))
        }

        fn is_tree_alive(&mut self, _pid: u32) -> std::io::Result<bool> {
            self.alive_calls += 1;
            self.alive_results.pop_front().unwrap_or(Ok(false))
        }
    }

    let base_policy = WindowsSupervisionPolicy {
        root_exited_early: true,
        job_assigned: true,
        confirm_timeout: std::time::Duration::from_millis(40),
        poll_interval: std::time::Duration::from_millis(15),
    };

    // 1. 根进程先退出 + 已绑定 Job Object -> 仍执行 TerminateJobObject 并确认退出
    let mut ops1 = MockWinOps {
        terminate_job_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
        fallback_results: [].into(),
        alive_results: [Ok(true), Ok(false)].into(),
        job_calls: 0,
        fallback_calls: 0,
        alive_calls: 0,
    };
    let out1 = execute_windows_termination_policy(&mut ops1, 4242, base_policy, |_| {});
    assert_eq!(out1, TerminationOutcome::ConfirmedExited);
    assert_eq!(ops1.job_calls, 1);
    assert_eq!(ops1.fallback_calls, 0);

    // 2. 根进程先退出 + 未绑定 Job Object -> 返回 ExitUnconfirmed
    let mut ops2 = MockWinOps {
        terminate_job_results: [].into(),
        fallback_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
        alive_results: [].into(),
        job_calls: 0,
        fallback_calls: 0,
        alive_calls: 0,
    };
    let out2 = execute_windows_termination_policy(
        &mut ops2,
        4242,
        WindowsSupervisionPolicy {
            job_assigned: false,
            ..base_policy
        },
        |_| {},
    );
    assert!(matches!(out2, TerminationOutcome::ExitUnconfirmed(_)));
    assert_eq!(ops2.job_calls, 0);
    assert_eq!(ops2.fallback_calls, 1);

    // 3. TerminateJobObject 返回 AlreadyExited -> 返回 ConfirmedExited
    let mut ops3 = MockWinOps {
        terminate_job_results: [Ok(ProcessSignalOutcome::AlreadyExited)].into(),
        fallback_results: [].into(),
        alive_results: [].into(),
        job_calls: 0,
        fallback_calls: 0,
        alive_calls: 0,
    };
    let out3 = execute_windows_termination_policy(&mut ops3, 4242, base_policy, |_| {});
    assert_eq!(out3, TerminationOutcome::ConfirmedExited);

    // 4. TerminateJobObject 返回 Err -> 触发回退并返回 TerminationFailed
    let mut ops4 = MockWinOps {
        terminate_job_results: [Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "access denied",
        ))]
        .into(),
        fallback_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
        alive_results: [].into(),
        job_calls: 0,
        fallback_calls: 0,
        alive_calls: 0,
    };
    let out4 = execute_windows_termination_policy(&mut ops4, 4242, base_policy, |_| {});
    assert!(matches!(out4, TerminationOutcome::TerminationFailed(_)));
    assert_eq!(ops4.fallback_calls, 1);

    // 5. TerminateJobObject 后探活持续报错 -> 返回 ExitUnconfirmed
    let mut ops5 = MockWinOps {
        terminate_job_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
        fallback_results: [].into(),
        alive_results: [
            Err(std::io::Error::other("query fail 1")),
            Err(std::io::Error::other("query fail 2")),
            Err(std::io::Error::other("query fail 3")),
            Err(std::io::Error::other("query fail 4")),
        ]
        .into(),
        job_calls: 0,
        fallback_calls: 0,
        alive_calls: 0,
    };
    let out5 = execute_windows_termination_policy(&mut ops5, 4242, base_policy, |_| {});
    assert!(matches!(out5, TerminationOutcome::ExitUnconfirmed(_)));
    assert!(ops5.alive_calls >= 2);

    // 6. 进程树在确认超时内持续存活 -> 返回 ExitUnconfirmed
    let mut ops6 = MockWinOps {
        terminate_job_results: [Ok(ProcessSignalOutcome::Signaled)].into(),
        fallback_results: [].into(),
        alive_results: [Ok(true), Ok(true), Ok(true), Ok(true)].into(),
        job_calls: 0,
        fallback_calls: 0,
        alive_calls: 0,
    };
    let out6 = execute_windows_termination_policy(&mut ops6, 4242, base_policy, |_| {});
    assert!(matches!(out6, TerminationOutcome::ExitUnconfirmed(_)));

    // 7. 未绑定 Job Object 且 taskkill 返回 AlreadyExited（无论 root_exited_early 真假）-> 保守返回 ExitUnconfirmed
    for root_exited in [false, true] {
        let mut ops7 = MockWinOps {
            terminate_job_results: [].into(),
            fallback_results: [Ok(ProcessSignalOutcome::AlreadyExited)].into(),
            alive_results: [].into(),
            job_calls: 0,
            fallback_calls: 0,
            alive_calls: 0,
        };
        let out7 = execute_windows_termination_policy(
            &mut ops7,
            4242,
            WindowsSupervisionPolicy {
                job_assigned: false,
                root_exited_early: root_exited,
                ..base_policy
            },
            |_| {},
        );
        assert!(
                matches!(out7, TerminationOutcome::ExitUnconfirmed(_)),
                "Expected ExitUnconfirmed when !job_assigned and AlreadyExited (root_exited_early={root_exited}), got {out7:?}"
            );
        assert_eq!(ops7.job_calls, 0);
        assert_eq!(ops7.fallback_calls, 1);
    }
}

#[test]
fn pipe_eof_monitor_tracks_stdout_and_stderr_completion() {
    assert!(PipeEofMonitor::unpiped().all_pipes_eof());
    assert!(!PipeEofMonitor::unpiped().has_read_failure());
    assert!(PipeEofMonitor::new(false, false).all_pipes_eof());

    let monitor = PipeEofMonitor::new(true, true);
    assert!(!monitor.all_pipes_eof());
    assert!(!monitor.is_stdout_eof());
    assert!(!monitor.is_stderr_eof());
    assert!(!monitor.has_read_failure());

    monitor.mark_stdout_eof();
    assert!(monitor.is_stdout_eof());
    assert!(!monitor.is_stderr_eof());
    assert!(!monitor.all_pipes_eof());

    monitor.mark_stderr_eof();
    assert!(monitor.is_stderr_eof());
    assert!(monitor.all_pipes_eof());
    assert!(!monitor.has_read_failure());

    let stdout_only = PipeEofMonitor::new(true, false);
    assert!(!stdout_only.all_pipes_eof());
    stdout_only
        .stdout_flag()
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(stdout_only.all_pipes_eof());
}

#[test]
fn pipe_eof_monitor_distinguishes_read_failure_from_real_eof() {
    // 1. 纯读取失败绝不能置位 EOF 或通过 all_pipes_eof
    let fail_both = PipeEofMonitor::new(true, true);
    fail_both.mark_stdout_failed();
    assert!(fail_both.has_read_failure());
    assert!(fail_both.is_stdout_failed());
    assert!(!fail_both.is_stdout_eof());
    assert!(!fail_both.all_pipes_eof());
    fail_both.mark_stderr_failed();
    assert!(fail_both.is_stderr_failed());
    assert!(!fail_both.all_pipes_eof());

    // 2. 单通 EOF + 单通失败：绝不能视为全部 EOF 或 ConfirmedExited
    let one_eof_one_fail = PipeEofMonitor::new(true, true);
    one_eof_one_fail.mark_stdout_eof();
    one_eof_one_fail.mark_stderr_failed();
    assert!(one_eof_one_fail.is_stdout_eof());
    assert!(!one_eof_one_fail.is_stderr_eof());
    assert!(one_eof_one_fail.has_read_failure());
    assert!(!one_eof_one_fail.all_pipes_eof());

    let finalized_fail = finalize_termination_with_pipes(
        TerminationOutcome::ConfirmedExited,
        "Windows",
        4242,
        &one_eof_one_fail,
        200,
    );
    match finalized_fail {
        TerminationOutcome::ExitUnconfirmed(detail) => {
            assert!(detail.contains("exit unconfirmed"), "got: {detail}");
            assert!(detail.contains("pipe read failure"), "got: {detail}");
            assert!(detail.contains("stderr"), "got: {detail}");
        }
        other => panic!("expected ExitUnconfirmed on stderr read failure, got {other:?}"),
    }

    // 3. 防御性检查：即使某通道同时存在 EOF 与失败标记，all_pipes_eof 与 is_stdout_eof 仍为 false
    let defensive = PipeEofMonitor::new(true, true);
    defensive.mark_stdout_eof();
    defensive.mark_stderr_eof();
    defensive
        .stdout_failed_flag()
        .store(true, std::sync::atomic::Ordering::Release);
    assert!(defensive.has_read_failure());
    assert!(!defensive.is_stdout_eof());
    assert!(!defensive.all_pipes_eof());

    // 4. 异常 Drop 场景（读取守卫在未达 Ok(0) 时提前析构仅标记失败，绝不置 EOF）
    let dropped_monitor = PipeEofMonitor::new(true, true);
    dropped_monitor.mark_stderr_eof();
    {
        struct EarlyDropReaderGuard {
            monitor: PipeEofMonitor,
            saw_eof: bool,
        }
        impl Drop for EarlyDropReaderGuard {
            fn drop(&mut self) {
                if !self.saw_eof {
                    self.monitor.mark_stdout_failed();
                }
            }
        }
        let _guard = EarlyDropReaderGuard {
            monitor: dropped_monitor.clone(),
            saw_eof: false,
        };
    }
    assert!(dropped_monitor.has_read_failure());
    assert!(!dropped_monitor.is_stdout_eof());
    assert!(!dropped_monitor.all_pipes_eof());

    // 5. 未达 EOF 且无读取失败 -> 超时收敛为 ExitUnconfirmed（含 pipe/EOF 诊断）
    let pending_monitor = PipeEofMonitor::new(true, true);
    pending_monitor.mark_stdout_eof();
    let finalized_timeout = finalize_termination_with_pipes(
        TerminationOutcome::ConfirmedExited,
        "POSIX",
        4242,
        &pending_monitor,
        200,
    );
    match finalized_timeout {
        TerminationOutcome::ExitUnconfirmed(detail) => {
            assert!(detail.contains("exit unconfirmed"), "got: {detail}");
            assert!(
                detail.contains("stdout/stderr pipes did not reach EOF"),
                "got: {detail}"
            );
        }
        other => panic!("expected ExitUnconfirmed on pending pipe EOF, got {other:?}"),
    }

    // 6. 真实 POSIX 同步终止路径：即便短命子进程已退出，只要存在管道读取失败也绝不返回 ConfirmedExited
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"]);
        let mut tree = ProcessTreeHandle::prepare(&mut cmd);
        let mut child = cmd.spawn().expect("spawn short sh for pipe failure check");
        tree.attach_pid(child.id());
        tree.set_pipe_eof_monitor(dropped_monitor);
        std::thread::sleep(std::time::Duration::from_millis(25));
        let outcome = tree.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(300),
            || {
                let _ = child.try_wait();
            },
        );
        match outcome {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(detail.contains("exit unconfirmed"), "got: {detail}");
                assert!(detail.contains("pipe read failure"), "got: {detail}");
            }
            other => {
                panic!("expected ExitUnconfirmed when pipe read failed, got {other:?}");
            }
        }
    }
}

#[cfg(not(platform_branch_harness))]
#[test]
fn async_stream_reader_marks_failure_on_error_and_abort_never_eof() {
    struct ErrorStream(std::io::ErrorKind);
    impl tokio::io::AsyncRead for ErrorStream {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::new(self.0, "injected read error")))
        }
    }

    struct PendingStream(Option<tokio::sync::oneshot::Sender<()>>);
    impl tokio::io::AsyncRead for PendingStream {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
            std::task::Poll::Pending
        }
    }

    struct EofStream;
    impl tokio::io::AsyncRead for EofStream {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. BrokenPipe 读取错误只标记 failed，绝不置 EOF
        let mon_bp = PipeEofMonitor::new(true, false);
        let sink_bp = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let res_bp = read_tokio_stream_into(
            ErrorStream(std::io::ErrorKind::BrokenPipe),
            sink_bp,
            mon_bp.stdout_flag(),
            mon_bp.stdout_failed_flag(),
        )
        .await;
        assert!(res_bp.is_err());
        assert!(mon_bp.has_read_failure());
        assert!(!mon_bp.is_stdout_eof());
        assert!(!mon_bp.all_pipes_eof());

        // 2. 普通 I/O 读取错误只标记 failed，绝不置 EOF
        let mon_io = PipeEofMonitor::new(true, false);
        let sink_io = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let res_io = read_tokio_stream_into(
            ErrorStream(std::io::ErrorKind::Other),
            sink_io,
            mon_io.stdout_flag(),
            mon_io.stdout_failed_flag(),
        )
        .await;
        assert!(res_io.is_err());
        assert!(mon_io.has_read_failure());
        assert!(!mon_io.is_stdout_eof());
        assert!(!mon_io.all_pipes_eof());

        // 3a. Future 在首次 poll 前被直接 Drop，守卫仍可靠标记 failed，绝不置 EOF
        let mon_drop = PipeEofMonitor::new(true, false);
        let sink_drop = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let unpolled_fut = read_tokio_stream_into(
            PendingStream(None),
            sink_drop,
            mon_drop.stdout_flag(),
            mon_drop.stdout_failed_flag(),
        );
        drop(unpolled_fut);
        assert!(mon_drop.has_read_failure());
        assert!(!mon_drop.is_stdout_eof());
        assert!(!mon_drop.all_pipes_eof());

        // 3b. 任务进入 poll 后被 abort，守卫可靠标记 failed，绝不置 EOF
        let mon_abort = PipeEofMonitor::new(true, false);
        let sink_abort = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (polled_tx, polled_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(read_tokio_stream_into(
            PendingStream(Some(polled_tx)),
            sink_abort,
            mon_abort.stdout_flag(),
            mon_abort.stdout_failed_flag(),
        ));
        let _ = polled_rx.await;
        handle.abort();
        let _ = handle.await;
        assert!(mon_abort.has_read_failure());
        assert!(!mon_abort.is_stdout_eof());
        assert!(!mon_abort.all_pipes_eof());

        // 4. 真实 Ok(0) 仅置 EOF，不置 failed
        let mon_ok = PipeEofMonitor::new(true, false);
        let sink_ok = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let res_ok = read_tokio_stream_into(
            EofStream,
            sink_ok,
            mon_ok.stdout_flag(),
            mon_ok.stdout_failed_flag(),
        )
        .await;
        assert!(res_ok.is_ok());
        assert!(!mon_ok.has_read_failure());
        assert!(mon_ok.is_stdout_eof());
        assert!(mon_ok.all_pipes_eof());
    });
}

#[test]
fn exclusive_temp_dir_creates_atomically_and_cleans_self_only() {
    let dir1 = ExclusiveTempDir::new("turret-unit-excl").expect("create dir1");
    let dir2 = ExclusiveTempDir::new("turret-unit-excl").expect("create dir2");
    assert_ne!(dir1.path(), dir2.path());
    assert!(dir1.path().is_dir());
    assert!(dir2.path().is_dir());

    let saved_path = dir1.path().to_path_buf();
    drop(dir1);
    assert!(!saved_path.exists());
    assert!(dir2.path().is_dir());
}

#[test]
fn posix_ps_parsing_and_safety_filters_prevent_own_pgid_signaling() {
    let ps_tree = b"  1   0   1\n 100  99  100\n 200 100  200\n 300 200  300\n 400 300  500\n";
    let rows = parse_ps_tree_output(ps_tree);
    assert_eq!(rows.len(), 5);

    let env_pids = vec![200];
    let descendants = compute_posix_descendants(
        &rows,
        &env_pids,
        100,
        ProcessIdentityState::Matched,
        99,
        Some(500),
    );
    // 200 与 300 应被纳入，而 400（pgid == own_pgid 500）、1（pid<=1）、99（self_pid）被严格排除
    assert_eq!(descendants, vec![200, 300]);

    // 实时 POSIX ProcessTreeHandle 僵尸防死锁验证：根进程直接退出后立即调用 terminate_tree_sync 并通过 try_reap 回收
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"]);
        let mut tree = ProcessTreeHandle::prepare(&mut cmd);
        let mut child = cmd.spawn().expect("spawn short sh");
        tree.attach_pid(child.id());
        std::thread::sleep(std::time::Duration::from_millis(25));
        let mut reaped = false;
        let outcome = tree.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(100),
            std::time::Duration::from_millis(300),
            || {
                if let Ok(Some(_)) = child.try_wait() {
                    reaped = true;
                }
            },
        );
        assert_eq!(outcome, TerminationOutcome::ConfirmedExited);
        assert!(reaped);
    }
}

#[test]
fn posix_native_env_parsers_require_dual_tokens_and_valid_envp_boundary() {
    fn build_procargs2(
        argc: i32,
        exec_path: &[u8],
        padding_nuls: usize,
        argv: &[&[u8]],
        envp: &[&[u8]],
    ) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&argc.to_le_bytes());
        buf.extend_from_slice(exec_path);
        buf.push(0);
        buf.resize(buf.len() + padding_nuls, 0);
        for arg in argv {
            buf.extend_from_slice(arg);
            buf.push(0);
        }
        for env in envp {
            buf.extend_from_slice(env);
            buf.push(0);
        }
        buf
    }

    // 1. 高熵双令牌生成器连续调用返回唯一非空令牌
    let tok1 = next_process_tree_token();
    let tok2 = next_process_tree_token();
    assert_ne!(tok1.tree_id, tok2.tree_id);
    assert_ne!(tok1.nonce, tok2.nonce);
    assert!(tok1.tree_id.len() >= 32);
    assert_eq!(tok1.nonce.len(), 32);

    // 2. macOS argc=2 原地拆分 argv 伪造反例（缺少 NONCE）绝不命中
    let split_argv_decoy = build_procargs2(
        2,
        b"/usr/bin/viewer",
        2,
        &[b"viewer", b"--option"],
        &[b"TURRET_PROCESS_TREE_ID=99-1", b"PATH=/usr/bin"],
    );
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &split_argv_decoy,
        "99-1",
        "deadbeef01234567"
    ));

    // 3. argv 含伪装串且 envp 仅含不同前缀 99-10 -> 99-1 绝不命中
    let decoy_buf = build_procargs2(
        3,
        b"/usr/bin/viewer",
        3,
        &[
            b"viewer",
            b"TURRET_PROCESS_TREE_ID=99-1",
            b"TURRET_PROCESS_TREE_NONCE=nonce-a",
        ],
        &[
            b"PATH=/usr/bin",
            b"TURRET_PROCESS_TREE_ID=99-10",
            b"TURRET_PROCESS_TREE_NONCE=nonce-a",
        ],
    );
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &decoy_buf, "99-1", "nonce-a"
    ));
    assert!(parse_macos_procargs2_has_tree_tokens(
        &decoy_buf, "99-10", "nonce-a"
    ));

    // 4. 仅含单个变量（仅 ID 或仅 NONCE）绝不命中
    let only_id = build_procargs2(
        1,
        b"/bin/sh",
        1,
        &[b"sh"],
        &[b"PATH=/usr/bin", b"TURRET_PROCESS_TREE_ID=99-1"],
    );
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &only_id, "99-1", "nonce-a"
    ));
    let only_nonce = build_procargs2(
        1,
        b"/bin/sh",
        1,
        &[b"sh"],
        &[b"PATH=/usr/bin", b"TURRET_PROCESS_TREE_NONCE=nonce-a"],
    );
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &only_nonce,
        "99-1",
        "nonce-a"
    ));

    // 5. 匹配项之前含非法 argv 残片（无 '='、空 key、以 '-' 开头选项、键含空格）绝不命中
    for illegal in [
        b"leftover_arg".as_slice(),
        b"=empty_key".as_slice(),
        b"--flag=val".as_slice(),
        b"bad key=val".as_slice(),
    ] {
        let poisoned = build_procargs2(
            2,
            b"/usr/bin/viewer",
            2,
            &[b"viewer", b"--option"],
            &[
                illegal,
                b"TURRET_PROCESS_TREE_ID=99-1",
                b"TURRET_PROCESS_TREE_NONCE=nonce-a",
            ],
        );
        assert!(
            !parse_macos_procargs2_has_tree_tokens(&poisoned, "99-1", "nonce-a"),
            "illegal prefix {:?} must invalidate macOS envp match",
            String::from_utf8_lossy(illegal)
        );

        let mut linux_poisoned = Vec::new();
        linux_poisoned.extend_from_slice(b"PATH=/usr/bin\0");
        linux_poisoned.extend_from_slice(illegal);
        linux_poisoned.push(0);
        linux_poisoned
            .extend_from_slice(b"TURRET_PROCESS_TREE_ID=99-1\0TURRET_PROCESS_TREE_NONCE=nonce-a\0");
        assert!(
            !parse_proc_environ_has_tree_tokens(&linux_poisoned, "99-1", "nonce-a"),
            "illegal prefix {:?} must invalidate Linux environ match",
            String::from_utf8_lossy(illegal)
        );
    }

    // 6. 完整双变量真实 envp（任意顺序）精确命中
    let hit_buf = build_procargs2(
        2,
        b"/bin/sh",
        2,
        &[b"sh", b"-c"],
        &[
            b"HOME=/tmp",
            b"TURRET_PROCESS_TREE_ID=99-1",
            b"TERM=xterm",
            b"TURRET_PROCESS_TREE_NONCE=nonce-a",
        ],
    );
    assert!(parse_macos_procargs2_has_tree_tokens(
        &hit_buf, "99-1", "nonce-a"
    ));

    let hit_reversed = build_procargs2(
        0,
        b"/bin/sh",
        1,
        &[],
        &[
            b"TURRET_PROCESS_TREE_NONCE=nonce-a",
            b"TURRET_PROCESS_TREE_ID=99-1",
        ],
    );
    assert!(parse_macos_procargs2_has_tree_tokens(
        &hit_reversed,
        "99-1",
        "nonce-a"
    ));

    // 边界情况：空令牌、截断缓冲
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &hit_buf, "", "nonce-a"
    ));
    assert!(!parse_macos_procargs2_has_tree_tokens(&hit_buf, "99-1", ""));
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &[1, 0, 0],
        "99-1",
        "nonce-a"
    ));
    assert!(!parse_macos_procargs2_has_tree_tokens(
        &hit_buf[..12],
        "99-1",
        "nonce-a"
    ));

    // 7. Linux /proc/<pid>/environ 双变量精确匹配与单变量拒绝
    let environ_decoy =
            b"PATH=/usr/bin\0ARG=TURRET_PROCESS_TREE_ID=99-1\0TURRET_PROCESS_TREE_ID=99-10\0TURRET_PROCESS_TREE_NONCE=nonce-a\0";
    assert!(!parse_proc_environ_has_tree_tokens(
        environ_decoy,
        "99-1",
        "nonce-a"
    ));
    assert!(parse_proc_environ_has_tree_tokens(
        environ_decoy,
        "99-10",
        "nonce-a"
    ));

    let environ_single = b"PATH=/usr/bin\0TURRET_PROCESS_TREE_ID=99-1\0";
    assert!(!parse_proc_environ_has_tree_tokens(
        environ_single,
        "99-1",
        "nonce-a"
    ));

    let environ_hit =
        b"PATH=/usr/bin\0TURRET_PROCESS_TREE_NONCE=nonce-a\0TURRET_PROCESS_TREE_ID=99-1\0";
    assert!(parse_proc_environ_has_tree_tokens(
        environ_hit,
        "99-1",
        "nonce-a"
    ));
    assert!(!parse_proc_environ_has_tree_tokens(
        environ_hit,
        "",
        "nonce-a"
    ));
    assert!(!parse_proc_environ_has_tree_tokens(environ_hit, "99-1", ""));
}

#[test]
fn posix_process_identity_rejects_pid_reuse_and_detached_group_signals() {
    let mac_root = ProcessStartTime::MacOs {
        sec: 1_700_000_100,
        usec: 500_000,
    };
    let mac_same = ProcessStartTime::MacOs {
        sec: 1_700_000_100,
        usec: 500_000,
    };
    let mac_reused = ProcessStartTime::MacOs {
        sec: 1_700_000_100,
        usec: 500_001,
    };
    let mac_jitter_ok = ProcessStartTime::MacOs {
        sec: 1_700_000_099,
        usec: 0,
    };
    let mac_too_old = ProcessStartTime::MacOs {
        sec: 1_700_000_098,
        usec: 999_999,
    };

    // 1. 四态身份分类：严格区分 Matched / Changed / DefinitelyExited / Unverifiable，严禁将读取启动时间失败折叠为已退出
    assert_eq!(
        classify_process_identity_state(Ok(true), Some(mac_root), Some(mac_same)),
        ProcessIdentityState::Matched
    );
    assert_eq!(
        classify_process_identity_state(Ok(true), Some(mac_root), Some(mac_reused)),
        ProcessIdentityState::Changed
    );
    assert_eq!(
        classify_process_identity_state(Ok(false), Some(mac_root), None),
        ProcessIdentityState::DefinitelyExited
    );
    assert_eq!(
        classify_process_identity_state(Ok(false), None, None),
        ProcessIdentityState::DefinitelyExited
    );
    assert_eq!(
        classify_process_identity_state(Ok(true), Some(mac_root), None),
        ProcessIdentityState::Unverifiable
    );
    assert_eq!(
        classify_process_identity_state(Ok(true), None, Some(mac_same)),
        ProcessIdentityState::Unverifiable
    );
    assert_eq!(
        classify_process_identity_state(Err(()), Some(mac_root), None),
        ProcessIdentityState::Unverifiable
    );

    let linux_root = ProcessStartTime::LinuxJiffies(50_000);
    assert_eq!(
        classify_process_identity_state(
            Ok(true),
            Some(linux_root),
            Some(ProcessStartTime::LinuxJiffies(50_000))
        ),
        ProcessIdentityState::Matched
    );
    assert_eq!(
        classify_process_identity_state(
            Ok(true),
            Some(linux_root),
            Some(ProcessStartTime::LinuxJiffies(50_001))
        ),
        ProcessIdentityState::Changed
    );
    assert_eq!(
        classify_process_identity_state(Ok(true), Some(linux_root), None),
        ProcessIdentityState::Unverifiable
    );

    // 2. 仅 Matched 允许发信号；Unverifiable 拒绝发信号且必须保留追踪
    assert!(verify_process_identity_before_signal(
        ProcessIdentityState::Matched
    ));
    assert!(!verify_process_identity_before_signal(
        ProcessIdentityState::Changed
    ));
    assert!(!verify_process_identity_before_signal(
        ProcessIdentityState::DefinitelyExited
    ));
    assert!(!verify_process_identity_before_signal(
        ProcessIdentityState::Unverifiable
    ));
    assert_eq!(
        decide_tracked_target_action(ProcessIdentityState::Matched),
        TrackedTargetDecision::SignalAndKeep
    );
    assert_eq!(
        decide_tracked_target_action(ProcessIdentityState::DefinitelyExited),
        TrackedTargetDecision::RemoveWithoutSignal
    );
    assert_eq!(
        decide_tracked_target_action(ProcessIdentityState::Changed),
        TrackedTargetDecision::RemoveWithoutSignal
    );
    assert_eq!(
        decide_tracked_target_action(ProcessIdentityState::Unverifiable),
        TrackedTargetDecision::KeepWithoutSignalUnverifiable
    );

    // 3. 启动时间不早于根进程过滤（macOS 允许 1 秒抖动，Linux 严格 >=）
    assert!(mac_same.is_not_older_than_root(mac_root));
    assert!(mac_jitter_ok.is_not_older_than_root(mac_root));
    assert!(!mac_too_old.is_not_older_than_root(mac_root));
    assert!(ProcessStartTime::LinuxJiffies(50_000).is_not_older_than_root(linux_root));
    assert!(ProcessStartTime::LinuxJiffies(50_001).is_not_older_than_root(linux_root));
    assert!(!ProcessStartTime::LinuxJiffies(49_999).is_not_older_than_root(linux_root));

    // 4. 脱组后代（pgid != root_pid）与根非 Matched（已退出 / PID 复用 / 无法核验）一律禁止发送 PGID 信号
    assert!(!should_signal_root_pgid(
        200,
        100,
        99,
        Some(99),
        ProcessIdentityState::Matched
    ));
    assert!(!should_signal_root_pgid(
        100,
        100,
        99,
        Some(99),
        ProcessIdentityState::Changed
    ));
    assert!(!should_signal_root_pgid(
        100,
        100,
        99,
        Some(99),
        ProcessIdentityState::DefinitelyExited
    ));
    assert!(!should_signal_root_pgid(
        100,
        100,
        99,
        Some(99),
        ProcessIdentityState::Unverifiable
    ));
    assert!(!should_signal_root_pgid(
        99,
        99,
        99,
        Some(99),
        ProcessIdentityState::Matched
    ));
    assert!(!should_signal_root_pgid(
        1,
        1,
        99,
        Some(99),
        ProcessIdentityState::Matched
    ));
    assert!(should_signal_root_pgid(
        100,
        100,
        99,
        Some(99),
        ProcessIdentityState::Matched
    ));

    // 5. 根非 Matched 时，compute_posix_descendants 严禁以数字 root_pid 或 pgid == root_pid 展开无关进程，
    // 但仍精确保留经高熵双因子令牌验证的 env_matched_pids 及其合法子孙
    let ps_rows = vec![
        PsTreeRow {
            pid: 100,
            ppid: 1,
            pgid: 100,
        },
        PsTreeRow {
            pid: 101,
            ppid: 100,
            pgid: 100,
        },
        PsTreeRow {
            pid: 102,
            ppid: 1,
            pgid: 100,
        },
        PsTreeRow {
            pid: 200,
            ppid: 1,
            pgid: 200,
        },
        PsTreeRow {
            pid: 201,
            ppid: 200,
            pgid: 200,
        },
    ];
    for non_matched in [
        ProcessIdentityState::Changed,
        ProcessIdentityState::DefinitelyExited,
        ProcessIdentityState::Unverifiable,
    ] {
        let no_env = compute_posix_descendants(&ps_rows, &[], 100, non_matched, 99, Some(99));
        assert!(
                no_env.is_empty(),
                "non-matched root ({non_matched:?}) must not expand by numeric root_pid or pgid, got {no_env:?}"
            );

        let with_env = compute_posix_descendants(&ps_rows, &[200], 100, non_matched, 99, Some(99));
        assert_eq!(
            with_env,
            vec![200, 201],
            "env-token verified descendants should still be tracked when root is {non_matched:?}"
        );
    }

    let matched_expanded = compute_posix_descendants(
        &ps_rows,
        &[200],
        100,
        ProcessIdentityState::Matched,
        99,
        Some(99),
    );
    assert_eq!(matched_expanded, vec![101, 102, 200, 201]);
}

#[cfg(not(platform_branch_harness))]
#[test]
fn task_abort_guard_moves_into_async_task_and_never_drops_early() {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        // 1. 外层构造守卫并移入 tokio::spawn，外层返回后任务未完成前绝不提前析构误置失败；正常完成后 mark_completed 保持未失败
        let eof_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let failed_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx_ok, rx_ok) = tokio::sync::oneshot::channel::<()>();

        let spawn_wrapped = |eof: std::sync::Arc<std::sync::atomic::AtomicBool>,
                             failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
                             rx: tokio::sync::oneshot::Receiver<()>| {
            let abort_guard = TaskAbortGuard::new(eof, failed);
            tokio::spawn(async move {
                let _ = rx.await;
                abort_guard.mark_completed();
            })
        };

        let handle_ok = spawn_wrapped(
            std::sync::Arc::clone(&eof_ok),
            std::sync::Arc::clone(&failed_ok),
            rx_ok,
        );
        // 外层闭包已返回，守卫必须仍在异步任务内存活，未置位 failed_ok
        tokio::task::yield_now().await;
        assert!(
            !failed_ok.load(std::sync::atomic::Ordering::Acquire),
            "TaskAbortGuard must not drop before async task finishes"
        );
        eof_ok.store(true, std::sync::atomic::Ordering::Release);
        let _ = tx_ok.send(());
        handle_ok.await.expect("task ok joined");
        assert!(!failed_ok.load(std::sync::atomic::Ordering::Acquire));

        // 2. 任务在未达 EOF 前被 abort 时，守卫必须可靠置位 failed_flag
        let eof_abort = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let failed_abort = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_tx_abort, rx_abort) = tokio::sync::oneshot::channel::<()>();
        let handle_abort = spawn_wrapped(
            std::sync::Arc::clone(&eof_abort),
            std::sync::Arc::clone(&failed_abort),
            rx_abort,
        );
        assert!(!failed_abort.load(std::sync::atomic::Ordering::Acquire));
        handle_abort.abort();
        let _ = handle_abort.await;
        assert!(
            failed_abort.load(std::sync::atomic::Ordering::Acquire),
            "aborting task before EOF must mark failed_flag"
        );

        // 3. 若已观测到真实 EOF，即便任务提前结束也不误置 failed_flag
        let eof_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failed_seen = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (_tx_seen, rx_seen) = tokio::sync::oneshot::channel::<()>();
        let handle_seen = spawn_wrapped(
            std::sync::Arc::clone(&eof_seen),
            std::sync::Arc::clone(&failed_seen),
            rx_seen,
        );
        handle_seen.abort();
        let _ = handle_seen.await;
        assert!(!failed_seen.load(std::sync::atomic::Ordering::Acquire));
    });
}

#[test]
fn posix_pipe_confirmation_tracker_latches_unknown_holder_and_blocks_confirmed_exited() {
    // 1. 追踪集合为空时双管道已达真实 EOF -> 允许 ConfirmedExited
    let clean_monitor = PipeEofMonitor::new(true, true);
    clean_monitor.mark_stdout_eof();
    clean_monitor.mark_stderr_eof();
    let mut clean_tracker = PosixPipeConfirmationTracker::default();
    assert_eq!(
        clean_tracker.evaluate_when_tracked_empty("POSIX", 1234, &clean_monitor),
        Some(TerminationOutcome::ConfirmedExited)
    );
    assert!(!clean_tracker.unknown_holder_observed());

    // 2. 一旦在追踪集合为空时观测到管道未全 EOF -> 锁定 unknown_holder_observed = true；
    //    后续即便双管道到达 EOF，严禁升格为 ConfirmedExited，必须返回 ExitUnconfirmed
    let holder_monitor = PipeEofMonitor::new(true, true);
    holder_monitor.mark_stderr_eof();
    let mut holder_tracker = PosixPipeConfirmationTracker::default();
    assert_eq!(
        holder_tracker.evaluate_when_tracked_empty("POSIX", 1234, &holder_monitor),
        None
    );
    assert!(holder_tracker.unknown_holder_observed());

    holder_monitor.mark_stdout_eof();
    assert!(holder_monitor.all_pipes_eof());
    match holder_tracker.evaluate_when_tracked_empty("POSIX", 1234, &holder_monitor) {
        Some(TerminationOutcome::ExitUnconfirmed(detail)) => {
            assert!(detail.contains("untracked pipe holder"), "got: {detail}");
        }
        other => {
            panic!("expected ExitUnconfirmed after unknown_holder_observed, got {other:?}")
        }
    }

    // 3. 真实 POSIX 同步终止循环：根进程退出、无受追踪后代但管道初始未 EOF，随后延迟到达 EOF 仍必须返回 ExitUnconfirmed
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut tree = ProcessTreeHandle::prepare(&mut cmd);
        let mut child = cmd
            .spawn()
            .expect("spawn short sh for unknown holder check");
        tree.attach_pid(child.id());

        // 确定性等待短命根进程完成退出与回收，避免固定 sleep 在高负载下未退出导致竞态
        let reap_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut reaped = false;
        while std::time::Instant::now() < reap_deadline {
            if tree
                .try_wait_std_child(&mut child)
                .expect("poll short sh exit")
                .is_some()
            {
                reaped = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            reaped,
            "short sh process should exit and be reaped before terminate_tree_sync"
        );

        let delayed_monitor = PipeEofMonitor::new(true, true);
        let monitor_check = delayed_monitor.clone();
        tree.set_pipe_eof_monitor(delayed_monitor.clone());

        // 确定性握手：第 1 次 try_reap 位于扫描与首次 evaluate_when_tracked_empty 之前；
        // 第 2 次 try_reap 进入管道等待循环时，unknown_holder_observed 已必定锁存，
        // 此时才放行未知持管者关闭管道，彻底消除高负载下 50ms 固定延迟的竞态假绿。
        let (holder_observed_tx, holder_observed_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (pipes_closed_tx, pipes_closed_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let closer = std::thread::spawn(move || {
            let observed = holder_observed_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .is_ok();
            delayed_monitor.mark_stdout_eof();
            delayed_monitor.mark_stderr_eof();
            let _ = pipes_closed_tx.send(());
            observed
        });

        let mut reap_calls = 0usize;
        let mut holder_observed_tx = Some(holder_observed_tx);
        let outcome = tree.terminate_tree_sync(
            true,
            std::time::Duration::from_millis(100),
            std::time::Duration::from_secs(2),
            || {
                let _ = child.try_wait();
                reap_calls += 1;
                if reap_calls == 2 {
                    if let Some(tx) = holder_observed_tx.take() {
                        let _ = tx.send(());
                        let _ = pipes_closed_rx.recv_timeout(std::time::Duration::from_secs(2));
                    }
                }
            },
        );
        let handshake_completed = closer.join().expect("delayed eof closer joined");
        assert!(
            handshake_completed,
            "closer thread must wait until terminate_tree_sync latched unknown pipe holder"
        );
        assert!(
            monitor_check.all_pipes_eof(),
            "delayed pipes must have reached EOF during terminate_tree_sync"
        );
        match outcome {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("exit unconfirmed"),
                        "unexpected detail: {detail}"
                    );
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected untracked pipe holder diagnostic after delayed EOF, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes reached EOF only after unknown holder was observed, got {other:?}"
                ),
            }
    }
}

#[test]
fn trusted_curl_resolution_enforces_system_paths_and_rejects_untrusted_targets() {
    // 1. Windows SystemRoot 路径校验与缺省回退规则
    assert_eq!(
        build_windows_system32_path_checked(None).expect("default SystemRoot"),
        r"C:\Windows\System32"
    );
    assert_eq!(
        build_windows_system32_path_checked(Some("")).expect("empty SystemRoot"),
        r"C:\Windows\System32"
    );
    assert_eq!(
        build_windows_system32_path_checked(Some(r"D:\Windows\")).expect("custom SystemRoot"),
        r"D:\Windows\System32"
    );
    assert!(parse_windows_system_root(Some(r"\\attacker\share")).is_err());
    assert!(parse_windows_system_root(Some(r"C:\Windows\..\Temp")).is_err());
    assert!(parse_windows_system_root(Some(r"relative\Windows")).is_err());
    assert!(parse_windows_system_root(Some("C:\\Win\0dows")).is_err());
    assert_eq!(
        build_windows_system32_path_fallback(Some(r"\\attacker\share")),
        r"C:\Windows\System32"
    );

    // 2. Unix world-writable 位判定
    assert!(!is_unix_mode_world_writable(0o755));
    assert!(!is_unix_mode_world_writable(0o775));
    assert!(is_unix_mode_world_writable(0o757));
    assert!(is_unix_mode_world_writable(0o777));
    assert!(is_unix_mode_world_writable(0o1777));

    // 3. 受信任最小 PATH 检查
    let min_path = trusted_curl_path_env();
    assert!(!min_path.is_empty());
    match current_platform() {
        PlatformTarget::MacOs | PlatformTarget::Linux => {
            assert_eq!(min_path, "/usr/bin:/bin");
        }
        PlatformTarget::Windows => {
            assert!(
                min_path.to_ascii_lowercase().ends_with(r"\system32"),
                "unexpected Windows trusted PATH: {min_path}"
            );
        }
    }

    // 4. POSIX 本地文件系统安全校验矩阵（绝对路径、常规文件、可执行权限、world-writable 与符号链接逃逸）
    if matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        let tmp_root = ExclusiveTempDir::new_or_panic("turret-trusted-curl");
        let trusted_dir = tmp_root.path().join("trusted_sys");
        let trusted_sub = trusted_dir.join("cellar").join("bin");
        let outside_dir = tmp_root.path().join("outside_tmp");
        std::fs::create_dir_all(&trusted_sub).expect("create trusted_sub");
        std::fs::create_dir_all(&outside_dir).expect("create outside_dir");
        os_adapter::set_file_mode(&trusted_dir, 0o755).expect("chmod trusted_dir");
        os_adapter::set_file_mode(&trusted_dir.join("cellar"), 0o755).expect("chmod cellar");
        os_adapter::set_file_mode(&trusted_sub, 0o755).expect("chmod trusted_sub");
        os_adapter::set_file_mode(&outside_dir, 0o755).expect("chmod outside_dir");

        let trusted_dirs = [trusted_dir.as_path()];

        // 4a. 合法常规可执行文件
        let good_curl = trusted_dir.join("curl");
        std::fs::write(&good_curl, "#!/bin/sh\necho ok\n").expect("write good_curl");
        os_adapter::set_file_mode(&good_curl, 0o755).expect("chmod good_curl");
        let resolved_good = os_adapter::validate_trusted_curl_candidate(&good_curl, &trusted_dirs)
            .expect("valid trusted curl must succeed");
        assert_eq!(
            resolved_good,
            std::fs::canonicalize(&good_curl).expect("canonical good_curl")
        );

        // 4b. 拒绝相对路径、不存在路径与目录
        assert!(os_adapter::validate_trusted_curl_candidate(
            std::path::Path::new("curl"),
            &trusted_dirs
        )
        .is_err());
        assert!(os_adapter::validate_trusted_curl_candidate(
            &trusted_dir.join("missing"),
            &trusted_dirs
        )
        .is_err());
        assert!(os_adapter::validate_trusted_curl_candidate(&trusted_sub, &trusted_dirs).is_err());

        // 4c. 拒绝不可执行文件（0o644）与 world-writable 文件（0o777）
        let non_exec = trusted_dir.join("curl_non_exec");
        std::fs::write(&non_exec, "#!/bin/sh\n").expect("write non_exec");
        os_adapter::set_file_mode(&non_exec, 0o644).expect("chmod 0644");
        if os_adapter::is_non_root_user() {
            assert!(os_adapter::validate_trusted_curl_candidate(&non_exec, &trusted_dirs).is_err());
        }

        let writable_bin = trusted_dir.join("curl_world_writable");
        std::fs::write(&writable_bin, "#!/bin/sh\n").expect("write writable_bin");
        os_adapter::set_file_mode(&writable_bin, 0o777).expect("chmod 0777");
        assert!(os_adapter::validate_trusted_curl_candidate(&writable_bin, &trusted_dirs).is_err());

        // 4d. 接受指向受信任目录内部的符号链接，拒绝逃逸到外部目录的符号链接
        let internal_real = trusted_sub.join("curl_real");
        std::fs::write(&internal_real, "#!/bin/sh\n").expect("write internal_real");
        os_adapter::set_file_mode(&internal_real, 0o755).expect("chmod internal_real");
        let internal_link = trusted_dir.join("curl_link_ok");
        os_adapter::create_file_symlink_for_test(&internal_real, &internal_link)
            .expect("create internal symlink");
        assert!(os_adapter::validate_trusted_curl_candidate(&internal_link, &trusted_dirs).is_ok());

        let evil_target = outside_dir.join("evil_curl");
        std::fs::write(&evil_target, "#!/bin/sh\n").expect("write evil_target");
        os_adapter::set_file_mode(&evil_target, 0o755).expect("chmod evil_target");
        let escape_link = trusted_dir.join("curl_link_escape");
        os_adapter::create_file_symlink_for_test(&evil_target, &escape_link)
            .expect("create escape symlink");
        assert!(os_adapter::validate_trusted_curl_candidate(&escape_link, &trusted_dirs).is_err());

        // 4e. 拒绝位于 world-writable 规范子目录与 world-writable 候选父目录内的可执行文件
        let writable_sub = trusted_dir.join("writable_sub");
        std::fs::create_dir_all(&writable_sub).expect("create writable_sub");
        let sub_bin = writable_sub.join("curl_in_writable");
        std::fs::write(&sub_bin, "#!/bin/sh\n").expect("write sub_bin");
        os_adapter::set_file_mode(&sub_bin, 0o755).expect("chmod sub_bin");
        os_adapter::set_file_mode(&writable_sub, 0o777).expect("chmod writable_sub 0777");
        let link_to_writable_sub = trusted_dir.join("curl_link_writable_dir");
        os_adapter::create_file_symlink_for_test(&sub_bin, &link_to_writable_sub)
            .expect("create writable_sub symlink");
        assert!(
            os_adapter::validate_trusted_curl_candidate(&link_to_writable_sub, &trusted_dirs)
                .is_err()
        );
        assert!(
            os_adapter::validate_trusted_curl_candidate(&sub_bin, &[writable_sub.as_path()])
                .is_err()
        );
        // 恢复目录权限确保 ExclusiveTempDir 清理无阻
        os_adapter::set_file_mode(&writable_sub, 0o755).expect("restore writable_sub mode");
    }

    // 5. 若当前宿主已安装系统 curl，resolve_trusted_curl_binary 必须返回绝对路径且真实可执行
    if let Ok(resolved) = resolve_trusted_curl_binary() {
        assert!(resolved.is_absolute());
        assert!(is_executable_file(&resolved));
    }
}

#[test]
fn linux_proc_stat_parser_handles_spaces_and_nested_parens_in_comm() {
    // comm 含空格与多层括号，字段 22（')' 后 0-based 第 19 项）为 987654321
    let stat_nested =
            "12345 (my (app) 1) S 100 100 100 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 987654321 12345 100\n";
    assert_eq!(
        parse_linux_proc_stat_starttime(stat_nested),
        Some(987654321)
    );

    let stat_simple = "42 (git) R 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 424242 4096 10";
    assert_eq!(parse_linux_proc_stat_starttime(stat_simple), Some(424242));

    // 缺失 ')'、字段不足、非数字均返回 None
    assert_eq!(
        parse_linux_proc_stat_starttime("12345 no_paren S 1 2 3"),
        None
    );
    assert_eq!(
        parse_linux_proc_stat_starttime("12345 (short) S 1 2 3"),
        None
    );
    let stat_bad_num = "42 (git) R 1 42 42 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 not_a_num 4096 10";
    assert_eq!(parse_linux_proc_stat_starttime(stat_bad_num), None);
}

#[test]
fn windows_env_block_respects_env_clear_and_strips_inherited_git_vars() {
    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn decode_env_block(block: &[u16]) -> Vec<String> {
        let mut entries = Vec::new();
        let mut start = 0usize;
        for (idx, &unit) in block.iter().enumerate() {
            if unit == 0 {
                if idx == start {
                    break;
                }
                entries.push(String::from_utf16_lossy(&block[start..idx]));
                start = idx + 1;
            }
        }
        entries
    }

    // 1. 检测 Command::env_clear() 语义（包括后续调用 strip_unconfigured_inherited_git_env 与 cmd.env 后仍准确识别）
    let mut normal_cmd = std::process::Command::new("git");
    normal_cmd.env("KEEP", "1");
    assert!(!is_command_env_cleared(&mut normal_cmd));

    let mut cleared_cmd = std::process::Command::new("git");
    cleared_cmd.env_clear();
    strip_unconfigured_inherited_git_env(&mut cleared_cmd);
    cleared_cmd.env(PROCESS_TREE_ID_ENV, "tok");
    assert!(is_command_env_cleared(&mut cleared_cmd));

    // 2. env_cleared == true：严禁继承父进程 GIT_* 或任意其他变量，仅写入显式设置的变量
    let parent_env = vec![
        (to_wide("GIT_DIR"), to_wide("C:\\evil\\.git")),
        (to_wide("git_index_file"), to_wide("C:\\evil\\index")),
        (to_wide("PATH"), to_wide("C:\\Windows\\System32")),
        (to_wide("SECRET_PARENT"), to_wide("leak")),
    ];
    let cmd_env_cleared = vec![
        (to_wide("ONLY_EXPLICIT"), Some(to_wide("yes"))),
        (to_wide("GIT_TERMINAL_PROMPT"), Some(to_wide("0"))),
    ];
    let (cleared_block, cleared_path) =
        build_windows_env_block_from_wide(parent_env.clone(), cmd_env_cleared, true)
            .expect("build cleared windows env block");
    let cleared_entries = decode_env_block(&cleared_block);
    assert_eq!(
        cleared_entries,
        vec!["GIT_TERMINAL_PROMPT=0", "ONLY_EXPLICIT=yes"]
    );
    assert_eq!(cleared_path, None);

    // env_cleared == true 且无任何显式变量 -> 返回合法双 NUL 空块
    let (empty_block, empty_path) =
        build_windows_env_block_from_wide(parent_env.clone(), Vec::new(), true)
            .expect("build empty cleared windows env block");
    assert_eq!(empty_block, vec![0, 0]);
    assert_eq!(empty_path, None);

    // 3. env_cleared == false：继承父进程非 GIT_* 变量，自动剥离全部继承 GIT_*，并按大小写无关应用显式增删
    let cmd_env_inherit = vec![
        (to_wide("GIT_TERMINAL_PROMPT"), Some(to_wide("0"))),
        (to_wide("secret_parent"), None),
        (to_wide("CUSTOM"), Some(to_wide("ok"))),
    ];
    let (inherit_block, inherit_path) =
        build_windows_env_block_from_wide(parent_env, cmd_env_inherit, false)
            .expect("build inherited windows env block");
    let inherit_entries = decode_env_block(&inherit_block);
    assert!(inherit_entries.contains(&"CUSTOM=ok".to_string()));
    assert!(inherit_entries.contains(&"GIT_TERMINAL_PROMPT=0".to_string()));
    assert!(inherit_entries.contains(&"PATH=C:\\Windows\\System32".to_string()));
    assert!(!inherit_entries.iter().any(|e| e.starts_with("GIT_DIR=")));
    assert!(!inherit_entries
        .iter()
        .any(|e| e.to_ascii_lowercase().starts_with("git_index_file=")));
    assert!(!inherit_entries
        .iter()
        .any(|e| e.to_ascii_uppercase().starts_with("SECRET_PARENT=")));
    assert_eq!(
        inherit_path.map(|w| String::from_utf16_lossy(&w)),
        Some("C:\\Windows\\System32".to_string())
    );
}

#[cfg(not(platform_branch_harness))]
#[test]
fn posix_async_terminate_locks_unknown_holder_before_yield_now() {
    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    // 使用单线程 Tokio 运行时确保已排队的关管任务仅在首次 yield_now().await 时执行，精确复现 P0-01 竞态窗口
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("single-thread tokio runtime");

    rt.block_on(async {
            // 1. initial_exited 路径：根已退出且追踪集合为空，管道初始未 EOF；
            //    同运行时排队的孤儿关管任务会在首次 yield_now().await 时立即置双管道 EOF。
            //    必须在 yield_now().await 之前同步锁定 unknown_holder_observed，严禁误判 ConfirmedExited。
            let mut cmd_initial = std::process::Command::new("/bin/sh");
            cmd_initial
                .args(["-c", "exit 0"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree_initial = ProcessTreeHandle::prepare(&mut cmd_initial);
            let mut child_initial = cmd_initial.spawn().expect("spawn short sh");
            tree_initial.attach_pid(child_initial.id());
            let _ = child_initial.wait().expect("wait short sh");

            let race_monitor = PipeEofMonitor::new(true, true);
            tree_initial.set_pipe_eof_monitor(race_monitor.clone());
            let closer_monitor = race_monitor.clone();
            let closer_task = tokio::spawn(async move {
                closer_monitor.mark_stdout_eof();
                closer_monitor.mark_stderr_eof();
            });

            let outcome_initial = tree_initial
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(80),
                    std::time::Duration::from_millis(200),
                    || {
                        let _ = child_initial.try_wait();
                    },
                )
                .await;
            closer_task.await.expect("initial closer task joined");
            match outcome_initial {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected unknown pipe holder diagnostic on initial_exited yield race, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes close during yield_now().await on initial_exited path, got {other:?}"
                ),
            }

            // 2. grace 路径：唯一进程在 SIGTERM 后被 try_reap 回收的同时排队关管任务；
            //    grace 循环检测到追踪集合为空时必须在 yield_now().await 之前锁定 unknown_holder_observed。
            let mut cmd_grace = std::process::Command::new("/bin/sh");
            cmd_grace
                .args(["-c", "exec sleep 30"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree_grace = ProcessTreeHandle::prepare(&mut cmd_grace);
            let mut child_grace = cmd_grace.spawn().expect("spawn single exec sleep");
            tree_grace.attach_pid(child_grace.id());

            let grace_monitor = PipeEofMonitor::new(true, true);
            tree_grace.set_pipe_eof_monitor(grace_monitor.clone());
            let closer_scheduled =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let closer_flag = std::sync::Arc::clone(&closer_scheduled);
            let grace_monitor_for_reap = grace_monitor.clone();
            let mut reaped_once = false;

            let outcome_grace = tree_grace
                .terminate_tree_async(
                    false,
                    std::time::Duration::from_millis(250),
                    std::time::Duration::from_millis(300),
                    || {
                        if !reaped_once && matches!(child_grace.try_wait(), Ok(Some(_))) {
                            reaped_once = true;
                            if !closer_flag.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                let mon = grace_monitor_for_reap.clone();
                                tokio::spawn(async move {
                                    mon.mark_stdout_eof();
                                    mon.mark_stderr_eof();
                                });
                            }
                        }
                    },
                )
                .await;
            assert!(reaped_once, "grace single child should be reaped");
            assert!(
                closer_scheduled.load(std::sync::atomic::Ordering::SeqCst),
                "closer task should be scheduled right when child is reaped"
            );
            match outcome_grace {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected unknown pipe holder diagnostic on grace yield race, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes close during yield_now().await on grace path, got {other:?}"
                ),
            }

            // 3. confirm 路径：唯一进程忽略 SIGTERM（SIG_IGN 在 exec 后保持）直至 SIGKILL 才退出；
            //    confirm 循环检测到追踪集合为空时必须在 yield_now().await 之前锁定 unknown_holder_observed。
            let confirm_tmp = ExclusiveTempDir::new_or_panic("turret-p001-confirm-yield");
            let ready_file = confirm_tmp.path().join("ready");
            let ready_str = ready_file.to_string_lossy().into_owned();
            let mut cmd_confirm = std::process::Command::new("/bin/sh");
            cmd_confirm
                .args([
                    "-c",
                    "trap '' TERM; printf 'ok\\n' > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exec sleep 30",
                    "_",
                    &ready_str,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut tree_confirm = ProcessTreeHandle::prepare(&mut cmd_confirm);
            let mut child_confirm = cmd_confirm.spawn().expect("spawn trap-term exec sleep");
            tree_confirm.attach_pid(child_confirm.id());

            for _ in 0..100 {
                if ready_file.exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(ready_file.exists(), "trap-term child should become ready");

            let confirm_monitor = PipeEofMonitor::new(true, true);
            tree_confirm.set_pipe_eof_monitor(confirm_monitor.clone());
            let confirm_closer_scheduled =
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let confirm_closer_flag = std::sync::Arc::clone(&confirm_closer_scheduled);
            let confirm_monitor_for_reap = confirm_monitor.clone();
            let mut confirm_reaped_once = false;

            let outcome_confirm = tree_confirm
                .terminate_tree_async(
                    false,
                    std::time::Duration::from_millis(30),
                    std::time::Duration::from_millis(300),
                    || {
                        if !confirm_reaped_once && matches!(child_confirm.try_wait(), Ok(Some(_))) {
                            confirm_reaped_once = true;
                            if !confirm_closer_flag.swap(true, std::sync::atomic::Ordering::SeqCst)
                            {
                                let mon = confirm_monitor_for_reap.clone();
                                tokio::spawn(async move {
                                    mon.mark_stdout_eof();
                                    mon.mark_stderr_eof();
                                });
                            }
                        }
                    },
                )
                .await;
            assert!(confirm_reaped_once, "confirm single child should be reaped");
            assert!(
                confirm_closer_scheduled.load(std::sync::atomic::Ordering::SeqCst),
                "confirm closer task should be scheduled right when child is reaped"
            );
            match outcome_confirm {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("untracked pipe holder"),
                        "expected unknown pipe holder diagnostic on confirm yield race, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed when pipes close during yield_now().await on confirm path, got {other:?}"
                ),
            }
        });
}

#[test]
fn posix_orphan_pgid_identity_bounds_and_sip_admission_matrix() {
    let mac_root = ProcessStartTime::MacOs {
        sec: 1_700_000_100,
        usec: 500_000,
    };
    let mac_reap_bound = ProcessStartTime::MacOs {
        sec: 1_700_000_102,
        usec: 250_000,
    };

    // 1. 严格生命周期闭区间 [root_start, root_reap_wall_bound] 校验
    assert!(mac_root.is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
    assert!(mac_reap_bound.is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
    assert!(ProcessStartTime::MacOs {
        sec: 1_700_000_101,
        usec: 0,
    }
    .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
    assert!(!ProcessStartTime::MacOs {
        sec: 1_700_000_100,
        usec: 499_999,
    }
    .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
    assert!(!ProcessStartTime::MacOs {
        sec: 1_700_000_102,
        usec: 250_001,
    }
    .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));
    assert!(!mac_root.is_within_root_lifetime_bounds(mac_reap_bound, mac_root));

    let linux_root = ProcessStartTime::LinuxJiffies(10_000);
    let linux_bound = ProcessStartTime::LinuxJiffies(10_050);
    assert!(linux_root.is_within_root_lifetime_bounds(linux_root, linux_bound));
    assert!(linux_bound.is_within_root_lifetime_bounds(linux_root, linux_bound));
    assert!(ProcessStartTime::LinuxJiffies(10_025)
        .is_within_root_lifetime_bounds(linux_root, linux_bound));
    assert!(!ProcessStartTime::LinuxJiffies(9_999)
        .is_within_root_lifetime_bounds(linux_root, linux_bound));
    assert!(!ProcessStartTime::LinuxJiffies(10_051)
        .is_within_root_lifetime_bounds(linux_root, linux_bound));
    assert!(!ProcessStartTime::LinuxJiffies(10_010)
        .is_within_root_lifetime_bounds(mac_root, mac_reap_bound));

    // 2. Linux /proc/uptime -> jiffies 上界换算校验
    assert_eq!(
        parse_linux_uptime_to_jiffies("123.45 200.00\n", 100),
        Some(12_346)
    );
    assert_eq!(parse_linux_uptime_to_jiffies("0.00 0.00", 100), Some(1));
    assert_eq!(parse_linux_uptime_to_jiffies("42 10", 100), Some(4_201));
    assert_eq!(
        parse_linux_uptime_to_jiffies("100.001 50.0", 1000),
        Some(100_011)
    );
    assert_eq!(parse_linux_uptime_to_jiffies("123.45 200.00", 0), None);
    assert_eq!(parse_linux_uptime_to_jiffies("", 100), None);
    assert_eq!(parse_linux_uptime_to_jiffies("abc 1.0", 100), None);
    assert_eq!(parse_linux_uptime_to_jiffies("12. 1.0", 100), None);
    assert_eq!(parse_linux_uptime_to_jiffies("12.3x 1.0", 100), None);

    // 3. 候选身份过滤：必须保留首次发现时的 cand_start，严禁漂移后采用重读值作为新基线
    let cand_initial = ProcessStartTime::MacOs {
        sec: 1_700_000_101,
        usec: 100_000,
    };
    let cand_reused = ProcessStartTime::MacOs {
        sec: 1_700_000_105,
        usec: 900_000,
    };
    assert_eq!(
        verify_candidate_descendant_identity(
            Some(cand_initial),
            Ok(true),
            Some(cand_initial),
            mac_root
        ),
        CandidateIdentityCheck::Keep(cand_initial)
    );
    assert_eq!(
        verify_candidate_descendant_identity(
            Some(cand_initial),
            Ok(true),
            Some(cand_reused),
            mac_root
        ),
        CandidateIdentityCheck::Skip
    );
    assert_eq!(
        verify_candidate_descendant_identity(Some(cand_initial), Ok(false), None, mac_root),
        CandidateIdentityCheck::Skip
    );
    assert_eq!(
        verify_candidate_descendant_identity(Some(cand_initial), Ok(true), None, mac_root),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(Some(cand_initial), Err(()), None, mac_root),
        CandidateIdentityCheck::Unverifiable
    );
    // 首次发现时已取得启动时间且早于根进程的无关进程应安全 Skip（而非 Unverifiable）
    let older_mac = ProcessStartTime::MacOs {
        sec: 1_700_000_090,
        usec: 0,
    };
    assert_eq!(
        verify_candidate_descendant_identity(Some(older_mac), Ok(true), Some(older_mac), mac_root),
        CandidateIdentityCheck::Skip
    );
    assert_eq!(
        verify_candidate_descendant_identity(
            Some(ProcessStartTime::LinuxJiffies(9_999)),
            Ok(true),
            Some(ProcessStartTime::LinuxJiffies(9_999)),
            linux_root
        ),
        CandidateIdentityCheck::Skip
    );
    // P0-02：首次发现时未能取得可靠启动时间（discovered_start == None），严禁使用后读时间建立身份基线；
    // macOS 与 Linux 均仅在内核明确返回 ESRCH（Ok(false)）时 Skip，其余一律按 Unverifiable 处理。
    assert_eq!(
        verify_candidate_descendant_identity(None, Ok(true), Some(cand_initial), mac_root),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(None, Ok(true), Some(older_mac), mac_root),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(None, Ok(false), None, mac_root),
        CandidateIdentityCheck::Skip
    );
    assert_eq!(
        verify_candidate_descendant_identity(None, Ok(true), None, mac_root),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(None, Err(()), None, mac_root),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(
            None,
            Ok(true),
            Some(ProcessStartTime::LinuxJiffies(10_025)),
            linux_root
        ),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(
            None,
            Ok(true),
            Some(ProcessStartTime::LinuxJiffies(9_999)),
            linux_root
        ),
        CandidateIdentityCheck::Unverifiable
    );
    assert_eq!(
        verify_candidate_descendant_identity(None, Ok(false), None, linux_root),
        CandidateIdentityCheck::Skip
    );
    assert_eq!(
        verify_candidate_descendant_identity(None, Err(()), None, linux_root),
        CandidateIdentityCheck::Unverifiable
    );

    // 3b. 回收上界单调不可放宽矩阵（P0-02：root_exited_early == true 严禁使用进入终止时的墙钟时间补写或放宽上界）
    let later_terminate_wall = ProcessStartTime::MacOs {
        sec: 1_700_000_110,
        usec: 0,
    };
    let post_reap_reused_cand = ProcessStartTime::MacOs {
        sec: 1_700_000_105,
        usec: 0,
    };
    let linux_later_wall = ProcessStartTime::LinuxJiffies(10_200);
    // 已锁定的回收上界在任何参数组合下均严禁放宽
    assert_eq!(
        resolve_effective_reap_wall_bound(
            Some(mac_reap_bound),
            true,
            false,
            ProcessIdentityState::DefinitelyExited,
            Some(later_terminate_wall),
        ),
        Some(mac_reap_bound)
    );
    assert_eq!(
        resolve_effective_reap_wall_bound(
            Some(mac_reap_bound),
            false,
            true,
            ProcessIdentityState::DefinitelyExited,
            Some(later_terminate_wall),
        ),
        Some(mac_reap_bound)
    );
    assert_eq!(
        resolve_effective_reap_wall_bound(
            Some(linux_bound),
            true,
            false,
            ProcessIdentityState::DefinitelyExited,
            Some(linux_later_wall),
        ),
        Some(linux_bound)
    );
    // root_exited_early == true 且此前未锁定上界时，严禁使用终止入口墙钟时间放宽上界
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            true,
            true,
            ProcessIdentityState::DefinitelyExited,
            Some(later_terminate_wall),
        ),
        None
    );
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            true,
            false,
            ProcessIdentityState::Changed,
            Some(linux_later_wall),
        ),
        None
    );
    // root_exited_early == false 但未实证根在本次终止期间存活/未回收（allow_capture_current_reap == false）同样禁止补写
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            false,
            false,
            ProcessIdentityState::DefinitelyExited,
            Some(later_terminate_wall),
        ),
        None
    );
    // 仅当 !root_exited_early && allow_capture_current_reap 且首次观测到 DefinitelyExited/Changed 才锁定
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            false,
            true,
            ProcessIdentityState::DefinitelyExited,
            Some(mac_reap_bound),
        ),
        Some(mac_reap_bound)
    );
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            false,
            true,
            ProcessIdentityState::Changed,
            Some(linux_bound),
        ),
        Some(linux_bound)
    );
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            false,
            true,
            ProcessIdentityState::Matched,
            Some(mac_reap_bound),
        ),
        None
    );
    assert_eq!(
        resolve_effective_reap_wall_bound(
            None,
            false,
            true,
            ProcessIdentityState::Unverifiable,
            Some(mac_reap_bound),
        ),
        None
    );

    // 4. macOS SIP 剥离 envp 兜底准入全条件矩阵
    let orphan_row = PsTreeRow {
        pid: 5002,
        ppid: 1,
        pgid: 5000,
    };
    let locked_bound = resolve_effective_reap_wall_bound(
        Some(mac_reap_bound),
        true,
        false,
        ProcessIdentityState::DefinitelyExited,
        Some(later_terminate_wall),
    );
    // 锁定上界下：回收前派生的真实孤儿放行，回收后进入终止前复用 PGID 的新成员必须拒绝
    assert!(can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        cand_initial,
        Some(mac_root),
        locked_bound,
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        post_reap_reused_cand,
        Some(mac_root),
        locked_bound,
    ));
    // root_exited_early == true 但未记录回收上界时，resolve 返回 None，任何 SIP 候选一律拒绝
    let missing_early_bound = resolve_effective_reap_wall_bound(
        None,
        true,
        true,
        ProcessIdentityState::DefinitelyExited,
        Some(later_terminate_wall),
    );
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        cand_initial,
        Some(mac_root),
        missing_early_bound,
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        post_reap_reused_cand,
        Some(mac_root),
        missing_early_bound,
    ));
    assert!(can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        mac_root,
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        mac_reap_bound,
        Some(mac_root),
        Some(mac_reap_bound),
    ));

    // 任一安全前置不满足一律拒绝纳入追踪
    for bad_state in [
        ProcessIdentityState::Matched,
        ProcessIdentityState::Changed,
        ProcessIdentityState::Unverifiable,
    ] {
        assert!(!can_admit_macos_sip_stripped_candidate(
            bad_state,
            orphan_row,
            5000,
            true,
            Some(501),
            501,
            cand_initial,
            Some(mac_root),
            Some(mac_reap_bound),
        ));
    }
    // 非同 PGID、等于 root_pid、未剥离 envp、不同 UID、缺 UID、缺时间边界、超出时间边界均拒绝
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        PsTreeRow {
            pid: 5002,
            ppid: 1,
            pgid: 6000,
        },
        5000,
        true,
        Some(501),
        501,
        cand_initial,
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        PsTreeRow {
            pid: 5000,
            ppid: 1,
            pgid: 5000,
        },
        5000,
        true,
        Some(501),
        501,
        cand_initial,
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        false,
        Some(501),
        501,
        cand_initial,
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(502),
        501,
        cand_initial,
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        None,
        501,
        cand_initial,
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        cand_initial,
        None,
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        cand_initial,
        Some(mac_root),
        None,
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        ProcessStartTime::MacOs {
            sec: 1_700_000_100,
            usec: 499_999,
        },
        Some(mac_root),
        Some(mac_reap_bound),
    ));
    assert!(!can_admit_macos_sip_stripped_candidate(
        ProcessIdentityState::DefinitelyExited,
        orphan_row,
        5000,
        true,
        Some(501),
        501,
        ProcessStartTime::MacOs {
            sec: 1_700_000_102,
            usec: 250_001,
        },
        Some(mac_root),
        Some(mac_reap_bound),
    ));

    // 5. 根退出/复用时进程组探活绝不可直接当 false 放行，probe_pgid == Ok(true) 必须返回 Unconfirmed
    assert!(matches!(
        evaluate_root_pgid_exit_state(
            5000,
            99,
            Some(99),
            ProcessIdentityState::DefinitelyExited,
            || Ok(true),
        ),
        RootPgidExitCheck::Unconfirmed(_)
    ));
    assert_eq!(
        evaluate_root_pgid_exit_state(
            5000,
            99,
            Some(99),
            ProcessIdentityState::DefinitelyExited,
            || Ok(false),
        ),
        RootPgidExitCheck::Exited
    );
    assert!(matches!(
        evaluate_root_pgid_exit_state(
            5000,
            99,
            Some(99),
            ProcessIdentityState::DefinitelyExited,
            || Err("probe io error".to_string()),
        ),
        RootPgidExitCheck::Unconfirmed(_)
    ));
    assert!(matches!(
        evaluate_root_pgid_exit_state(5000, 99, Some(99), ProcessIdentityState::Changed, || Ok(
            true
        ),),
        RootPgidExitCheck::Unconfirmed(_)
    ));
    assert_eq!(
        evaluate_root_pgid_exit_state(5000, 99, Some(99), ProcessIdentityState::Changed, || Ok(
            false
        ),),
        RootPgidExitCheck::Exited
    );
    assert_eq!(
        evaluate_root_pgid_exit_state(5000, 99, Some(99), ProcessIdentityState::Matched, || Ok(
            true
        ),),
        RootPgidExitCheck::StillAliveOwned
    );
    assert_eq!(
        evaluate_root_pgid_exit_state(5000, 99, Some(99), ProcessIdentityState::Matched, || Ok(
            false
        ),),
        RootPgidExitCheck::Exited
    );
    let mut probed_unverifiable = false;
    assert!(matches!(
        evaluate_root_pgid_exit_state(
            5000,
            99,
            Some(99),
            ProcessIdentityState::Unverifiable,
            || {
                probed_unverifiable = true;
                Ok(false)
            },
        ),
        RootPgidExitCheck::Unconfirmed(_)
    ));
    assert!(!probed_unverifiable);

    let mut probed_own = false;
    assert_eq!(
        evaluate_root_pgid_exit_state(
            99,
            99,
            Some(99),
            ProcessIdentityState::DefinitelyExited,
            || {
                probed_own = true;
                Ok(true)
            },
        ),
        RootPgidExitCheck::Exited
    );
    assert!(!probed_own);
}

#[test]
fn posix_orphan_pgid_runtime_unproven_returns_exit_unconfirmed_without_signaling() {
    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    fn wait_pid_file(path: &std::path::Path, label: &str) -> u32 {
        for _ in 0..150 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(parsed) = text.trim().parse::<u32>() {
                    if parsed > 1 {
                        return parsed;
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        panic!("{label} pid file not written in time: {}", path.display());
    }

    fn cleanup_pgid_and_wait(pgid: u32, target_pid: u32) {
        let _ = terminate_process_tree_step(pgid, true);
        for _ in 0..40 {
            if !is_process_alive(target_pid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    fn reap_std_child_with_tree(
        tree: &mut ProcessTreeHandle,
        child: &mut std::process::Child,
        label: &str,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if tree
                .try_wait_std_child(child)
                .unwrap_or_else(|err| panic!("poll {label} child failed: {err}"))
                .is_some()
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("{label} child did not exit within timeout");
    }

    let tmp_dir = ExclusiveTempDir::new_or_panic("turret-orphan-pgid-p002");

    // 1. 反例 A（保留既有反例）：根进程已被回收后再 attach_pid，使 root_start_time 为 None，
    //    同 PGID 孤儿清除了双因子令牌 -> 严禁发信号且返回 ExitUnconfirmed
    let unproven_pid_file = tmp_dir.path().join("unproven_orphan.pid");
    let unproven_pid_str = unproven_pid_file.to_string_lossy().into_owned();
    let mut cmd_unproven = std::process::Command::new("/bin/sh");
    cmd_unproven
        .args([
            "-c",
            "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; exit 0",
            "_",
            &unproven_pid_str,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut tree_unproven = ProcessTreeHandle::prepare(&mut cmd_unproven);
    let mut child_unproven = cmd_unproven.spawn().expect("spawn unproven root");
    let unproven_root_pid = child_unproven.id();

    let unproven_orphan_pid = wait_pid_file(&unproven_pid_file, "unproven orphan");
    let _ = child_unproven.wait().expect("reap unproven root");
    tree_unproven.attach_pid(unproven_root_pid);
    assert!(
        !tree_unproven.has_root_start_time(),
        "post-reap attach_pid must observe root_start_time == None"
    );

    let unproven_outcome = tree_unproven.terminate_tree_sync(
        true,
        std::time::Duration::from_millis(30),
        std::time::Duration::from_millis(90),
        || {},
    );
    let still_alive_after_unproven = is_process_alive(unproven_orphan_pid);
    cleanup_pgid_and_wait(unproven_root_pid, unproven_orphan_pid);

    assert!(
            still_alive_after_unproven,
            "unproven orphan pid {unproven_orphan_pid} must NOT be signaled when ownership cannot be proven"
        );
    match unproven_outcome {
            TerminationOutcome::ExitUnconfirmed(detail) => {
                assert!(
                    detail.contains("process group"),
                    "expected process group liveness diagnostic, got: {detail}"
                );
            }
            other => panic!(
                "expected ExitUnconfirmed when root exited but unproven pgid member remained alive, got {other:?}"
            ),
        }

    // 2. 反例 B（P0-02：已取得精确 root_start_time -> 根提前退出回收但未记录回收时间上界 ->
    //    延迟后以 root_exited_early == true 进入终止 -> 严禁使用进入终止时的墙钟时间补写上界放行 SIP 兜底）
    let missing_bound_pid_file = tmp_dir.path().join("missing_bound_orphan.pid");
    let missing_bound_exit_file = tmp_dir.path().join("missing_bound_root.exit");
    let missing_bound_pid_str = missing_bound_pid_file.to_string_lossy().into_owned();
    let missing_bound_exit_str = missing_bound_exit_file.to_string_lossy().into_owned();
    let mut cmd_missing_bound = std::process::Command::new("/bin/sh");
    cmd_missing_bound
        .args([
            "-c",
            "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
            "_",
            &missing_bound_pid_str,
            &missing_bound_exit_str,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut tree_missing_bound = ProcessTreeHandle::prepare(&mut cmd_missing_bound);
    let mut child_missing_bound = cmd_missing_bound.spawn().expect("spawn missing-bound root");
    let missing_bound_root_pid = child_missing_bound.id();

    let missing_bound_orphan_pid = wait_pid_file(&missing_bound_pid_file, "missing-bound orphan");
    // 根进程存活期间绑定 PID，确保捕获到精确 root_start_time（杜绝因缺 root_start_time 造成假绿）
    tree_missing_bound.attach_pid(missing_bound_root_pid);
    assert!(
        tree_missing_bound.has_root_start_time(),
        "alive attach_pid must capture exact root_start_time"
    );
    std::fs::write(&missing_bound_exit_file, b"go\n").expect("signal missing-bound root exit");
    let _ = child_missing_bound.wait().expect("reap missing-bound root");
    // 故意不调用 record_root_exited_early() 且延迟后进入 terminate_tree_sync(true, ...)
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(is_process_alive(missing_bound_orphan_pid));

    let missing_bound_outcome = tree_missing_bound.terminate_tree_sync(
        true,
        std::time::Duration::from_millis(30),
        std::time::Duration::from_millis(90),
        || {},
    );
    let still_alive_after_missing_bound = is_process_alive(missing_bound_orphan_pid);
    cleanup_pgid_and_wait(missing_bound_root_pid, missing_bound_orphan_pid);

    assert!(
            still_alive_after_missing_bound,
            "pid {missing_bound_orphan_pid} must NOT be signaled when root_exited_early=true without recorded reap bound"
        );
    match missing_bound_outcome {
        TerminationOutcome::ExitUnconfirmed(detail) => {
            assert!(
                detail.contains("process group"),
                "expected process group liveness diagnostic, got: {detail}"
            );
        }
        other => panic!(
            "expected ExitUnconfirmed when root_exited_early=true lacks reap bound, got {other:?}"
        ),
    }

    // 3. 反例 C（P0-02 真实路径：已取得 root_start_time -> 根提前退出并被回收且锁定 T_reap ->
    //    模拟管道排空延迟 -> 新进程在回收后以同 PGID/同 UID/无令牌（macOS SIP 空环境）启动 ->
    //    延迟后进入 terminate_tree_sync(true, ...) -> 严禁放宽 T_reap 误杀新进程，必须返回 ExitUnconfirmed）
    let relay_pid_file = tmp_dir.path().join("post_reap_relay.pid");
    let post_reap_root_exit_file = tmp_dir.path().join("post_reap_root.exit");
    let late_spawn_trigger_file = tmp_dir.path().join("post_reap_late.trigger");
    let late_pid_file = tmp_dir.path().join("post_reap_late.pid");
    let relay_pid_str = relay_pid_file.to_string_lossy().into_owned();
    let post_reap_root_exit_str = post_reap_root_exit_file.to_string_lossy().into_owned();
    let late_spawn_trigger_str = late_spawn_trigger_file.to_string_lossy().into_owned();
    let late_pid_str = late_pid_file.to_string_lossy().into_owned();
    let mut cmd_post_reap = std::process::Command::new("/bin/sh");
    cmd_post_reap
        .args([
            "-c",
            "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 (while [ ! -f \"$3\" ]; do sleep 0.01; done; \
                  sleep 15 >/dev/null 2>&1 & lpid=$!; \
                  printf '%s\\n' \"$lpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\") & \
                 rpid=$!; \
                 printf '%s\\n' \"$rpid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
            "_",
            &relay_pid_str,
            &post_reap_root_exit_str,
            &late_spawn_trigger_str,
            &late_pid_str,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut tree_post_reap = ProcessTreeHandle::prepare(&mut cmd_post_reap);
    let mut child_post_reap = cmd_post_reap.spawn().expect("spawn post-reap root");
    let post_reap_root_pid = child_post_reap.id();

    let relay_pid = wait_pid_file(&relay_pid_file, "post-reap relay");
    tree_post_reap.attach_pid(post_reap_root_pid);
    assert!(
        tree_post_reap.has_root_start_time(),
        "alive attach_pid must capture exact root_start_time before early exit"
    );
    std::fs::write(&post_reap_root_exit_file, b"go\n").expect("signal post-reap root exit");
    reap_std_child_with_tree(&mut tree_post_reap, &mut child_post_reap, "post-reap root");
    let post_reap_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
    assert!(
        tree_post_reap.has_reap_bound(),
        "try_wait_std_child must record exact pre-reap bound"
    );
    assert!(
        tree_post_reap
            .recorded_reap_bound_snapshot()
            .is_not_after(post_reap_after_wall),
        "recorded pre-reap bound must not exceed post-reap wall time"
    );

    // 模拟根提前回收后的管道排空延迟窗口，随后在同 PGID 内派生新成员（严格晚于 T_reap）
    std::thread::sleep(std::time::Duration::from_millis(80));
    std::fs::write(&late_spawn_trigger_file, b"go\n").expect("trigger late pgid member");
    let late_pid = wait_pid_file(&late_pid_file, "post-reap late member");
    assert_ne!(
        late_pid, relay_pid,
        "post-reap member must be freshly forked after T_reap"
    );
    let mut relay_exited = false;
    for _ in 0..150 {
        if !is_process_alive(relay_pid) {
            relay_exited = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !relay_exited {
        cleanup_pgid_and_wait(post_reap_root_pid, late_pid);
        panic!("relay pid {relay_pid} did not exit after spawning post-reap member");
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert!(
        is_process_alive(late_pid),
        "post-reap member pid {late_pid} should be alive before terminate_tree_sync"
    );

    let post_reap_outcome = tree_post_reap.terminate_tree_sync(
        true,
        std::time::Duration::from_millis(30),
        std::time::Duration::from_millis(90),
        || {},
    );
    let still_alive_after_post_reap = is_process_alive(late_pid);
    cleanup_pgid_and_wait(post_reap_root_pid, late_pid);

    assert!(
        still_alive_after_post_reap,
        "post-reap same-PGID member pid {late_pid} must NOT be signaled when started after T_reap"
    );
    match post_reap_outcome {
        TerminationOutcome::ExitUnconfirmed(detail) => {
            assert!(
                detail.contains("process group"),
                "expected process group liveness diagnostic, got: {detail}"
            );
        }
        other => {
            panic!("expected ExitUnconfirmed for post-reap same-PGID member, got {other:?}")
        }
    }

    // 4. 正例：正常在存活期 attach_pid 捕获 root_start_time -> 根派生同组 sleep 并提前退出 ->
    //    回收瞬间锁定 T_reap -> 延迟后进入 terminate_tree_sync(true, ...) -> 真实回收前孤儿仍须可靠清理
    let owned_pid_file = tmp_dir.path().join("owned_orphan.pid");
    let owned_exit_file = tmp_dir.path().join("owned_root.exit");
    let owned_pid_str = owned_pid_file.to_string_lossy().into_owned();
    let owned_exit_str = owned_exit_file.to_string_lossy().into_owned();
    let mut cmd_owned = std::process::Command::new("/bin/sh");
    cmd_owned
        .args([
            "-c",
            "sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
            "_",
            &owned_pid_str,
            &owned_exit_str,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut tree_owned = ProcessTreeHandle::prepare(&mut cmd_owned);
    let mut child_owned = cmd_owned.spawn().expect("spawn owned root");

    let owned_orphan_pid = wait_pid_file(&owned_pid_file, "owned orphan");
    tree_owned.attach_pid(child_owned.id());
    assert!(
        tree_owned.has_root_start_time(),
        "alive attach_pid must capture exact root_start_time for owned case"
    );
    std::fs::write(&owned_exit_file, b"go\n").expect("signal owned root exit");
    reap_std_child_with_tree(&mut tree_owned, &mut child_owned, "owned root");
    let owned_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
    assert!(
        tree_owned.has_reap_bound(),
        "try_wait_std_child must record exact pre-reap bound for owned case"
    );
    assert!(
        tree_owned
            .recorded_reap_bound_snapshot()
            .is_not_after(owned_after_wall),
        "owned pre-reap bound must not exceed post-reap wall time"
    );
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(is_process_alive(owned_orphan_pid));

    let owned_outcome = tree_owned.terminate_tree_sync(
        true,
        std::time::Duration::from_millis(120),
        std::time::Duration::from_millis(400),
        || {},
    );
    assert_eq!(owned_outcome, TerminationOutcome::ConfirmedExited);
    assert!(
        !is_process_alive(owned_orphan_pid),
        "owned orphan pid {owned_orphan_pid} must be terminated"
    );
}

#[test]
fn windows_system_directory_ffi_buffer_expansion_truncation_and_validation() {
    let target_wide: Vec<u16> = r"D:\WinOS\System32".encode_utf16().collect();

    // 1. 一次命中（written < cap 且存在 NUL 终止符）
    let direct = query_windows_system_directory_wide_with(64, |buf| {
        buf[..target_wide.len()].copy_from_slice(&target_wide);
        buf[target_wide.len()] = 0;
        Ok(target_wide.len() as u32)
    })
    .expect("direct buffer hit");
    assert_eq!(direct, target_wide);

    // 2. 动态扩容（初始缓冲区过小，第 1 次返回所需含 NUL 长度，第 2 次自动扩容后成功）
    let mut resize_calls = 0usize;
    let resized = query_windows_system_directory_wide_with(4, |buf| {
        resize_calls += 1;
        if buf.len() <= target_wide.len() {
            return Ok((target_wide.len() + 1) as u32);
        }
        buf[..target_wide.len()].copy_from_slice(&target_wide);
        buf[target_wide.len()] = 0;
        Ok(target_wide.len() as u32)
    })
    .expect("dynamic resize should succeed");
    assert_eq!(resize_calls, 2);
    assert_eq!(resized, target_wide);

    // 3. 临界截断保护（written == cap 必须视为缓冲不足并触发扩容重试，绝不误收截断路径）
    let mut exact_calls = 0usize;
    let exact_fit_retry = query_windows_system_directory_wide_with(target_wide.len(), |buf| {
        exact_calls += 1;
        if buf.len() == target_wide.len() {
            return Ok(target_wide.len() as u32);
        }
        buf[..target_wide.len()].copy_from_slice(&target_wide);
        buf[target_wide.len()] = 0;
        Ok(target_wide.len() as u32)
    })
    .expect("written == cap must retry with larger buffer");
    assert_eq!(exact_calls, 2);
    assert_eq!(exact_fit_retry, target_wide);

    // 4. 缺少 NUL 终止符、嵌入 NUL、返回 0、底层失败、超安全上限、持续扩容耗尽均必须报错
    assert!(query_windows_system_directory_wide_with(32, |buf| {
        buf[..target_wide.len()].copy_from_slice(&target_wide);
        buf[target_wide.len()] = u16::from(b'X');
        Ok(target_wide.len() as u32)
    })
    .is_err());

    assert!(query_windows_system_directory_wide_with(32, |buf| {
        let embedded: Vec<u16> = "C:\\Win\0\\System32".encode_utf16().collect();
        buf[..embedded.len()].copy_from_slice(&embedded);
        buf[embedded.len()] = 0;
        Ok(embedded.len() as u32)
    })
    .is_err());

    assert!(query_windows_system_directory_wide_with(32, |_| Ok(0)).is_err());
    assert!(
        query_windows_system_directory_wide_with(32, |_| Err("os error 5".to_string())).is_err()
    );
    assert!(query_windows_system_directory_wide_with(32, |_| {
        Ok((MAX_WINDOWS_SYSTEM_DIR_WIDE_LEN + 10) as u32)
    })
    .is_err());
    assert!(
        query_windows_system_directory_wide_with(4, |buf| { Ok((buf.len() + 8) as u32) }).is_err()
    );

    // 5. UTF-16 系统目录解析与 Windows 根目录推导（用于 System32 与 WinSxS 白名单）
    let (sys32_win, root_win) =
        parse_windows_system_directory(&r"C:\Windows\System32".encode_utf16().collect::<Vec<_>>())
            .expect("standard System32");
    assert_eq!(sys32_win, r"C:\Windows\System32");
    assert_eq!(root_win.as_deref(), Some(r"C:\Windows"));

    let (sys32_slash, root_slash) =
        parse_windows_system_directory(&"D:/WinNT/System32/".encode_utf16().collect::<Vec<_>>())
            .expect("slash normalized System32");
    assert_eq!(sys32_slash, r"D:\WinNT\System32");
    assert_eq!(root_slash.as_deref(), Some(r"D:\WinNT"));

    let (sys32_root_parent, root_none) =
        parse_windows_system_directory(&r"C:\System32".encode_utf16().collect::<Vec<_>>())
            .expect("drive-root parent System32");
    assert_eq!(sys32_root_parent, r"C:\System32");
    assert_eq!(root_none, None);

    // 拒绝非法路径：空、嵌入 NUL、非法 UTF-16 代理、控制字符、UNC、相对路径、上级穿越
    assert!(parse_windows_system_directory(&[]).is_err());
    assert!(parse_windows_system_directory(&[0xD800]).is_err());
    assert!(parse_windows_system_directory(
        &"C:\\Windows\0\\System32".encode_utf16().collect::<Vec<_>>()
    )
    .is_err());
    assert!(parse_windows_system_directory(
        &"C:\\Windows\n\\System32".encode_utf16().collect::<Vec<_>>()
    )
    .is_err());
    assert!(parse_windows_system_directory(
        &r"\\attacker\share\System32"
            .encode_utf16()
            .collect::<Vec<_>>()
    )
    .is_err());
    assert!(parse_windows_system_directory(
        &r"Windows\System32".encode_utf16().collect::<Vec<_>>()
    )
    .is_err());
    assert!(parse_windows_system_directory(
        &r"C:\Windows\..\Temp".encode_utf16().collect::<Vec<_>>()
    )
    .is_err());
}

#[cfg(not(platform_branch_harness))]
#[test]
fn posix_async_pre_reap_bound_terminates_early_exit_orphan_and_protects_post_reap_pgid_member() {
    // 1. 纯逻辑验证：精确时间戳偏序与单调只写一次上界（全平台必跑）
    let t_a = ProcessStartTime::MacOs {
        sec: 1_700_000_000,
        usec: 100,
    };
    let t_b = ProcessStartTime::MacOs {
        sec: 1_700_000_000,
        usec: 101,
    };
    assert!(t_a.is_not_after(t_a));
    assert!(t_a.is_not_after(t_b));
    assert!(!t_b.is_not_after(t_a));
    assert!(ProcessStartTime::LinuxJiffies(50).is_not_after(ProcessStartTime::LinuxJiffies(50)));
    assert!(ProcessStartTime::LinuxJiffies(50).is_not_after(ProcessStartTime::LinuxJiffies(51)));
    assert!(!ProcessStartTime::LinuxJiffies(52).is_not_after(ProcessStartTime::LinuxJiffies(51)));
    assert!(!ReapBoundSnapshot::from_raw(None).is_captured());
    assert!(
        ReapBoundSnapshot::from_raw(Some(t_a)).is_not_after(ReapBoundSnapshot::from_raw(Some(t_b)))
    );
    assert!(!ReapBoundSnapshot::from_raw(Some(t_b))
        .is_not_after(ReapBoundSnapshot::from_raw(Some(t_a))));

    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    // 2. 单调锁定验证：首次写入较早回收前上界后，后续更晚快照或 record_root_exited_early() 严禁放宽
    let mut mono_cmd = std::process::Command::new("/bin/sh");
    let mut mono_tree = ProcessTreeHandle::prepare(&mut mono_cmd);
    let earlier = ProcessTreeHandle::sample_pre_reap_bound();
    assert!(earlier.is_captured());
    std::thread::sleep(std::time::Duration::from_millis(20));
    let later = ProcessTreeHandle::sample_pre_reap_bound();
    assert!(later.is_captured());
    assert!(earlier.is_not_after(later));
    mono_tree.record_root_exited_early_with_bound(earlier);
    assert_eq!(mono_tree.recorded_reap_bound_snapshot(), earlier);
    mono_tree.record_root_exited_early_with_bound(later);
    mono_tree.record_root_exited_early();
    assert_eq!(mono_tree.recorded_reap_bound_snapshot(), earlier);

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime for pre-reap async test");

    async fn wait_pid_file_async(path: &std::path::Path, label: &str) -> u32 {
        for _ in 0..200 {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(parsed) = text.trim().parse::<u32>() {
                    if parsed > 1 {
                        return parsed;
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
        panic!("{label} pid file not written in time: {}", path.display());
    }

    async fn cleanup_pgid_and_wait_async(pgid: u32, target_pid: u32) {
        let _ = terminate_process_tree_step(pgid, true);
        for _ in 0..60 {
            if !is_process_alive(target_pid) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    rt.block_on(async {
            let tmp_dir = ExclusiveTempDir::new_or_panic("turret-async-prereap-p002");

            // 3. 长时 wait_tokio_child 场景：首次 poll 返回 Pending 后根进程才派生合法孤儿并退出，
            //    回收时锁定严格 <= 内核回收时刻的上界，且不能因首次 poll 过早采样而漏杀等待期间派生的合法孤儿
            let long_ready_file = tmp_dir.path().join("long_ready.flag");
            let long_trigger_file = tmp_dir.path().join("long_spawn.trigger");
            let long_orphan_file = tmp_dir.path().join("long_orphan.pid");
            let long_ready_str = long_ready_file.to_string_lossy().into_owned();
            let long_trigger_str = long_trigger_file.to_string_lossy().into_owned();
            let long_orphan_str = long_orphan_file.to_string_lossy().into_owned();

            let mut long_cmd = std::process::Command::new("/bin/sh");
            long_cmd
                .args([
                    "-c",
                    "printf 'ready\\n' > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                     while [ ! -f \"$2\" ]; do sleep 0.01; done; \
                     sleep 15 >/dev/null 2>&1 & pid=$!; \
                     printf '%s\\n' \"$pid\" > \"$3.tmp\"; mv \"$3.tmp\" \"$3\"; \
                     exit 0",
                    "_",
                    &long_ready_str,
                    &long_trigger_str,
                    &long_orphan_str,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut long_tree = ProcessTreeHandle::prepare(&mut long_cmd);
            let mut long_tokio_cmd = tokio::process::Command::from(long_cmd);
            long_tokio_cmd.kill_on_drop(true);
            let mut long_child = long_tokio_cmd.spawn().expect("spawn long-wait async root");
            let long_root_pid = long_child.id().expect("long-wait root pid");
            long_tree.attach_pid(long_root_pid);

            let ready_wait_path = long_ready_file.clone();
            let trigger_write_path = long_trigger_file.clone();
            let trigger_task = tokio::spawn(async move {
                for _ in 0..200 {
                    if ready_wait_path.exists() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                assert!(ready_wait_path.exists(), "long-wait root did not become ready");
                // 在当前线程运行时上，本任务仅在 wait_tokio_child 首次 poll 返回 Pending 后才会开始调度；
                // 延迟 60ms 后再触发根进程派生孤儿，证明长时 wait 绝不会锁死首次 poll 的过早时间戳。
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                std::fs::write(&trigger_write_path, b"go\n")
                    .expect("trigger long-wait orphan spawn");
            });

            let long_status = long_tree
                .wait_tokio_child(&mut long_child)
                .await
                .expect("wait_tokio_child should reap long-wait root");
            let long_post_reap_wall = ProcessTreeHandle::sample_pre_reap_bound();
            trigger_task.await.expect("long-wait trigger task joined");
            assert!(long_status.success());
            assert!(
                long_tree.has_reap_bound(),
                "wait_tokio_child must lock pre-reap bound upon reaping"
            );
            assert!(
                long_tree
                    .recorded_reap_bound_snapshot()
                    .is_not_after(long_post_reap_wall),
                "wait_tokio_child bound must be <= post-reap wall time"
            );

            let long_orphan_pid = wait_pid_file_async(&long_orphan_file, "long-wait orphan").await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(
                is_process_alive(long_orphan_pid),
                "long-wait orphan pid {long_orphan_pid} should remain alive before termination"
            );

            let long_outcome = long_tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(120),
                    std::time::Duration::from_millis(400),
                    || {},
                )
                .await;
            if is_process_alive(long_orphan_pid) {
                cleanup_pgid_and_wait_async(long_root_pid, long_orphan_pid).await;
                panic!(
                    "long-wait orphan pid {long_orphan_pid} was not terminated (outcome={long_outcome:?})"
                );
            }
            assert_eq!(long_outcome, TerminationOutcome::ConfirmedExited);

            // 4. 异步 wait_tokio_child 回收后同 PGID 复用反例：新进程严格晚于 T_reap 启动，严禁误杀
            let relay_pid_file = tmp_dir.path().join("async_relay.pid");
            let root_exit_file = tmp_dir.path().join("async_root.exit");
            let late_trigger_file = tmp_dir.path().join("async_late.trigger");
            let late_pid_file = tmp_dir.path().join("async_late.pid");
            let relay_pid_str = relay_pid_file.to_string_lossy().into_owned();
            let root_exit_str = root_exit_file.to_string_lossy().into_owned();
            let late_trigger_str = late_trigger_file.to_string_lossy().into_owned();
            let late_pid_str = late_pid_file.to_string_lossy().into_owned();

            let mut post_cmd = std::process::Command::new("/bin/sh");
            post_cmd
                .args([
                    "-c",
                    "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                     (while [ ! -f \"$3\" ]; do sleep 0.01; done; \
                      sleep 15 >/dev/null 2>&1 & lpid=$!; \
                      printf '%s\\n' \"$lpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\") & \
                     rpid=$!; \
                     printf '%s\\n' \"$rpid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                     while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                    "_",
                    &relay_pid_str,
                    &root_exit_str,
                    &late_trigger_str,
                    &late_pid_str,
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            let mut post_tree = ProcessTreeHandle::prepare(&mut post_cmd);
            let mut post_tokio_cmd = tokio::process::Command::from(post_cmd);
            post_tokio_cmd.kill_on_drop(true);
            let mut post_child = post_tokio_cmd.spawn().expect("spawn async post-reap root");
            let post_root_pid = post_child.id().expect("async post-reap root pid");

            let relay_pid = wait_pid_file_async(&relay_pid_file, "async post-reap relay").await;
            post_tree.attach_pid(post_root_pid);
            assert!(post_tree.has_root_start_time());
            std::fs::write(&root_exit_file, b"go\n").expect("signal async post-reap root exit");
            let post_status = post_tree
                .wait_tokio_child(&mut post_child)
                .await
                .expect("wait_tokio_child should reap post-reap root");
            let post_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
            assert!(post_status.success());
            assert!(post_tree.has_reap_bound());
            assert!(
                post_tree
                    .recorded_reap_bound_snapshot()
                    .is_not_after(post_after_wall),
                "async pre-reap bound must not exceed post-reap wall time"
            );

            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            std::fs::write(&late_trigger_file, b"go\n")
                .expect("trigger async late pgid member");
            let late_pid = wait_pid_file_async(&late_pid_file, "async post-reap late member").await;
            assert_ne!(late_pid, relay_pid);
            let mut relay_exited = false;
            for _ in 0..150 {
                if !is_process_alive(relay_pid) {
                    relay_exited = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            if !relay_exited {
                cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
                panic!("async relay pid {relay_pid} did not exit after spawning late member");
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert!(is_process_alive(late_pid));

            let post_outcome = post_tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(30),
                    std::time::Duration::from_millis(90),
                    || {},
                )
                .await;
            let still_alive_after_post = is_process_alive(late_pid);
            cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
            assert!(
                still_alive_after_post,
                "post-reap same-PGID member pid {late_pid} must NOT be signaled in async path"
            );
            match post_outcome {
                TerminationOutcome::ExitUnconfirmed(detail) => {
                    assert!(
                        detail.contains("process group"),
                        "expected process group diagnostic, got: {detail}"
                    );
                }
                other => panic!(
                    "expected ExitUnconfirmed for post-reap same-PGID member in async path, got {other:?}"
                ),
            }

            // 5. SupervisedAsyncChild::wait() 回收前上界锁定与早退孤儿清理验证
            let sup_orphan_file = tmp_dir.path().join("sup_orphan.pid");
            let sup_exit_file = tmp_dir.path().join("sup_root.exit");
            let sup_orphan_str = sup_orphan_file.to_string_lossy().into_owned();
            let sup_exit_str = sup_exit_file.to_string_lossy().into_owned();
            let mut sup_cmd = std::process::Command::new("/bin/sh");
            sup_cmd.args([
                "-c",
                "sleep 15 >/dev/null 2>&1 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 while [ ! -f \"$2\" ]; do sleep 0.01; done; exit 0",
                "_",
                &sup_orphan_str,
                &sup_exit_str,
            ]);
            let (mut sup_child, mut sup_tree) =
                spawn_supervised_async(sup_cmd).expect("spawn supervised async root");
            let sup_root_pid = sup_child.id().expect("supervised async root pid");
            let sup_orphan_pid =
                wait_pid_file_async(&sup_orphan_file, "supervised async orphan").await;
            std::fs::write(&sup_exit_file, b"go\n").expect("signal supervised async root exit");
            let sup_status = sup_child
                .wait()
                .await
                .expect("SupervisedAsyncChild::wait should succeed");
            let sup_after_wall = ProcessTreeHandle::sample_pre_reap_bound();
            assert!(sup_status.success());
            assert!(sup_tree.has_reap_bound());
            assert!(
                sup_tree
                    .recorded_reap_bound_snapshot()
                    .is_not_after(sup_after_wall),
                "SupervisedAsyncChild::wait bound must be <= post-reap wall time"
            );

            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(is_process_alive(sup_orphan_pid));
            let sup_outcome = sup_tree
                .terminate_tree_async(
                    true,
                    std::time::Duration::from_millis(120),
                    std::time::Duration::from_millis(400),
                    || {},
                )
                .await;
            if is_process_alive(sup_orphan_pid) {
                cleanup_pgid_and_wait_async(sup_root_pid, sup_orphan_pid).await;
                panic!(
                    "supervised async orphan pid {sup_orphan_pid} was not terminated (outcome={sup_outcome:?})"
                );
            }
            assert_eq!(sup_outcome, TerminationOutcome::ConfirmedExited);
        });
}

#[test]
fn rename_dir_no_replace_refuses_existing_empty_directory_atomically() {
    let tmp = ExclusiveTempDir::new_or_panic("turret-platform-rename-noreplace");
    let src_dir = tmp.path().join("src-dir");
    let dst_empty_dir = tmp.path().join("dst-empty-dir");
    std::fs::create_dir(&src_dir).expect("create src dir");
    std::fs::write(src_dir.join("payload.txt"), b"payload\n").expect("write payload");
    std::fs::create_dir(&dst_empty_dir).expect("create existing empty dst dir");

    let dst_identity_before =
        symlink_file_identity(&dst_empty_dir).expect("query existing empty dir identity");

    let err = rename_dir_no_replace(&src_dir, &dst_empty_dir)
        .expect_err("rename_dir_no_replace must atomically refuse replacing an empty directory");
    assert!(
        matches!(
            err.kind(),
            std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::Unsupported
        ),
        "expected AlreadyExists or Unsupported, got: {err:?}"
    );
    // 源目录完好、目标空目录身份未变且仍为空
    assert_eq!(
        std::fs::read(src_dir.join("payload.txt")).expect("src payload preserved"),
        b"payload\n"
    );
    assert_eq!(
        symlink_file_identity(&dst_empty_dir).expect("dst identity unchanged"),
        dst_identity_before
    );
    assert!(
        std::fs::read_dir(&dst_empty_dir)
            .expect("read dst empty dir")
            .next()
            .is_none(),
        "existing empty directory must stay empty"
    );

    let fresh_dst = tmp.path().join("fresh-dst-dir");
    if err.kind() != std::io::ErrorKind::Unsupported {
        rename_dir_no_replace(&src_dir, &fresh_dst)
            .expect("rename_dir_no_replace into nonexistent target must succeed");
        assert!(!src_dir.exists());
        assert_eq!(
            std::fs::read(fresh_dst.join("payload.txt")).expect("moved payload"),
            b"payload\n"
        );
    }
}

#[test]
fn symlink_file_identity_distinguishes_replaced_directories_and_files() {
    let tmp = ExclusiveTempDir::new_or_panic("turret-platform-file-id");
    let dir_a = tmp.path().join("target-dir");
    let dir_aside = tmp.path().join("target-dir-aside");
    std::fs::create_dir(&dir_a).expect("create original dir");
    let id_original = symlink_file_identity(&dir_a).expect("original dir identity");

    // 将原目录移走（保持原 inode/file_id 存活不被复用），再在同路径创建同名新目录
    std::fs::rename(&dir_a, &dir_aside).expect("move original dir aside");
    std::fs::create_dir(&dir_a).expect("create replacement dir at same path");
    let id_replaced = symlink_file_identity(&dir_a).expect("replacement dir identity");
    let id_moved = symlink_file_identity(&dir_aside).expect("moved original dir identity");

    assert_eq!(id_moved, id_original);
    assert_ne!(
        id_replaced, id_original,
        "replaced directory at same path must have a distinct FileIdentity"
    );
}

#[test]
fn is_symlink_or_reparse_point_and_nofollow_regular_identity_guard() {
    let tmp = ExclusiveTempDir::new_or_panic("turret-platform-reparse-guard");
    let regular_file = tmp.path().join("regular.cfg");
    let sub_dir = tmp.path().join("subdir");
    std::fs::write(&regular_file, b"[user]\n\tname = Regular\n").expect("write regular file");
    std::fs::create_dir(&sub_dir).expect("create subdir");

    assert!(!is_symlink_or_reparse_point(&regular_file).expect("check regular file reparse status"));
    assert!(!is_symlink_or_reparse_point(&sub_dir).expect("check subdir reparse status"));

    let id_lstat = symlink_file_identity(&regular_file).expect("lstat regular file identity");
    let id_nofollow =
        open_regular_file_identity_nofollow(&regular_file).expect("nofollow regular file identity");
    assert_eq!(id_nofollow, id_lstat);

    // 目录必须被 open_regular_file_identity_nofollow 拒绝
    assert!(
        open_regular_file_identity_nofollow(&sub_dir).is_err(),
        "directory must be rejected by open_regular_file_identity_nofollow"
    );

    // 跨平台无条件创建有效与悬空链接/重解析点（POSIX 使用 /bin/ln -s；Windows 优先 mklink，无特权时回退无特权 NTFS Junction `mklink /J`）
    let create_reparse_link = |target: &std::path::Path, link: &std::path::Path, dangling: bool| {
        if current_platform() == PlatformTarget::Windows {
            let mut cmd = std::process::Command::new("cmd");
            cmd.arg("/C").arg("mklink").arg(link).arg(target);
            if cmd.status().is_ok_and(|s| s.success()) {
                return;
            }
            // 无符号链接特权时使用 100% 免特权的 NTFS 目录联接点（IO_REPARSE_TAG_MOUNT_POINT）
            let junc_target = if dangling {
                let temp_target = tmp.path().join("dangling-junction-target");
                std::fs::create_dir_all(&temp_target).expect("create temp junction target");
                temp_target
            } else {
                sub_dir.clone()
            };
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(&junc_target)
                .status()
                .expect("create NTFS directory junction via mklink /J");
            assert!(status.success(), "mklink /J must succeed on Windows");
            if dangling {
                std::fs::remove_dir(&junc_target).expect("remove target to make dangling junction");
            }
        } else {
            let status = std::process::Command::new("/bin/ln")
                .arg("-s")
                .arg(target)
                .arg(link)
                .status()
                .expect("create symlink via /bin/ln");
            assert!(status.success(), "/bin/ln -s must succeed on POSIX");
        }
    };

    let link_path = tmp.path().join("link-to-regular.cfg");
    let dangling_path = tmp.path().join("dangling.lock");
    let missing_target = tmp.path().join("missing-target.cfg");
    create_reparse_link(&regular_file, &link_path, false);
    create_reparse_link(&missing_target, &dangling_path, true);

    assert!(is_symlink_or_reparse_point(&link_path).expect("detect symlink/reparse point"));
    assert!(
        open_regular_file_identity_nofollow(&link_path).is_err(),
        "symlink/reparse point must be rejected by open_regular_file_identity_nofollow"
    );
    assert!(is_symlink_or_reparse_point(&dangling_path).expect("detect dangling link/reparse"));
    assert!(
        open_regular_file_identity_nofollow(&dangling_path).is_err(),
        "dangling symlink/reparse point must be rejected by open_regular_file_identity_nofollow"
    );

    // 验证 PinnedDirectoryHandle 钉住常规目录、锚定校验子项以及拒绝链接/重解析点目录
    let pinned_root = open_pinned_directory_nofollow(tmp.path()).expect("pin temp root dir");
    assert_eq!(
        pinned_root.identity(),
        symlink_file_identity(tmp.path()).expect("lstat temp root dir")
    );
    assert_eq!(
        pinned_root
            .inspect_child_entry_nofollow("regular.cfg")
            .expect("inspect regular.cfg"),
        Some(PinnedChildEntryInfo::RegularFile(RegularFileNoFollowInfo {
            identity: id_lstat,
            nlink: 1,
            readonly: false,
        }))
    );
    assert_eq!(
        pinned_root
            .inspect_child_entry_nofollow("link-to-regular.cfg")
            .expect("inspect link-to-regular.cfg"),
        Some(PinnedChildEntryInfo::SymlinkOrReparse)
    );
    assert_eq!(
        pinned_root
            .inspect_child_entry_nofollow("dangling.lock")
            .expect("inspect dangling.lock"),
        Some(PinnedChildEntryInfo::SymlinkOrReparse)
    );
    assert_eq!(
        pinned_root
            .inspect_child_entry_nofollow("subdir")
            .expect("inspect subdir"),
        Some(PinnedChildEntryInfo::OtherFileType)
    );
    assert_eq!(
        pinned_root
            .inspect_child_entry_nofollow("does-not-exist")
            .expect("inspect nonexistent"),
        None
    );
    assert!(
        open_pinned_directory_nofollow(&link_path).is_err(),
        "open_pinned_directory_nofollow must reject symlink/reparse point"
    );
    assert!(
        open_pinned_directory_nofollow(&regular_file).is_err(),
        "open_pinned_directory_nofollow must reject regular file"
    );
}

#[test]
fn is_dir_case_sensitive_matches_actual_temp_filesystem_semantics() {
    let tmp = ExclusiveTempDir::new_or_panic("turret-platform-case-probe");
    let mixed = tmp.path().join("CaseProbeDir");
    let lower = tmp.path().join("caseprobedir");
    std::fs::create_dir(&mixed).expect("create mixed-case probe dir");
    let mixed_id = symlink_file_identity(&mixed).expect("mixed dir identity");

    let reported_case_sensitive = is_dir_case_sensitive(tmp.path());
    match symlink_file_identity(&lower) {
        Ok(lower_id) if lower_id == mixed_id => {
            assert!(
                    !reported_case_sensitive,
                    "volume treats CaseProbeDir and caseprobedir as identical, so is_dir_case_sensitive must be false"
                );
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            assert!(
                    reported_case_sensitive,
                    "volume distinguishes CaseProbeDir and caseprobedir, so is_dir_case_sensitive must be true"
                );
        }
        other => panic!("unexpected lowercase probe result: {other:?}"),
    }
}

#[cfg(not(platform_branch_harness))]
#[test]
fn supervised_async_consumer_and_confirm_tree_exited_detect_detached_pipe_descendant() {
    if !matches!(
        current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio current-thread runtime");
    rt.block_on(async {
        let tmp = ExclusiveTempDir::new_or_panic("turret-platform-confirm-exit");
        let pid_file = tmp.path().join("detached.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();

        // 子进程将增量 stderr 输出后立即派生关闭全部 stdio 的后台后代并正常退出 0
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args([
            "-c",
            "printf 'chunk-1\\nchunk-2\\n' >&2; \
                 sleep 15 </dev/null >/dev/null 2>&1 & dpid=$!; \
                 printf '%s\\n' \"$dpid\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 sleep 0.04; exit 0",
            "_",
            &pid_file_str,
        ]);

        let (mut child, mut tree) =
            spawn_supervised_async(cmd).expect("spawn supervised async child");
        let monitor = PipeEofMonitor::new(true, true);
        let received_bytes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let received_chunks = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let rb_cb = std::sync::Arc::clone(&received_bytes);
        let rc_cb = std::sync::Arc::clone(&received_chunks);

        let stdout_task = child.spawn_stdout_consumer(|_| {}, monitor.clone());
        let stderr_task = child.spawn_stderr_consumer(
            move |chunk| {
                rb_cb.fetch_add(chunk.len(), std::sync::atomic::Ordering::Relaxed);
                rc_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend_from_slice(chunk);
            },
            monitor.clone(),
        );
        tree.set_pipe_eof_monitor(monitor.clone());

        let status = child.wait().await.expect("root child wait succeeds");
        assert!(status.success());
        if let Some(t) = stdout_task {
            t.await
                .expect("join stdout consumer")
                .expect("stdout consumer ok");
        }
        if let Some(t) = stderr_task {
            t.await
                .expect("join stderr consumer")
                .expect("stderr consumer ok");
        }
        assert!(monitor.all_pipes_eof());
        assert_eq!(
            received_bytes.load(std::sync::atomic::Ordering::Relaxed),
            b"chunk-1\nchunk-2\n".len()
        );
        assert_eq!(
            *received_chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            b"chunk-1\nchunk-2\n"
        );

        let detached_pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("read detached pid")
            .trim()
            .parse()
            .expect("parse detached pid");
        assert!(is_process_alive(detached_pid));

        // 即使根正常退出且全部管道 EOF，非破坏性 confirm_tree_exited_async 必须检出存活后代并返回 ExitUnconfirmed
        let unconfirmed = tree
            .confirm_tree_exited_async(true, std::time::Duration::from_millis(80), || {
                let _ = child.try_wait();
            })
            .await;
        assert!(
            matches!(unconfirmed, TerminationOutcome::ExitUnconfirmed(_)),
            "expected ExitUnconfirmed for living pipe-closed descendant, got: {unconfirmed:?}"
        );

        // 显式终止整树后再复核：后代退出且 confirm_tree_exited_async 返回 ConfirmedExited
        let terminated = tree
            .terminate_tree_async(
                true,
                std::time::Duration::from_millis(120),
                std::time::Duration::from_millis(400),
                || {
                    let _ = child.try_wait();
                },
            )
            .await;
        if is_process_alive(detached_pid) {
            let _ = std::process::Command::new("/bin/kill")
                .args(["-9", &detached_pid.to_string()])
                .output();
        }
        assert_eq!(terminated, TerminationOutcome::ConfirmedExited);
        assert!(!is_process_alive(detached_pid));

        let confirmed = tree
            .confirm_tree_exited_async(true, std::time::Duration::from_millis(80), || {
                let _ = child.try_wait();
            })
            .await;
        assert_eq!(confirmed, TerminationOutcome::ConfirmedExited);
    });
}

#[test]
fn strip_windows_verbatim_prefix_for_cmd_handles_drive_unc_and_plain_paths() {
    assert_eq!(
        strip_windows_verbatim_prefix_for_cmd(std::path::Path::new(r"\\?\C:\repo\dir")),
        std::ffi::OsString::from(r"C:\repo\dir")
    );
    assert_eq!(
        strip_windows_verbatim_prefix_for_cmd(std::path::Path::new(
            r"\\?\UNC\fileserver\share\repo"
        )),
        std::ffi::OsString::from(r"\\fileserver\share\repo")
    );
    assert_eq!(
        strip_windows_verbatim_prefix_for_cmd(std::path::Path::new(
            r"\\?\unc\fileserver\share\dir"
        )),
        std::ffi::OsString::from(r"\\fileserver\share\dir")
    );
    assert_eq!(
        strip_windows_verbatim_prefix_for_cmd(std::path::Path::new("/tmp/plain/path")),
        std::ffi::OsString::from("/tmp/plain/path")
    );
}

#[test]
fn editor_launch_spec_builds_safe_shell_free_specs_for_all_platforms() {
    let mac_path = std::path::Path::new("/Users/dev/repo/-weird script.command");
    let mac_spec =
        build_editor_launch_spec_for_target(PlatformTarget::MacOs, mac_path).expect("macOS spec");
    assert_eq!(mac_spec.program, "open");
    assert_eq!(
        mac_spec.args,
        vec![
            std::ffi::OsString::from("-t"),
            std::ffi::OsString::from("--"),
            std::ffi::OsString::from("/Users/dev/repo/-weird script.command"),
        ]
    );
    assert!(mac_spec.wait_for_exit);

    // Windows 必须将 fs::canonicalize 产出的 \\?\ 与 \\?\UNC\ Verbatim 路径规范化为常规 Win32 路径
    let win_verbatim_drive = std::path::Path::new(r"\\?\C:\Users\dev\repo\conflict.bat");
    let win_spec = build_editor_launch_spec_for_target(PlatformTarget::Windows, win_verbatim_drive)
        .expect("Windows verbatim drive spec");
    assert_eq!(win_spec.program, "notepad.exe");
    assert_eq!(
        win_spec.args,
        vec![std::ffi::OsString::from(r"C:\Users\dev\repo\conflict.bat")]
    );
    assert!(!win_spec.wait_for_exit);
    assert_ne!(win_spec.program, "cmd");
    assert_ne!(win_spec.program, "cmd.exe");
    assert_ne!(win_spec.program, "powershell");

    let win_verbatim_unc = std::path::Path::new(r"\\?\UNC\fileserver\share\repo\src\conflict.ts");
    let win_unc_spec =
        build_editor_launch_spec_for_target(PlatformTarget::Windows, win_verbatim_unc)
            .expect("Windows verbatim UNC spec");
    assert_eq!(win_unc_spec.program, "notepad.exe");
    assert_eq!(
        win_unc_spec.args,
        vec![std::ffi::OsString::from(
            r"\\fileserver\share\repo\src\conflict.ts"
        )]
    );

    // 超长 Verbatim 路径（>= 260 UTF-16 码元）保留 \\?\ 扩展前缀，避免破坏长路径边界
    let long_tail = format!("{}\\conflict.ts", "a".repeat(265));
    let long_verbatim = format!(r"\\?\C:\{long_tail}");
    let win_long_spec = build_editor_launch_spec_for_target(
        PlatformTarget::Windows,
        std::path::Path::new(&long_verbatim),
    )
    .expect("Windows long verbatim path should preserve prefix");
    assert_eq!(
        win_long_spec.args,
        vec![std::ffi::OsString::from(&long_verbatim)]
    );

    // Windows 拒绝尾随空格、尾随点、保留设备名与非法设备命名空间
    for unsafe_win in [
        r"\\?\C:\repo\conflict.txt ",
        r"\\?\C:\repo\conflict.txt.",
        r"\\?\C:\repo\CON.txt",
        r"\\?\C:\repo\sub\nul",
        r"\\?\C:\repo\LPT1.log",
        r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\file.txt",
        r"\\.\PhysicalDrive0",
        "relative-win.txt",
        "-dash-option",
    ] {
        assert!(
            build_editor_launch_spec_for_target(
                PlatformTarget::Windows,
                std::path::Path::new(unsafe_win)
            )
            .is_err(),
            "unsafe Windows path '{unsafe_win}' must be rejected"
        );
    }

    // Linux 绝不使用通用 xdg-open，必须使用白名单纯文本编辑器并附带 `--` 选项终止符
    let linux_path = std::path::Path::new("/home/dev/repo/中文 冲突.txt");
    let linux_spec =
        build_editor_launch_spec_for_target(PlatformTarget::Linux, linux_path).expect("Linux spec");
    assert_ne!(linux_spec.program, "xdg-open");
    assert!(LINUX_SAFE_TEXT_EDITORS.contains(&linux_spec.program.as_str()));
    assert_eq!(
        linux_spec.args,
        vec![
            std::ffi::OsString::from("--"),
            std::ffi::OsString::from("/home/dev/repo/中文 冲突.txt"),
        ]
    );
    assert!(!linux_spec.wait_for_exit);

    // 三端统一拒绝非绝对路径（防止 `-` 开头选项注入）
    for rel_or_flag in ["-rf", "--help", "src/conflict.ts", ""] {
        for target in [
            PlatformTarget::MacOs,
            PlatformTarget::Windows,
            PlatformTarget::Linux,
        ] {
            assert!(
                build_editor_launch_spec_for_target(target, std::path::Path::new(rel_or_flag))
                    .is_err(),
                "non-absolute path '{rel_or_flag}' must be rejected on {target:?}"
            );
        }
    }

    // Linux 在受控 PATH 中仅采信白名单纯文本编辑器，绝不采信 xdg-open 或 Shell 注入
    let linux_bin_dir = ExclusiveTempDir::new("turret-linux-editor-path").expect("temp dir");
    let kate_bin = linux_bin_dir.path().join("kate");
    std::fs::write(&kate_bin, b"#!/bin/sh\nexit 0\n").expect("write fake kate");
    set_executable_permissions(&kate_bin).expect("chmod kate");
    let xdg_bin = linux_bin_dir.path().join("xdg-open");
    std::fs::write(&xdg_bin, b"#!/bin/sh\nexit 0\n").expect("write fake xdg-open");
    set_executable_permissions(&xdg_bin).expect("chmod xdg-open");

    let resolved_kate = resolve_editor_launch_spec_for_target(
        PlatformTarget::Linux,
        linux_path,
        Some(linux_bin_dir.path().as_os_str()),
        Some("xdg-open"),
    )
    .expect("Linux resolve ignores xdg-open and picks installed safe editor");
    assert_eq!(resolved_kate.program, "kate");
    assert_eq!(
        resolved_kate.args,
        vec![
            std::ffi::OsString::from("--"),
            std::ffi::OsString::from("/home/dev/repo/中文 冲突.txt"),
        ]
    );

    let resolved_shell_inject = resolve_editor_launch_spec_for_target(
        PlatformTarget::Linux,
        linux_path,
        Some(linux_bin_dir.path().as_os_str()),
        Some("sh -c evil"),
    )
    .expect("Linux resolve rejects shell preference");
    assert_eq!(resolved_shell_inject.program, "kate");

    // 验证当前宿主 os_adapter 与快捷构造入口完全一致，并组装为无 Shell Command
    let host_path = match current_platform() {
        PlatformTarget::Windows => std::path::Path::new(r"\\?\C:\turret\sample.txt"),
        PlatformTarget::MacOs | PlatformTarget::Linux => {
            std::path::Path::new("/tmp/turret/ sample .txt")
        }
    };
    let host_spec = build_editor_launch_spec(host_path).expect("host spec");
    assert_eq!(
        host_spec,
        os_adapter::CurrentOsAdapter::build_editor_launch_spec(host_path).expect("adapter spec")
    );
    assert_eq!(
        host_spec,
        build_editor_launch_spec_for_target(current_platform(), host_path).expect("target spec")
    );
    let std_cmd = build_editor_std_command(&host_spec);
    assert_eq!(
        std_cmd.get_program(),
        std::ffi::OsStr::new(&host_spec.program)
    );
    let actual_args: Vec<std::ffi::OsString> = std_cmd
        .get_args()
        .map(std::ffi::OsStr::to_os_string)
        .collect();
    assert_eq!(actual_args, host_spec.args);
}
