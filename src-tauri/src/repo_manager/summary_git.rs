use super::*;

/// 读取 `FETCH_HEAD` 最后修改时间戳（毫秒）；linked worktree 同时检查 `git_dir` 与 `common_dir` 取较新值
pub(super) fn read_last_fetch_timestamp_ms(git_dir: &Path, common_dir: &Path) -> Option<u64> {
    let read_ts = |dir: &Path| -> Option<u64> {
        let modified = fs::metadata(dir.join("FETCH_HEAD")).ok()?.modified().ok()?;
        let millis = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
        u64::try_from(millis)
            .ok()
            .map(|val| val.min(MAX_JS_SAFE_INT))
    };

    let local_ts = read_ts(git_dir);
    let common_ts = if common_dir != git_dir {
        read_ts(common_dir)
    } else {
        None
    };

    match (local_ts, common_ts) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

pub(super) fn is_summary_protected_env_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_DIR"
            | "GIT_WORK_TREE"
            | "GIT_COMMON_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_OBJECT_DIRECTORY"
            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | "GIT_OPTIONAL_LOCKS"
            | "GIT_TERMINAL_PROMPT"
            | "GCM_INTERACTIVE"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "SSH_ASKPASS_REQUIRE"
            | "GIT_SSH_COMMAND"
            | "GIT_SSH"
    )
}

/// 构造轻量只读 Git 摘要探测命令（应用跨平台进程策略、背景非交互、受控隔离环境变量覆盖、严禁刷新 Index；可选是否显式绑定 `--git-dir`）
pub(super) fn build_readonly_git_summary_command(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    worktree_root: &Path,
    explicit_git_dir: Option<&Path>,
    args: &[&str],
) -> std::process::Command {
    let target = platform::current_platform();
    let program = env_state.resolve_git_program_os(None);
    let template_spec = platform::build_git_command_spec(
        target,
        None,
        &[],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    let mut os_args: Vec<OsString> = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("gc.auto=0"),
        OsString::from("-c"),
        OsString::from("diff.autoRefreshIndex=false"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
    ];
    if let Some(git_dir) = explicit_git_dir {
        os_args.push(OsString::from("--git-dir"));
        os_args.push(git_dir.as_os_str().to_os_string());
        os_args.push(OsString::from("--work-tree"));
        os_args.push(worktree_root.as_os_str().to_os_string());
    } else {
        os_args.push(OsString::from("-C"));
        os_args.push(worktree_root.as_os_str().to_os_string());
    }
    for arg in args {
        os_args.push(OsString::from(arg));
    }

    let os_spec = OsCommandSpec {
        program,
        args: os_args,
        cwd: Some(worktree_root.to_path_buf()),
        policy: template_spec.policy,
    };
    let mut cmd = platform::build_std_command_os(&os_spec);
    // P0-R9-01：先注入默认隔离覆盖，再按后覆盖前叠加 extra_envs，确保部分覆盖时同步摘要命令仍携带完整隔离环境
    let default_envs = env_state.default_git_env_overrides();
    for (k, v) in default_envs.iter().chain(extra_envs.iter()) {
        if !is_summary_protected_env_key(k) {
            cmd.env(k, v);
        }
    }
    cmd.env("PATH", env_state.merged_path_env());
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd
}

#[derive(Default)]
pub(super) struct SyncPipeCollector {
    buf: Vec<u8>,
    done: bool,
    failed: bool,
}

pub(super) fn spawn_sync_summary_pipe_reader(
    mut reader: fs::File,
    pipe_monitor: platform::PipeEofMonitor,
    is_stdout: bool,
) -> Arc<(StdMutex<SyncPipeCollector>, Condvar)> {
    let shared = Arc::new((StdMutex::new(SyncPipeCollector::default()), Condvar::new()));
    let worker_shared = Arc::clone(&shared);
    // 线程启动失败分支仍需使用 pipe_monitor，这里克隆一份移入读取线程
    let thread_pipe_monitor = pipe_monitor.clone();
    let spawn_res = std::thread::Builder::new()
        .name(if is_stdout {
            "turret-bm-stdout".to_string()
        } else {
            "turret-bm-stderr".to_string()
        })
        .spawn(move || {
            let mut chunk = [0u8; 4096];
            let mut saw_eof = false;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        saw_eof = true;
                        if is_stdout {
                            thread_pipe_monitor.mark_stdout_eof();
                        } else {
                            thread_pipe_monitor.mark_stderr_eof();
                        }
                        break;
                    }
                    Ok(n) => {
                        let mut guard = lock_mutex(&worker_shared.0);
                        guard.buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => {
                        if is_stdout {
                            thread_pipe_monitor.mark_stdout_failed();
                        } else {
                            thread_pipe_monitor.mark_stderr_failed();
                        }
                        break;
                    }
                }
            }
            let mut guard = lock_mutex(&worker_shared.0);
            guard.done = true;
            guard.failed = !saw_eof;
            worker_shared.1.notify_all();
        });
    if spawn_res.is_err() {
        if is_stdout {
            pipe_monitor.mark_stdout_failed();
        } else {
            pipe_monitor.mark_stderr_failed();
        }
        let mut guard = lock_mutex(&shared.0);
        guard.done = true;
        guard.failed = true;
        shared.1.notify_all();
    }
    shared
}

