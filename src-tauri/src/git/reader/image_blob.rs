//! Git 对象库图片读取、进程树保护与有界访问。

use super::{
    build_readonly_git_command, check_cancelled, read_git_object_size_strict, run_readonly_git,
    GitRepoBinding, RawImageSource, Sha256, IMAGE_HEADER_SNIFF_BYTES, MAX_IMAGE_PREVIEW_BYTES,
    MAX_OVERSIZED_IMAGE_HASH_BYTES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform;
use std::ffi::OsString;
use std::future::Future;
use std::io::ErrorKind;
use std::pin::Pin;
use std::process::Stdio;
use std::task::Poll;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::io::ReadBuf;

/// 超大对象受控子进程树终止宽限与退出确认窗口
pub(super) const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);

pub(super) const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);

/// 受控超大 `git cat-file blob` 进程树 Drop 守卫（Future 被外部取消丢弃时兜底同步强杀整树）
pub(super) struct OversizedCatFileTreeGuard {
    tree: Option<platform::ProcessTreeHandle>,
    completed_cleanly: bool,
}

impl Drop for OversizedCatFileTreeGuard {
    fn drop(&mut self) {
        if !self.completed_cleanly {
            if let Some(mut tree) = self.tree.take() {
                tree.drop_kill_sync();
            }
        }
    }
}

