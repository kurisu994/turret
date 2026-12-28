//! Windows 受监管异步子进程封装与专用管道读取线程

use super::super::process_termination::TaskAbortGuard;
use super::ffi::{
    CreateEventW, GetExitCodeProcess, OwnedWinHandle, SetEvent, WaitForMultipleObjects, INFINITE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use super::process_spawn::{
    kill_win_handle, spawn_windows_suspended_and_assign_job, try_wait_win_handle,
};
use super::process_tree::OsProcessTreeState;
use std::os::windows::process::ExitStatusExt;

#[allow(dead_code)]
pub(crate) struct OsSupervisedAsyncChild {
    h_process: std::sync::Arc<OwnedWinHandle>,
    pid: u32,
    stdout_file: Option<std::fs::File>,
    stderr_file: Option<std::fs::File>,
    exit_status: Option<std::process::ExitStatus>,
}

#[allow(dead_code)]
pub(crate) fn spawn_supervised_async(
    mut cmd: std::process::Command,
    _token: super::super::ProcessTreeToken,
) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
    let env_cleared = super::super::is_command_env_cleared(&mut cmd);
    let spawned = spawn_windows_suspended_and_assign_job(&cmd, env_cleared)?;
    let state = OsProcessTreeState::from_assigned_job(spawned.pid, spawned.job);
    let child = OsSupervisedAsyncChild {
        h_process: std::sync::Arc::new(spawned.h_process),
        pid: spawned.pid,
        stdout_file: Some(spawned.stdout_file),
        stderr_file: Some(spawned.stderr_file),
        exit_status: None,
    };
    Ok((child, state))
}

/// Windows 端保持原有管道行为，直接复用受监管异步启动路径
pub(crate) fn spawn_supervised_async_with_stderr_pty(
    cmd: std::process::Command,
    token: super::super::ProcessTreeToken,
) -> std::io::Result<(OsSupervisedAsyncChild, OsProcessTreeState)> {
    spawn_supervised_async(cmd, token)
}

fn spawn_dedicated_file_reader(
    thread_name: &'static str,
    mut file: std::fs::File,
    sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
    let thread_eof = std::sync::Arc::clone(&eof_flag);
    let thread_failed = std::sync::Arc::clone(&failed_flag);
    let spawn_res = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            use std::io::Read;

            struct ThreadFailGuard {
                failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
                saw_eof: bool,
            }

            impl Drop for ThreadFailGuard {
                fn drop(&mut self) {
                    if !self.saw_eof {
                        self.failed_flag
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }

            let mut guard = ThreadFailGuard {
                failed_flag: thread_failed,
                saw_eof: false,
            };
            let mut buf = [0u8; 8192];
            let outcome = loop {
                match file.read(&mut buf) {
                    Ok(0) => {
                        guard.saw_eof = true;
                        thread_eof.store(true, std::sync::atomic::Ordering::Release);
                        break Ok(());
                    }
                    Ok(n) => {
                        let mut sink_guard = sink
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        sink_guard.extend_from_slice(&buf[..n]);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        guard
                            .failed_flag
                            .store(true, std::sync::atomic::Ordering::Release);
                        break Err(err);
                    }
                }
            };
            let _ = tx.send(outcome);
        });

    match spawn_res {
        Ok(_join_handle) => {
            let abort_guard = TaskAbortGuard::new(eof_flag, std::sync::Arc::clone(&failed_flag));
            tokio::spawn(async move {
                let result = match rx.await {
                    Ok(res) => res,
                    Err(_) => {
                        failed_flag.store(true, std::sync::atomic::Ordering::Release);
                        Err(std::io::Error::other(
                            "Windows pipe reader thread exited without reporting EOF",
                        ))
                    }
                };
                abort_guard.mark_completed();
                result
            })
        }
        Err(err) => {
            failed_flag.store(true, std::sync::atomic::Ordering::Release);
            tokio::spawn(async move {
                Err(std::io::Error::new(
                    err.kind(),
                    format!(
                        "Failed to spawn dedicated Windows reader thread '{thread_name}': {err}"
                    ),
                ))
            })
        }
    }
}