pub(super) fn wait_sync_pipe_until(
    collector: &(StdMutex<SyncPipeCollector>, Condvar),
    deadline: Instant,
) -> (bool, bool, Vec<u8>) {
    let mut guard = lock_mutex(&collector.0);
    while !guard.done {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let (next_guard, wait_res) = collector
            .1
            .wait_timeout(guard, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
        if wait_res.timed_out() && !guard.done {
            break;
        }
    }
    (guard.done, guard.failed, guard.buf.clone())
}

/// 通过 `crate::platform::spawn_supervised_std` 受监管并带超时执行同步只读 Git 摘要命令（超时自动整树终止；启动前强制核验最终 Command 隔离完整性，P0-R9-01）
pub(super) fn run_supervised_std_summary_cmd(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Option<Vec<u8>> {
    if env_state.ensure_git_isolation_ready_for_command(&cmd).is_err() {
        return None;
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    let deadline = Instant::now() + timeout;
    let (mut child, mut tree) = platform::spawn_supervised_std(cmd).ok()?;
    let stdout_file = child.take_stdout();
    let stderr_file = child.take_stderr();
    let pipe_monitor = platform::PipeEofMonitor::new(stdout_file.is_some(), stderr_file.is_some());
    let stdout_collector =
        stdout_file.map(|file| spawn_sync_summary_pipe_reader(file, pipe_monitor.clone(), true));
    let stderr_collector =
        stderr_file.map(|file| spawn_sync_summary_pipe_reader(file, pipe_monitor.clone(), false));
    tree.set_pipe_eof_monitor(pipe_monitor);

    let mut poll_sleep = Duration::from_millis(1);
    let mut exit_status: Option<std::process::ExitStatus> = None;
    let mut timed_out = false;

    loop {
        let pre_reap = platform::ProcessTreeHandle::sample_pre_reap_bound();
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap);
                break;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(poll_sleep.min(remaining));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
            }
            Err(_) => {
                timed_out = true;
                break;
            }
        }
    }

    let mut stdout_bytes = Vec::new();
    let mut pipe_failed = false;
    if !timed_out {
        if let Some(ref c) = stdout_collector {
            let (done, failed, bytes) = wait_sync_pipe_until(c, deadline);
            stdout_bytes = bytes;
            if !done {
                timed_out = true;
            }
            pipe_failed |= failed;
        }
        if !timed_out {
            if let Some(ref c) = stderr_collector {
                let (done, failed, _) = wait_sync_pipe_until(c, deadline);
                if !done {
                    timed_out = true;
                }
                pipe_failed |= failed;
            }
        }
    }

    if timed_out {
        let root_exited_early = exit_status.is_some();
        let _ = tree.terminate_tree_sync(
            root_exited_early,
            Duration::from_millis(150),
            Duration::from_millis(300),
            || {
                if exit_status.is_none() {
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                    }
                }
            },
        );
        if exit_status.is_none() {
            let _ = child.kill();
            let _ = child.try_wait();
        }
        return None;
    }

    if pipe_failed {
        return None;
    }
    if exit_status.is_some_and(|status| status.success()) {
        Some(stdout_bytes)
    } else {
        None
    }
}

/// 通过 `ProcessRunner`（底层 `platform::spawn_supervised_async`）受监管并带超时异步执行只读 Git 摘要命令
pub(super) async fn run_supervised_async_summary_cmd(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    timeout: Duration,
) -> Option<Vec<u8>> {
    let runner = ProcessRunner::new(env_state.clone());
    let output = runner.run_command(cmd, None, Some(timeout)).await.ok()?;
    if output.success && !output.cancelled && !output.timed_out && !output.stream_drain_timed_out {
        Some(output.stdout)
    } else {
        None
    }
}