/// 纯只读从 Git 对象库严格读取已知存在的图片 blob（P1-06 + P1-11）：
/// - `<= 10 MiB` 全量读取；`> 10 MiB` 通过受超时/取消与进程树回收保护的异步管道流式哈希并仅保留 64 KiB 头部；
/// - 对象大小或正文读取失败一律返回明确结构化错误（`details.reason = "git_object_read_failed"`），绝不静默伪装成缺侧。
pub(super) async fn read_git_blob_image_source_required(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    side_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<RawImageSource, AppError> {
    let byte_size =
        read_git_object_size_strict(runner, binding, blob_oid, side_label, cancel).await?;

    if byte_size <= MAX_IMAGE_PREVIEW_BYTES {
        let args = [
            OsString::from("cat-file"),
            OsString::from("blob"),
            OsString::from(blob_oid),
        ];
        let output =
            run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
        if output.cancelled {
            return Err(AppError::cancelled(
                None,
                "Git image blob read cancelled",
                None,
                None,
            ));
        }
        if !output.success {
            return Err(AppError::git_error(
                format!(
                    "Failed to read {side_label} Git image blob '{blob_oid}': {}",
                    output.sanitized_stderr()
                ),
                output.status_code,
                Some(output.sanitized_stderr()),
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
                "exitCode": output.status_code,
                "stderr": output.sanitized_stderr(),
            })));
        }
        let mut hasher = Sha256::new();
        hasher.update(&output.stdout);
        let fingerprint = format!("sha256:{}", hasher.finalize_hex());
        let actual_size = output.stdout.len() as u64;
        return Ok(RawImageSource::InMemory {
            bytes: output.stdout,
            byte_size: actual_size,
            fingerprint,
        });
    }

    // > 10 MiB 的 Git blob：受超时/取消与 ProcessTreeHandle 回收保护的恒定内存流式读取（显式绑定 GIT_DIR / GIT_WORK_TREE）
    check_cancelled(cancel, "Git oversized image blob read cancelled")?;
    let cat_args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(blob_oid),
    ];
    let mut std_cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &[],
        &cat_args,
    )?;
    let mut tree = platform::ProcessTreeHandle::prepare(&mut std_cmd);
    let pipe_monitor = platform::PipeEofMonitor::new(true, false);
    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let mut tokio_cmd = tokio::process::Command::from(std_cmd);
    tokio_cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = tokio_cmd.spawn().map_err(|err| {
        AppError::io_error(format!(
            "Failed spawning git cat-file for {side_label} oversized image blob '{blob_oid}': {err}"
        ))
    })?;
    if let Some(pid) = child.id() {
        tree.attach_pid(pid);
    }

    let mut guard = OversizedCatFileTreeGuard {
        tree: Some(tree),
        completed_cleanly: false,
    };

    let Some(mut stdout) = child.stdout.take() else {
        pipe_monitor.mark_stdout_eof();
        let mut status_opt = if let Some(tree_ref) = guard.tree.as_mut() {
            tree_ref.try_wait_tokio_child(&mut child).ok().flatten()
        } else {
            child.try_wait().ok().flatten()
        };
        let root_exited_early = status_opt.is_some();
        if let Some(tree_ref) = guard.tree.as_mut() {
            let _ = tree_ref
                .terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(st)) = child.try_wait() {
                                status_opt = Some(st);
                            }
                        }
                    },
                )
                .await;
        }
        let _ = child.start_kill();
        if status_opt.is_none() {
            let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree_ref) = guard.tree.as_mut() {
                    tree_ref.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await;
        }
        guard.completed_cleanly = true;
        return Err(AppError::git_error(
            format!("Missing stdout pipe for {side_label} Git image blob '{blob_oid}'"),
            None,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
        })));
    };

    enum StreamStep {
        Bytes(usize),
        ReadErr(std::io::Error),
        Cancelled,
        TimedOut,
    }

    let deadline = tokio::time::Instant::now() + READONLY_GIT_TIMEOUT;
    let mut prefix = Vec::with_capacity(IMAGE_HEADER_SNIFF_BYTES);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total_read = 0u64;
    let mut hit_cap = false;
    let mut cancelled = false;
    let mut timed_out = false;
    let mut read_err: Option<std::io::Error> = None;

    loop {
        if total_read >= MAX_OVERSIZED_IMAGE_HASH_BYTES {
            hit_cap = true;
            break;
        }
        let step = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
            let stdout_ref = &mut stdout;
            let buf_ref = &mut buf[..];
            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(StreamStep::Cancelled);
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(StreamStep::TimedOut);
                }
                let mut read_buf = ReadBuf::new(&mut *buf_ref);
                match Pin::new(&mut *stdout_ref).poll_read(cx, &mut read_buf) {
                    Poll::Ready(Ok(())) => Poll::Ready(StreamStep::Bytes(read_buf.filled().len())),
                    Poll::Ready(Err(err)) => Poll::Ready(StreamStep::ReadErr(err)),
                    Poll::Pending => Poll::Pending,
                }
            })
            .await
        };

        match step {
            StreamStep::Bytes(0) => {
                pipe_monitor.mark_stdout_eof();
                break;
            }
            StreamStep::Bytes(n) => {
                if prefix.len() < IMAGE_HEADER_SNIFF_BYTES {
                    let take = (IMAGE_HEADER_SNIFF_BYTES - prefix.len()).min(n);
                    prefix.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            StreamStep::ReadErr(err) if err.kind() == ErrorKind::Interrupted => continue,
            StreamStep::ReadErr(err) => {
                pipe_monitor.mark_stdout_failed();
                read_err = Some(err);
                break;
            }
            StreamStep::Cancelled => {
                cancelled = true;
                break;
            }
            StreamStep::TimedOut => {
                timed_out = true;
                break;
            }
        }
    }

    drop(stdout);

    if hit_cap || cancelled || timed_out || read_err.is_some() {
        if !pipe_monitor.is_stdout_eof() && !pipe_monitor.is_stdout_failed() {
            pipe_monitor.mark_stdout_eof();
        }
        let mut status_opt = if let Some(tree_ref) = guard.tree.as_mut() {
            tree_ref.try_wait_tokio_child(&mut child).ok().flatten()
        } else {
            child.try_wait().ok().flatten()
        };
        let root_exited_early = status_opt.is_some();
        if let Some(tree_ref) = guard.tree.as_mut() {
            let _ = tree_ref
                .terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(st)) = child.try_wait() {
                                status_opt = Some(st);
                            }
                        }
                    },
                )
                .await;
        }
        let _ = child.start_kill();
        if status_opt.is_none() {
            let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree_ref) = guard.tree.as_mut() {
                    tree_ref.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await;
        }
        guard.completed_cleanly = true;

        if cancelled {
            return Err(AppError::cancelled(
                None,
                format!("Cancelled reading {side_label} oversized Git image blob '{blob_oid}'"),
                None,
                None,
            ));
        }
        if timed_out {
            return Err(AppError::git_error(
                format!(
                    "Timed out reading {side_label} oversized Git image blob '{blob_oid}' after {}s",
                    READONLY_GIT_TIMEOUT.as_secs()
                ),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
                "timedOut": true,
            })));
        }
        if let Some(err) = read_err {
            return Err(AppError::git_error(
                format!("Failed streaming {side_label} Git image blob '{blob_oid}': {err}"),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
            })));
        }

        // 达到 256 MiB 哈希预算上限后安全终止进程树并返回有界指纹
        hasher.update(b"\0git-blob-capped\0");
        hasher.update(blob_oid.as_bytes());
        hasher.update(&byte_size.to_be_bytes());
        let fingerprint = format!("sha256:{}", hasher.finalize_hex());
        return Ok(RawImageSource::Oversized {
            prefix,
            byte_size: total_read.max(byte_size),
            fingerprint,
        });
    }

    // 正常读到 EOF 后在剩余截止时间与取消令牌约束下回收退出码
    enum WaitStep {
        Exited(std::io::Result<std::process::ExitStatus>),
        Cancelled,
        TimedOut,
    }

    let wait_step = {
        let mut cancel_fut = std::pin::pin!(async {
            match cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
        let mut wait_fut = std::pin::pin!(async {
            if let Some(tree_ref) = guard.tree.as_mut() {
                tree_ref.wait_tokio_child(&mut child).await
            } else {
                child.wait().await
            }
        });
        std::future::poll_fn(|cx| {
            if cancel_fut.as_mut().poll(cx).is_ready() {
                return Poll::Ready(WaitStep::Cancelled);
            }
            if timeout_fut.as_mut().poll(cx).is_ready() {
                return Poll::Ready(WaitStep::TimedOut);
            }
            match wait_fut.as_mut().poll(cx) {
                Poll::Ready(res) => Poll::Ready(WaitStep::Exited(res)),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    };

    match wait_step {
        WaitStep::Exited(Ok(status)) => {
            guard.completed_cleanly = true;
            if !status.success() {
                return Err(AppError::git_error(
                    format!(
                        "git cat-file failed for {side_label} oversized image blob '{blob_oid}' (exit={:?})",
                        status.code()
                    ),
                    status.code(),
                    None,
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "git_object_read_failed",
                    "side": side_label,
                    "blobOid": blob_oid,
                    "exitCode": status.code(),
                })));
            }
        }
        WaitStep::Exited(Err(err)) => {
            guard.completed_cleanly = true;
            return Err(AppError::git_error(
                format!(
                    "Failed waiting git cat-file for {side_label} oversized image blob '{blob_oid}': {err}"
                ),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
            })));
        }
        WaitStep::Cancelled | WaitStep::TimedOut => {
            let is_cancel = matches!(wait_step, WaitStep::Cancelled);
            let mut status_opt = if let Some(tree_ref) = guard.tree.as_mut() {
                tree_ref.try_wait_tokio_child(&mut child).ok().flatten()
            } else {
                child.try_wait().ok().flatten()
            };
            let root_exited_early = status_opt.is_some();
            if let Some(tree_ref) = guard.tree.as_mut() {
                let _ = tree_ref
                    .terminate_tree_async(
                        root_exited_early,
                        PROCESS_TERM_GRACE,
                        POST_KILL_CONFIRM_TIMEOUT,
                        || {
                            if status_opt.is_none() {
                                if let Ok(Some(st)) = child.try_wait() {
                                    status_opt = Some(st);
                                }
                            }
                        },
                    )
                    .await;
            }
            let _ = child.start_kill();
            if status_opt.is_none() {
                let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                    if let Some(tree_ref) = guard.tree.as_mut() {
                        tree_ref.wait_tokio_child(&mut child).await
                    } else {
                        child.wait().await
                    }
                })
                .await;
            }
            guard.completed_cleanly = true;
            if is_cancel {
                return Err(AppError::cancelled(
                    None,
                    format!("Cancelled waiting {side_label} oversized Git image blob '{blob_oid}'"),
                    None,
                    None,
                ));
            }
            return Err(AppError::git_error(
                format!("Timed out waiting git cat-file for {side_label} image blob '{blob_oid}'"),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
                "timedOut": true,
            })));
        }
    }

    let fingerprint = format!("sha256:{}", hasher.finalize_hex());
    Ok(RawImageSource::Oversized {
        prefix,
        byte_size: total_read.max(byte_size),
        fingerprint,
    })
}
