//! 隔离只读 Git 子进程管道读取与进程树回收。

use super::RepoGitPaths;
use crate::env_fix::EnvFixState;
#[cfg(test)]
use crate::ipc::AppError;
use crate::platform;
use crate::platform::AuthMode;
use crate::platform::PathResolutionMode;
use crate::platform::PipeEofMonitor;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::Condvar;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

/// 为 Git CLI 环境变量准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
pub(super) fn path_for_git_env(path: &Path) -> std::ffi::OsString {
    if platform::current_platform() == platform::PlatformTarget::Windows {
        if let Some(text) = path.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                return std::ffi::OsString::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = text.strip_prefix(r"\\?\") {
                let bytes = rest.as_bytes();
                if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    return std::ffi::OsString::from(rest);
                }
            }
        }
    }
    path.as_os_str().to_os_string()
}

pub(super) fn is_state_probe_protected_env_key(key: &OsStr) -> bool {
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
    )
}

pub(super) fn build_isolated_readonly_git_command(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    args: &[&str],
) -> std::process::Command {
    let policy_spec = platform::build_git_command_spec(
        platform::current_platform(),
        None,
        args,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let git_program = env_state.resolve_git_program_os(None);
    let mut cmd = std::process::Command::new(&git_program);
    cmd.args(args);
    cmd.current_dir(&paths.worktree_root);
    platform::strip_inherited_git_env(&mut cmd);
    platform::apply_platform_process_flags(&mut cmd, &policy_spec.policy);
    platform::prepare_process_group(&mut cmd);
    for (k, v) in extra_envs {
        if !is_state_probe_protected_env_key(k) {
            cmd.env(k, v);
        }
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_DIR", path_for_git_env(&paths.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&paths.worktree_root));
    if paths.common_dir != paths.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&paths.common_dir));
    }
    cmd.env("PATH", env_state.merged_path_env());
    cmd
}

#[derive(Default)]
pub(super) struct StreamCollector {
    buf: Vec<u8>,
    done: bool,
    err: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum PipeStreamKind {
    Stdout,
    Stderr,
}

impl PipeStreamKind {
    fn mark_eof(self, monitor: &PipeEofMonitor) {
        match self {
            Self::Stdout => monitor.mark_stdout_eof(),
            Self::Stderr => monitor.mark_stderr_eof(),
        }
    }

    fn mark_failed(self, monitor: &PipeEofMonitor) {
        match self {
            Self::Stdout => monitor.mark_stdout_failed(),
            Self::Stderr => monitor.mark_stderr_failed(),
        }
    }
}

pub(super) fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
    pipe_monitor: PipeEofMonitor,
    stream_kind: PipeStreamKind,
) -> Arc<(Mutex<StreamCollector>, Condvar)> {
    let shared = Arc::new((Mutex::new(StreamCollector::default()), Condvar::new()));
    let thread_shared = Arc::clone(&shared);
    let thread_pipe_monitor = pipe_monitor.clone();
    let thread_name = match stream_kind {
        PipeStreamKind::Stdout => "turret-git-stdout",
        PipeStreamKind::Stderr => "turret-git-stderr",
    };
    let spawn_res = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            struct DoneGuard {
                shared: Arc<(Mutex<StreamCollector>, Condvar)>,
                pipe_monitor: PipeEofMonitor,
                stream_kind: PipeStreamKind,
                saw_eof: bool,
            }
            impl Drop for DoneGuard {
                fn drop(&mut self) {
                    if !self.saw_eof {
                        self.stream_kind.mark_failed(&self.pipe_monitor);
                    }
                    let (lock, cvar) = &*self.shared;
                    let mut guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !guard.done {
                        if !self.saw_eof && guard.err.is_none() {
                            guard.err = Some("pipe reader exited before observing EOF".to_string());
                        }
                        guard.done = true;
                        cvar.notify_all();
                    }
                }
            }

            let mut done_guard = DoneGuard {
                shared: Arc::clone(&thread_shared),
                pipe_monitor: thread_pipe_monitor,
                stream_kind,
                saw_eof: false,
            };
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        done_guard.saw_eof = true;
                        done_guard.stream_kind.mark_eof(&done_guard.pipe_monitor);
                        break;
                    }
                    Ok(n) => {
                        let (lock, _) = &*thread_shared;
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => {
                        done_guard.stream_kind.mark_failed(&done_guard.pipe_monitor);
                        let (lock, _) = &*thread_shared;
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.err = Some(err.to_string());
                        break;
                    }
                }
            }
        });

    if let Err(err) = spawn_res {
        stream_kind.mark_failed(&pipe_monitor);
        let (lock, cvar) = &*shared;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.err = Some(format!("failed to spawn pipe reader thread: {err}"));
        guard.done = true;
        cvar.notify_all();
    }
    shared
}