#[allow(dead_code)]
fn spawn_dedicated_file_reader_with_consumer<F>(
    thread_name: &'static str,
    mut file: std::fs::File,
    mut on_chunk: F,
    eof_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> tokio::task::JoinHandle<std::io::Result<()>>
where
    F: FnMut(&[u8]) + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<()>>();
    let thread_eof = std::sync::Arc::clone(&eof_flag);
    let thread_failed = std::sync::Arc::clone(&failed_flag);
    let spawn_res = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            use std::io::Read;

            struct ThreadFailGuard {
                failed_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
                saw_eof: bool,
            }

            impl Drop for ThreadFailGuard {
                fn drop(&mut self) {
                    if !self.saw_eof {
                        self.failed_flag
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }

            let mut guard = ThreadFailGuard {
                failed_flag: thread_failed,
                saw_eof: false,
            };
            let mut buf = [0u8; 8192];
            let outcome = loop {
                match file.read(&mut buf) {
                    Ok(0) => {
                        guard.saw_eof = true;
                        thread_eof.store(true, std::sync::atomic::Ordering::Release);
                        break Ok(());
                    }
                    Ok(n) => {
                        on_chunk(&buf[..n]);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        guard
                            .failed_flag
                            .store(true, std::sync::atomic::Ordering::Release);
                        break Err(err);
                    }
                }
            };
            let _ = tx.send(outcome);
        });

    match spawn_res {
        Ok(_join_handle) => {
            let abort_guard = TaskAbortGuard::new(eof_flag, std::sync::Arc::clone(&failed_flag));
            tokio::spawn(async move {
                let result = match rx.await {
                    Ok(res) => res,
                    Err(_) => {
                        failed_flag.store(true, std::sync::atomic::Ordering::Release);
                        Err(std::io::Error::other(
                            "Windows streaming pipe reader thread exited without reporting EOF",
                        ))
                    }
                };
                abort_guard.mark_completed();
                result
            })
        }
        Err(err) => {
            failed_flag.store(true, std::sync::atomic::Ordering::Release);
            tokio::spawn(async move {
                Err(std::io::Error::new(
                    err.kind(),
                    format!(
                        "Failed to spawn dedicated Windows streaming reader thread '{thread_name}': {err}"
                    ),
                ))
            })
        }
    }
}

#[allow(dead_code)]
impl OsSupervisedAsyncChild {
    pub(crate) fn id(&self) -> Option<u32> {
        Some(self.pid)
    }

    pub(crate) fn spawn_stdout_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        let file = self.stdout_file.take()?;
        Some(spawn_dedicated_file_reader(
            "turret-win-stdout",
            file,
            sink,
            monitor.stdout_flag(),
            monitor.stdout_failed_flag(),
        ))
    }

    pub(crate) fn spawn_stderr_reader(
        &mut self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>> {
        let file = self.stderr_file.take()?;
        Some(spawn_dedicated_file_reader(
            "turret-win-stderr",
            file,
            sink,
            monitor.stderr_flag(),
            monitor.stderr_failed_flag(),
        ))
    }

    pub(crate) fn spawn_stdout_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let file = self.stdout_file.take()?;
        Some(spawn_dedicated_file_reader_with_consumer(
            "turret-win-stdout-stream",
            file,
            on_chunk,
            monitor.stdout_flag(),
            monitor.stdout_failed_flag(),
        ))
    }

    pub(crate) fn spawn_stderr_consumer<F>(
        &mut self,
        on_chunk: F,
        monitor: super::super::PipeEofMonitor,
    ) -> Option<tokio::task::JoinHandle<std::io::Result<()>>>
    where
        F: FnMut(&[u8]) + Send + 'static,
    {
        let file = self.stderr_file.take()?;
        Some(spawn_dedicated_file_reader_with_consumer(
            "turret-win-stderr-stream",
            file,
            on_chunk,
            monitor.stderr_flag(),
            monitor.stderr_failed_flag(),
        ))
    }

    pub(crate) async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if let Some(status) = self.exit_status {
            return Ok(status);
        }
        let raw_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if raw_event.is_null() || raw_event == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let abort_event = std::sync::Arc::new(OwnedWinHandle(raw_event));

        struct WaitAbortGuard {
            abort_event: std::sync::Arc<OwnedWinHandle>,
            completed: bool,
        }
        impl WaitAbortGuard {
            fn mark_completed(mut self) {
                self.completed = true;
            }
        }
        impl Drop for WaitAbortGuard {
            fn drop(&mut self) {
                if !self.completed {
                    unsafe {
                        let _ = SetEvent(self.abort_event.raw());
                    }
                }
            }
        }

        let drop_guard = WaitAbortGuard {
            abort_event: std::sync::Arc::clone(&abort_event),
            completed: false,
        };
        let h_process = std::sync::Arc::clone(&self.h_process);
        let (tx, rx) = tokio::sync::oneshot::channel::<std::io::Result<u32>>();
        std::thread::Builder::new()
            .name("turret-win-wait".to_string())
            .spawn(move || {
                let handles = [h_process.raw(), abort_event.raw()];
                let wait_rc = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                let res = if wait_rc == WAIT_OBJECT_0 {
                    let mut code: u32 = 0;
                    if unsafe { GetExitCodeProcess(h_process.raw(), &mut code) } == 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(code)
                    }
                } else if wait_rc == WAIT_OBJECT_0 + 1 {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "Windows process wait aborted",
                    ))
                } else {
                    Err(std::io::Error::last_os_error())
                };
                let _ = tx.send(res);
            })
            .map_err(|err| {
                std::io::Error::new(
                    err.kind(),
                    format!("Failed to spawn dedicated Windows wait thread: {err}"),
                )
            })?;

        let wait_res = rx.await.map_err(|_| {
            std::io::Error::other("Windows process wait thread exited without result")
        })?;

        drop_guard.mark_completed();
        let code = wait_res?;
        let status = std::process::ExitStatus::from_raw(code);
        self.exit_status = Some(status);
        Ok(status)
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        try_wait_win_handle(self.h_process.raw(), &mut self.exit_status)
    }

    pub(crate) fn start_kill(&mut self) -> std::io::Result<()> {
        kill_win_handle(self.h_process.raw(), &self.exit_status)
    }
}