/// 校验 `git rev-parse --show-toplevel --git-dir --git-common-dir --is-inside-work-tree` 原始输出是否与预期规范身份精确一致（P1-09 / P1-10）
pub(super) fn verify_rev_parse_identity_output(
    expected: &CanonicalRepoPaths,
    stdout: &[u8],
) -> Result<(), AppError> {
    let mut raw_lines: Vec<&[u8]> = stdout
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .collect();
    if raw_lines.last().is_some_and(|line| line.is_empty()) {
        raw_lines.pop();
    }
    if raw_lines.len() != 4 {
        return Err(AppError::invalid_input(format!(
            "Path is not a valid Git repository (unexpected rev-parse output): {}",
            expected.worktree_root.display()
        )));
    }
    if raw_lines[3] != b"true" {
        return Err(AppError::invalid_input(format!(
            "Path is not inside a valid Git worktree: {}",
            expected.worktree_root.display()
        )));
    }

    let parse_and_canon =
        |raw: &[u8], base_for_relative: Option<&Path>| -> Result<PathBuf, AppError> {
            let p = platform::path_buf_from_raw_bytes(raw).map_err(|err| {
                AppError::invalid_input(format!("Invalid path returned by git rev-parse: {err}"))
            })?;
            let resolved = if p.is_absolute() {
                p
            } else if let Some(base) = base_for_relative {
                base.join(p)
            } else {
                p
            };
            fs::canonicalize(&resolved).map_err(|err| {
                AppError::invalid_input(format!(
                    "Failed to canonicalize git rev-parse path '{}': {err}",
                    resolved.display()
                ))
            })
        };

    let actual_wt = parse_and_canon(raw_lines[0], None)?;
    let actual_git = parse_and_canon(raw_lines[1], Some(&expected.worktree_root))?;
    let actual_common = parse_and_canon(raw_lines[2], Some(&expected.worktree_root))?;

    if actual_wt == expected.worktree_root
        && actual_git == expected.git_dir
        && actual_common == expected.common_dir
    {
        Ok(())
    } else {
        Err(AppError::invalid_input(format!(
            "Real Git identity mismatch at '{}': expected git_dir='{}', actual git_dir='{}'",
            expected.worktree_root.display(),
            expected.git_dir.display(),
            actual_git.display()
        )))
    }
}

/// 同步通过真实 Git `rev-parse` 验证候选规范仓库的真实工作区、`git_dir` 与 `common_dir` 身份（拒绝空 `.git` 等伪仓库，P1-09）
pub(super) fn verify_real_git_repo_identity_sync(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    expected: &CanonicalRepoPaths,
    timeout: Duration,
) -> Result<(), AppError> {
    env_state.ensure_git_isolation_ready(extra_envs)?;
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        &expected.worktree_root,
        None,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
            "--is-inside-work-tree",
        ],
    );
    env_state.ensure_git_isolation_ready_for_command(&cmd)?;
    let stdout = run_supervised_std_summary_cmd(env_state, cmd, timeout).ok_or_else(|| {
        AppError::invalid_input(format!(
            "Path is not a valid Git repository: {}",
            expected.worktree_root.display()
        ))
    })?;
    verify_rev_parse_identity_output(expected, &stdout)
}

/// 异步通过受监管真实 Git `rev-parse` 验证候选规范仓库身份（P1-09 / P2-07）
pub(super) async fn verify_real_git_repo_identity_async(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    expected: &CanonicalRepoPaths,
    timeout: Duration,
) -> Result<(), AppError> {
    env_state.ensure_git_isolation_ready(extra_envs)?;
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        &expected.worktree_root,
        None,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
            "--is-inside-work-tree",
        ],
    );
    env_state.ensure_git_isolation_ready_for_command(&cmd)?;
    let stdout = run_supervised_async_summary_cmd(env_state, cmd, timeout)
        .await
        .ok_or_else(|| {
            AppError::invalid_input(format!(
                "Path is not a valid Git repository: {}",
                expected.worktree_root.display()
            ))
        })?;
    let expected_owned = expected.clone();
    tokio::task::spawn_blocking(move || verify_rev_parse_identity_output(&expected_owned, &stdout))
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining real git identity verification task: {err}"
            ))
        })?
}

pub(super) fn parse_ahead_behind_stdout(stdout: &[u8]) -> (u32, u32) {
    let text = String::from_utf8_lossy(stdout);
    let mut parts = text.split_whitespace();
    let ahead = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let behind = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    (ahead, behind)
}

pub(super) fn parse_symbolic_ref_line(stdout: &[u8]) -> Option<String> {
    let line = stdout
        .split(|&b| b == b'\n')
        .next()
        .map(|raw| raw.strip_suffix(b"\r").unwrap_or(raw))?;
    let text = std::str::from_utf8(line).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}