/// 在统一截止时间前等待流收集器完成或截止到达，严禁无期限阻塞于 `join()`
pub(super) fn wait_stream_until_deadline(
    collector: &Arc<(Mutex<StreamCollector>, Condvar)>,
    deadline: Instant,
) -> (bool, Vec<u8>, Option<String>) {
    let (lock, cvar) = &**collector;
    let mut guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !guard.done {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let (next_guard, wait_res) = cvar
            .wait_timeout(guard, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
        if wait_res.timed_out() && !guard.done {
            break;
        }
    }
    (guard.done, guard.buf.clone(), guard.err.clone())
}

pub(super) fn reap_with_try_wait(
    mut try_wait_fn: impl FnMut() -> std::io::Result<Option<std::process::ExitStatus>>,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    if exit_status.is_some() {
        return;
    }
    let deadline = Instant::now() + max_wait;
    let mut poll_sleep = Duration::from_millis(1);
    loop {
        match try_wait_fn() {
            Ok(Some(status)) => {
                *exit_status = Some(status);
                return;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return;
                }
                std::thread::sleep(poll_sleep.min(deadline.saturating_duration_since(now)));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(15));
            }
            Err(_) => return,
        }
    }
}

pub(super) fn reap_supervised_child_bounded(
    child: &mut platform::SupervisedStdChild,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    reap_with_try_wait(|| child.try_wait(), exit_status, max_wait);
}

#[cfg(test)]
pub(super) fn reap_child_bounded(
    child: &mut std::process::Child,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    reap_with_try_wait(|| child.try_wait(), exit_status, max_wait);
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(super) struct ProcessTreeTerminationReport {
    pub(super) exit_status: Option<std::process::ExitStatus>,
    pub(super) term_error: Option<String>,
    pub(super) force_kill_error: Option<String>,
}

#[cfg(test)]
pub(super) fn terminate_process_tree_on_timeout_with<F>(
    child: &mut std::process::Child,
    child_pid: u32,
    mut terminate_step: F,
) -> ProcessTreeTerminationReport
where
    F: FnMut(u32, bool) -> std::io::Result<()>,
{
    let mut report = ProcessTreeTerminationReport::default();

    if let Err(term_err) = terminate_step(child_pid, false) {
        report.term_error = Some(term_err.to_string());
    }

    let grace_deadline = Instant::now() + Duration::from_millis(200);
    while Instant::now() < grace_deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                report.exit_status = Some(status);
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break,
        }
    }

    // 兜底对整组发送 SIGKILL 以清理抗拒 SIGTERM 的孙进程，防止管道读线程永久挂起
    if let Err(kill_err) = terminate_step(child_pid, true) {
        report.force_kill_error = Some(kill_err.to_string());
        let _ = child.kill();
    }

    if report.exit_status.is_none() {
        reap_child_bounded(child, &mut report.exit_status, Duration::from_secs(1));
        if report.exit_status.is_none() {
            let _ = child.kill();
            reap_child_bounded(child, &mut report.exit_status, Duration::from_millis(200));
        }
    }

    report
}

#[cfg(test)]
pub(super) fn build_timeout_termination_error(
    context: &str,
    timeout: Duration,
    stderr: &[u8],
    report: ProcessTreeTerminationReport,
) -> AppError {
    let stderr_text = String::from_utf8_lossy(stderr).into_owned();
    let trimmed_stderr = stderr_text.trim();
    let stderr_opt = (!trimmed_stderr.is_empty()).then_some(stderr_text.clone());

    if let Some(kill_err) = report.force_kill_error {
        let mut msg = format!(
            "{context} timed out after {}ms and process-tree force kill failed: {kill_err}",
            timeout.as_millis()
        );
        if let Some(term_err) = report.term_error {
            msg.push_str(&format!(" (graceful SIGTERM error: {term_err})"));
        }
        if !trimmed_stderr.is_empty() {
            msg.push_str(&format!("; stderr: {trimmed_stderr}"));
        }
        return AppError::io_error(msg);
    }

    let mut msg = format!("{context} timed out after {}ms", timeout.as_millis());
    if let Some(term_err) = report.term_error {
        msg.push_str(&format!(" (graceful termination warning: {term_err})"));
    }
    AppError::git_error(
        msg,
        report.exit_status.and_then(|s| s.code()),
        stderr_opt,
        None,
        None,
        None,
    )
}
