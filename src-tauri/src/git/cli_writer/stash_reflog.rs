//! Stash reflog 枚举、唯一 OID 身份匹配、写后保留态实测与基于标准 Git 原语的防误删删除（W3A-R3-P0-02 / P1-08）：
//! - 在 Turret 单仓写锁内先纯只读枚举并校验唯一 OID（0 条返 `NotFound`，>=2 条返 `DuplicateAmbiguous`）；
//! - 最多 2 轮定位（应对 `update-ref -d` CAS 失配或 `files` 后端检测到 `refs/stash` / `logs/refs/stash` 漂移）；
//! - 临写前零 `.await` `pre_spawn_check`：复核取消、物理仓库节点身份、只读检查外部锁、只读核对 `files` 后端字节快照并获取 `SessionLaunchPermit`；
//! - 彻底移除手写 `packed-refs`/多文件落盘回滚黑魔法，兼容 `files` 与 `reftable` 后端：
//!   - 末条（`total_count == 1`）：执行 `git -c color.ui=false update-ref --no-deref -d refs/stash <expected_oid_lower>`（原生 CAS 防误删）；
//!   - 多条（`total_count > 1`）：执行 `git -c color.ui=false -c core.quotePath=false stash drop stash@{idx}`。

use super::commit_oid::sanitize_hook_diagnostic;
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error, enrich_spawned_abnormal_output_error,
    enrich_spawned_process_failure_error, is_abnormal_spawned_write_output, is_valid_hex_oid,
    verify_handle_live_identity_sync,
};
use super::write_errors::{
    classify_git_write_error_with_common_dir, detect_external_lock_from_stderr_with_common_dir,
};
use super::write_support::{
    build_readonly_aux_git_command, build_write_git_command_with_auth_and_envs, check_cancelled,
};
use super::{AUX_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader;
use crate::ipc::AppError;
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// 进程内按规范 `common_dir` 共享的 Stash 引用写互斥锁注册表（使用 `Weak` 自动回收无引用条目，W3A-R4-P0-04）
static COMMON_DIR_STASH_MUTEXES: OnceLock<StdMutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>> =
    OnceLock::new();

fn canonical_common_dir_lock_key(common_dir: &Path) -> PathBuf {
    fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf())
}

fn get_or_create_common_dir_stash_mutex(common_dir: &Path) -> Arc<AsyncMutex<()>> {
    let key = canonical_common_dir_lock_key(common_dir);
    let registry = COMMON_DIR_STASH_MUTEXES.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
        return existing;
    }
    let created = Arc::new(AsyncMutex::new(()));
    map.insert(key, Arc::downgrade(&created));
    created
}

/// 为共享同一规范 `common_dir` 的全部工作树（主工作树与 linked worktree）获取进程内 Stash 引用写互斥锁（W3A-R4-P0-04）：
/// - 始终在各自 `RepoHandle` 的单仓写队列内部调用（统一分层锁序 `write_mutex(git_dir) -> stash_mutex(common_dir)`），无环绝不死锁；
/// - 排队等待期间使用零宏 `std::future::poll_fn` 实时响应 `cancel` 与 `session_token` 关闭。
pub(crate) async fn acquire_common_dir_stash_mutex_cancellable(
    common_dir: &Path,
    operation_id: &str,
    op_label: &str,
    session_token: &RepoSessionToken,
    cancel: Option<&CancellationToken>,
) -> Result<OwnedMutexGuard<()>, AppError> {
    if session_token.is_closed() {
        return Err(AppError::stale_state(
            format!("{op_label}在等待共享 Stash 写锁前仓库会话已关闭，已中止执行"),
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{op_label}在等待共享 Stash 写锁前已取消"),
            None,
            None,
        ));
    }

    let mutex = get_or_create_common_dir_stash_mutex(common_dir);
    if let Ok(guard) = Arc::clone(&mutex).try_lock_owned() {
        return Ok(guard);
    }

    let mut lock_fut = std::pin::pin!(mutex.lock_owned());
    let mut cancel_fut = std::pin::pin!(async {
        if let Some(tok) = cancel {
            tok.cancelled().await;
        } else {
            std::future::pending::<()>().await;
        }
    });
    let mut session_closed_fut = std::pin::pin!(session_token.closed());

    std::future::poll_fn(|cx| {
        if session_token.is_closed() {
            return std::task::Poll::Ready(Err(AppError::stale_state(
                format!("{op_label}在等待跨工作树共享 Stash 写锁期间仓库会话已关闭，已中止执行"),
                Some(operation_id.to_string()),
                None,
                None,
            )));
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return std::task::Poll::Ready(Err(AppError::cancelled(
                Some(operation_id.to_string()),
                format!("{op_label}在等待跨工作树共享 Stash 写锁期间已取消"),
                None,
                None,
            )));
        }
        if let std::task::Poll::Ready(guard) = lock_fut.as_mut().poll(cx) {
            if session_token.is_closed() {
                drop(guard);
                return std::task::Poll::Ready(Err(AppError::stale_state(
                    format!("{op_label}在获取共享 Stash 写锁瞬间仓库会话已关闭，已中止执行"),
                    Some(operation_id.to_string()),
                    None,
                    None,
                )));
            }
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                drop(guard);
                return std::task::Poll::Ready(Err(AppError::cancelled(
                    Some(operation_id.to_string()),
                    format!("{op_label}在获取共享 Stash 写锁瞬间已取消"),
                    None,
                    None,
                )));
            }
            return std::task::Poll::Ready(Ok(guard));
        }
        if cancel.is_some() && cancel_fut.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(AppError::cancelled(
                Some(operation_id.to_string()),
                format!("{op_label}在等待跨工作树共享 Stash 写锁期间已取消"),
                None,
                None,
            )));
        }
        if session_closed_fut.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(AppError::stale_state(
                format!("{op_label}在等待跨工作树共享 Stash 写锁期间仓库会话已关闭，已中止执行"),
                Some(operation_id.to_string()),
                None,
                None,
            )));
        }
        std::task::Poll::Pending
    })
    .await
}

/// 写锁内实时枚举得到的单条 Stash reflog 身份定位与消息
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LiveStashRefEntry {
    pub(super) stash_oid: String,
    pub(super) ref_name: String,
    pub(super) base_commit_oid: Option<String>,
    pub(super) message: String,
}

/// 按 OID 校验删除 Stash 的结构化结果（精确区分已删、已消失、重复歧义与外部锁，并携带实际成功定位轮次的写前快照供撤销栈校验，R2-01 / R2-02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AtomicStashDropOutcome {
    /// 校验与标准 Git 原语删除全部成功，返回实际成功定位轮次的完整写前列表、精确位置与 `logs/refs/stash` 原始字节
    Dropped {
        pre_entries: Vec<LiveStashRefEntry>,
        dropped_index: usize,
        is_files_backend: bool,
        pre_logs_bytes: Option<Vec<u8>>,
    },
    /// 目标 OID 已不在 `refs/stash` reflog 中（零误删）
    NotFound,
    /// 存在多条相同 OID 的重复记录（零误删）
    DuplicateAmbiguous {
        count: usize,
        matching_refs: Vec<String>,
    },
    /// 检测到外部进程持有 `refs/stash.lock` / `logs/refs/stash.lock` / `packed-refs.lock`（绝不删除外部锁）
    ExternalLock { lock_path: String },
}

/// 测试专用钩子：覆盖初次枚举后竞态（`before_lock`）与紧邻 `pre_spawn_check` 前的取消/关仓/物理替换/漂移窗口（`after_prepare_before_commit`）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct StashDropTestHooks {
    pub(crate) before_lock: Option<Box<dyn FnOnce() + Send + 'static>>,
    pub(crate) after_prepare_before_commit: Option<Box<dyn FnOnce() + Send + 'static>>,
}

/// Stash `git log -g` 只读枚举最大 stdout 内存预算（32 MiB，与撤销栈列表预算对齐，R3-10）
const MAX_STASH_LOG_STDOUT_BYTES: usize = 32 * 1024 * 1024;

/// `refs/stash` 单文件有界读取上限（64 KiB，R3-10）
const MAX_STASH_REF_FILE_BYTES: usize = 64 * 1024;

/// `logs/refs/stash` 驻留内存上限（16 MiB，超出时切换为 O(1) 流式 SHA-256 摘要保护正向一致性并降级撤销快照，R3-10）
const MAX_STASH_LOGS_IN_MEMORY_BYTES: usize = 16 * 1024 * 1024;

/// 有界流式文件快照：限制内存上限的同时完整保留临写前漂移核对能力（R3-10）
#[derive(Debug, Clone, PartialEq, Eq)]
enum BoundedFileSnapshot {
    Missing,
    InMemory(Vec<u8>),
    OversizedDigest { byte_len: u64, sha256_hex: String },
}

impl BoundedFileSnapshot {
    fn into_in_memory_bytes(self) -> Option<Vec<u8>> {
        match self {
            Self::InMemory(bytes) => Some(bytes),
            Self::Missing | Self::OversizedDigest { .. } => None,
        }
    }
}

/// 解析 `git rev-parse --show-ref-format` 标准输出：
/// 仅对明确的 `files` / `reftable` 返回确定结论；对 Git 2.40–2.44 原样回显 `--show-ref-format`
/// 或其他未知输出一律返回 `None` 以转入兼容后端探测（R3-17）
pub(crate) fn parse_show_ref_format_output(stdout: &str) -> Option<bool> {
    match stdout.trim().to_ascii_lowercase().as_str() {
        "files" => Some(true),
        "reftable" => Some(false),
        _ => None,
    }
}

/// 兼容探测仓库当前是否使用 `files` 引用后端（当 `git rev-parse --show-ref-format` 不可用或原样回显时使用，兼容 Git 2.40+，R3-17）：
/// 检查 `.git/reftable`（含 common_dir 与 git_dir）以及 `config` 中的 `extensions.refStorage` 配置。
pub(crate) fn detect_files_ref_backend_compat_sync(git_dir: &Path, common_dir: &Path) -> bool {
    if common_dir.join("reftable").is_dir() || git_dir.join("reftable").is_dir() {
        return false;
    }
    for dir in [common_dir, git_dir] {
        let cfg_path = dir.join("config");
        let Ok(BoundedFileSnapshot::InMemory(bytes)) =
            read_optional_file_bounded_snapshot_sync(&cfg_path, 4 * 1024 * 1024)
        else {
            continue;
        };
        if config_bytes_declare_non_files_ref_storage(&bytes) {
            return false;
        }
    }
    true
}

fn config_bytes_declare_non_files_ref_storage(bytes: &[u8]) -> bool {
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line
            .strip_suffix(b"\r")
            .unwrap_or(raw_line)
            .trim_ascii();
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close_idx) = line.iter().position(|&b| b == b']') {
                let section = line[1..close_idx].trim_ascii();
                in_extensions = section.eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq_idx) = line.iter().position(|&b| b == b'=') {
            let key = line[..eq_idx].trim_ascii();
            if key.eq_ignore_ascii_case(b"refstorage") {
                let raw_val = &line[eq_idx + 1..];
                let without_comment = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                let val = without_comment.trim_ascii();
                if !val.is_empty() && !val.eq_ignore_ascii_case(b"files") {
                    return true;
                }
            }
        }
    }
    false
}

/// 纯只读探测仓库当前 ref 存储后端是否为 `files`（兼容 Git 2.40 原样回显 `--show-ref-format` 且不拒绝 `reftable`，R3-17）
async fn detect_ref_storage_format_is_files(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--show-ref-format"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command_with_stdout_limit(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT), 4096)
        .await?;
    if out.output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检测仓库引用存储格式已取消",
            None,
            None,
        ));
    }
    if out.output.success && !out.stdout_limit_reached {
        if let Some(is_files) = parse_show_ref_format_output(&out.output.stdout_lossy()) {
            return Ok(is_files);
        }
    }
    let gd = ctx.git_dir.clone();
    let cd = ctx.common_dir.clone();
    tokio::task::spawn_blocking(move || detect_files_ref_backend_compat_sync(&gd, &cd))
        .await
        .map_err(|err| AppError::internal_error(format!("兼容探测引用存储后端任务失败: {err}")))
}

/// 以严格有界内存流式读取可选文件：体积 `<= max_in_memory_bytes` 时返回 `InMemory(bytes)`，
/// 超出上限时立即释放缓冲区并以 O(1) 内存流式计算 SHA-256 返回 `OversizedDigest`，杜绝无界 `fs::read`（R3-10）
fn read_optional_file_bounded_snapshot_sync(
    path: &Path,
    max_in_memory_bytes: usize,
) -> Result<BoundedFileSnapshot, AppError> {
    use std::io::Read;

    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(BoundedFileSnapshot::Missing),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取 Stash 引用状态文件 '{}' 失败: {err}",
                sanitize_hook_diagnostic(&path.to_string_lossy())
            )));
        }
    };
    let mut in_memory: Option<Vec<u8>> = Some(Vec::new());
    let mut hasher = reader::Sha256::new();
    let mut total_len = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                hasher.update(chunk);
                total_len = total_len.saturating_add(n as u64);
                if let Some(ref mut vec) = in_memory {
                    if vec.len().saturating_add(n) <= max_in_memory_bytes {
                        vec.extend_from_slice(chunk);
                    } else {
                        in_memory = None;
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "流式读取 Stash 引用状态文件 '{}' 失败: {err}",
                    sanitize_hook_diagnostic(&path.to_string_lossy())
                )));
            }
        }
    }
    Ok(match in_memory {
        Some(bytes) => BoundedFileSnapshot::InMemory(bytes),
        None => BoundedFileSnapshot::OversizedDigest {
            byte_len: total_len,
            sha256_hex: hasher.finalize_hex(),
        },
    })
}

/// 同步只读检查 Stash 删除相关的外部锁文件是否存在（绝不删除外部锁），命中时返回脱敏后的锁路径
fn detect_live_stash_drop_lock_sync(common_dir: &Path, is_last_entry: bool) -> Option<String> {
    let mut candidates = vec![
        common_dir.join("refs").join("stash.lock"),
        common_dir.join("logs").join("refs").join("stash.lock"),
    ];
    if is_last_entry && fs::symlink_metadata(common_dir.join("packed-refs")).is_ok() {
        candidates.push(common_dir.join("packed-refs.lock"));
    }
    for lock_path in candidates {
        if fs::symlink_metadata(&lock_path).is_ok() {
            return Some(sanitize_hook_diagnostic(&lock_path.to_string_lossy()));
        }
    }
    None
}

/// 在写锁内纯只读实时枚举 `refs/stash` reflog 中全部条目的 `(stash_oid, stash@{n}, base_commit_oid)`
pub(super) async fn enumerate_stash_reflog_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<LiveStashRefEntry>, AppError> {
    let verify_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from("refs/stash"),
    ];
    let verify_cmd = build_readonly_aux_git_command(runner, ctx, &verify_args, extra_envs)?;
    let verify_out = runner
        .run_command(verify_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if verify_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Stash 引用已取消",
            None,
            None,
        ));
    }
    if !verify_out.success {
        if verify_out.status_code == Some(1) {
            return Ok(Vec::new());
        }
        return Err(classify_git_write_error_with_common_dir(
            &verify_out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git rev-parse refs/stash",
        ));
    }

    let log_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("-g"),
        OsString::from("--no-show-signature"),
        OsString::from("--format=tformat:%H%x00%gd%x00%P%x00%gs%x00%s%x00"),
        OsString::from("refs/stash"),
        OsString::from("--"),
    ];
    let log_cmd = build_readonly_aux_git_command(runner, ctx, &log_args, extra_envs)?;
    let bounded_log = runner
        .run_command_with_stdout_limit(
            log_cmd,
            ctx.cancel.as_ref(),
            Some(AUX_GIT_TIMEOUT),
            MAX_STASH_LOG_STDOUT_BYTES,
        )
        .await?;
    if bounded_log.output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "枚举 Stash reflog 已取消",
            None,
            None,
        ));
    }
    if bounded_log.stdout_limit_reached {
        return Err(AppError::invalid_input(format!(
            "Stash reflog 输出超过内存预算上限（{MAX_STASH_LOG_STDOUT_BYTES} 字节），已拒绝无界读取"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "stash_reflog_stdout_limit_exceeded",
            "maxStdoutBytes": MAX_STASH_LOG_STDOUT_BYTES,
        })));
    }
    let log_out = bounded_log.output;
    if !log_out.success {
        return Err(classify_git_write_error_with_common_dir(
            &log_out,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git log -g refs/stash",
        ));
    }

    let mut parts: Vec<&[u8]> = log_out.stdout.split(|&b| b == 0).collect();
    if parts
        .last()
        .is_some_and(|tail| tail.iter().all(u8::is_ascii_whitespace))
    {
        parts.pop();
    }
    let mut entries = Vec::new();
    let (quints, _remainder) = parts.as_chunks::<5>();
    for (idx, chunk) in quints.iter().enumerate() {
        let oid = String::from_utf8_lossy(chunk[0]).trim().to_ascii_lowercase();
        let raw_sel = String::from_utf8_lossy(chunk[1]);
        let parents_raw = String::from_utf8_lossy(chunk[2]);
        let reflog_msg = String::from_utf8_lossy(chunk[3]).trim().to_string();
        let subject_msg = String::from_utf8_lossy(chunk[4]).trim().to_string();
        let base_commit_oid = parents_raw
            .split_ascii_whitespace()
            .next()
            .map(str::to_ascii_lowercase)
            .filter(|tok| is_valid_hex_oid(tok));
        let fallback = u32::try_from(idx).unwrap_or(u32::MAX);
        let (_parsed_idx, ref_name) = reader::parse_stash_reflog_selector(&raw_sel, fallback);
        if is_valid_hex_oid(&oid) {
            let message = if !reflog_msg.is_empty() {
                reflog_msg
            } else if !subject_msg.is_empty() {
                subject_msg
            } else {
                format!("Restored stash {}", &oid[..oid.len().min(8)])
            };
            entries.push(LiveStashRefEntry {
                stash_oid: oid,
                ref_name,
                base_commit_oid,
                message,
            });
        }
    }
    Ok(entries)
}

/// 按稳定 OID 要求严格唯一匹配：0 条返回 `StaleState`，多条重复返回 `RepoConflict`
pub(super) fn resolve_unique_stash_entry<'a>(
    entries: &'a [LiveStashRefEntry],
    expected_oid_lower: &str,
    ctx: &WriteContext,
    op_label: &str,
) -> Result<&'a LiveStashRefEntry, AppError> {
    let matches: Vec<&LiveStashRefEntry> = entries
        .iter()
        .filter(|item| item.stash_oid == expected_oid_lower)
        .collect();
    match matches.len() {
        0 => Err(AppError::stale_state(
            format!(
                "未在当前 Stash 列表中找到预期条目（OID {expected_oid_lower}），Stash 列表已变化，已拒绝执行{op_label}"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )),
        1 => Ok(matches[0]),
        dup_count => {
            let refs: Vec<String> = matches.iter().map(|m| m.ref_name.clone()).collect();
            Err(AppError::repo_conflict(
                format!(
                    "当前 Stash 列表中存在 {dup_count} 条相同提交 OID（{expected_oid_lower}）的重复记录（{}），为避免误操作其他备份已拒绝执行{op_label}",
                    refs.join(", ")
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "ambiguous_duplicate_stash_oid",
                "expectedStashOid": expected_oid_lower,
                "duplicateCount": dup_count,
                "matchingRefs": refs,
            })))
        }
    }
}

/// 写后实测重新核对 `refs/stash` reflog 中目标 OID 是否仍然存在，返回 `(preserved, uncertain)`
pub(super) async fn probe_stash_oid_preserved_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    expected_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
) -> (bool, bool) {
    let verify_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from("refs/stash"),
    ];
    let Ok(verify_cmd) = build_readonly_aux_git_command(runner, ctx, &verify_args, extra_envs)
    else {
        return (false, true);
    };
    let Ok(verify_out) = runner
        .run_command(verify_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
    else {
        return (false, true);
    };
    if !verify_out.success {
        if verify_out.status_code == Some(1) {
            return (false, false);
        }
        return (false, true);
    }

    let log_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("-g"),
        OsString::from("--no-show-signature"),
        OsString::from("--format=tformat:%H"),
        OsString::from("refs/stash"),
        OsString::from("--"),
    ];
    let Ok(log_cmd) = build_readonly_aux_git_command(runner, ctx, &log_args, extra_envs) else {
        return (false, true);
    };
    let Ok(bounded_log) = runner
        .run_command_with_stdout_limit(
            log_cmd,
            None,
            Some(AUX_GIT_TIMEOUT),
            MAX_STASH_LOG_STDOUT_BYTES,
        )
        .await
    else {
        return (false, true);
    };
    if bounded_log.stdout_limit_reached || !bounded_log.output.success {
        return (false, true);
    }
    let log_out = bounded_log.output;
    let still_exists = log_out
        .stdout_lossy()
        .lines()
        .any(|line| line.trim().eq_ignore_ascii_case(expected_oid_lower));
    (still_exists, false)
}

/// 在已枚举的 Stash 列表中定位唯一 `expected_oid_lower` 条目
enum UniqueStashLocate {
    Unique {
        entry_index: usize,
        total_count: usize,
        ref_name: String,
    },
    NotFound,
    Duplicate {
        count: usize,
        matching_refs: Vec<String>,
    },
}

fn locate_unique_stash_in_entries(
    entries: &[LiveStashRefEntry],
    expected_oid_lower: &str,
) -> UniqueStashLocate {
    let matches: Vec<(usize, &LiveStashRefEntry)> = entries
        .iter()
        .enumerate()
        .filter(|(_, item)| item.stash_oid == expected_oid_lower)
        .collect();
    match matches.len() {
        0 => UniqueStashLocate::NotFound,
        1 => UniqueStashLocate::Unique {
            entry_index: matches[0].0,
            total_count: entries.len(),
            ref_name: matches[0].1.ref_name.clone(),
        },
        dup_count => UniqueStashLocate::Duplicate {
            count: dup_count,
            matching_refs: matches.iter().map(|(_, m)| m.ref_name.clone()).collect(),
        },
    }
}

/// 在单仓写锁内通过标准 Git 原语按唯一 OID 安全删除 Stash（W3A-R3-P0-02 / P1-08）：
/// 1. 先纯只读枚举并校验唯一 OID（0 条返 `NotFound`，>=2 条返 `DuplicateAmbiguous`）；
/// 2. 最多 2 轮定位（应对 `update-ref -d` CAS 失配或 `files` 后端临写前检测到 `refs/stash`/`logs/refs/stash` 漂移）；
/// 3. 零 `.await` `pre_spawn_check` 核验取消态、物理仓库节点身份、外部锁文件、`files` 后端原始字节一致性并获取 `SessionLaunchPermit`；
/// 4. 末条走 `git -c color.ui=false update-ref --no-deref -d refs/stash <expected_oid_lower>`，多条走 `git -c color.ui=false -c core.quotePath=false stash drop stash@{idx}`。
#[allow(clippy::too_many_arguments)]
pub(super) async fn atomic_drop_stash_by_oid_in_write_lock(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    expected_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
    #[cfg(test)] hooks: Option<StashDropTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<AtomicStashDropOutcome, AppError> {
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "删除 Stash 操作已取消",
    )?;
    verify_handle_live_identity_sync(handle, ctx)?;

    let is_files_backend = detect_ref_storage_format_is_files(runner, ctx, extra_envs).await?;

    // 初次只读枚举确认目标存在且唯一（在测试屏障 `before_lock` 之前完成，保留外部并发漂移/替换复现窗口）
    let initial_entries = enumerate_stash_reflog_in_write_lock(runner, ctx, extra_envs).await?;
    match locate_unique_stash_in_entries(&initial_entries, expected_oid_lower) {
        UniqueStashLocate::Unique { .. } => {}
        UniqueStashLocate::NotFound => return Ok(AtomicStashDropOutcome::NotFound),
        UniqueStashLocate::Duplicate {
            count,
            matching_refs,
        } => {
            return Ok(AtomicStashDropOutcome::DuplicateAmbiguous {
                count,
                matching_refs,
            });
        }
    }

    #[cfg(test)]
    let (before_lock_hook, mut before_spawn_hook) = match hooks {
        Some(h) => (h.before_lock, h.after_prepare_before_commit),
        None => (None, None),
    };

    #[cfg(test)]
    if let Some(hook) = before_lock_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("执行 Stash 删除初次枚举后测试屏障失败: {err}"))
        })?;
    }

    let ref_file = ctx.common_dir.join("refs").join("stash");
    let logs_file = ctx.common_dir.join("logs").join("refs").join("stash");
    let max_logs_in_memory = handle
        .undo_stack()
        .config()
        .max_entry_total_bytes
        .min(MAX_STASH_LOGS_IN_MEMORY_BYTES);

    for attempt in 0..2usize {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "删除 Stash 操作已取消",
        )?;
        verify_handle_live_identity_sync(handle, ctx)?;

        // W3A-R4-P0-04 & R3-10：`files` 后端必须**先**以严格有界流式方式采集 `refs/stash` 与 `logs/refs/stash` 快照，
        // 超限时自动降级为 O(1) 内存 SHA-256 摘要（保留正向漂移一致性保护，同时绝不无界读入内存）
        type StashFilesSnapshot = (BoundedFileSnapshot, BoundedFileSnapshot);
        let files_snapshot: Option<StashFilesSnapshot> = if is_files_backend {
            let ref_p = ref_file.clone();
            let logs_p = logs_file.clone();
            let snap = tokio::task::spawn_blocking(move || {
                let r = read_optional_file_bounded_snapshot_sync(&ref_p, MAX_STASH_REF_FILE_BYTES)?;
                let l = read_optional_file_bounded_snapshot_sync(&logs_p, max_logs_in_memory)?;
                Ok::<StashFilesSnapshot, AppError>((r, l))
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("读取 Stash 引用快照任务失败: {err}"))
            })??;
            Some(snap)
        } else {
            None
        };

        // 实时枚举并按 OID 唯一定位当前 `stash@{idx}` 与总条目数
        let live_entries = enumerate_stash_reflog_in_write_lock(runner, ctx, extra_envs).await?;

        // 枚举完成后立即核对 `files_snapshot` 在枚举窗口内未发生漂移，若已变动则立即重枚举定位
        if let Some((ref exp_ref, ref exp_logs)) = files_snapshot {
            let ref_p = ref_file.clone();
            let logs_p = logs_file.clone();
            let (live_ref, live_logs) = tokio::task::spawn_blocking(move || {
                let r = read_optional_file_bounded_snapshot_sync(&ref_p, MAX_STASH_REF_FILE_BYTES)?;
                let l = read_optional_file_bounded_snapshot_sync(&logs_p, max_logs_in_memory)?;
                Ok::<StashFilesSnapshot, AppError>((r, l))
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("复核 Stash 引用快照任务失败: {err}"))
            })??;
            if &live_ref != exp_ref || &live_logs != exp_logs {
                if attempt == 0 {
                    continue;
                }
                return Err(AppError::stale_state(
                    "枚举 Stash 期间连续检测到 refs/stash 或 reflog 发生外部漂移，已中止删除以防误删，请刷新后重试",
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                ));
            }
        }

        let (dropped_index, total_count, matched_ref_name) =
            match locate_unique_stash_in_entries(&live_entries, expected_oid_lower) {
                UniqueStashLocate::Unique {
                    entry_index,
                    total_count,
                    ref_name,
                } => (entry_index, total_count, ref_name),
                UniqueStashLocate::NotFound => return Ok(AtomicStashDropOutcome::NotFound),
                UniqueStashLocate::Duplicate {
                    count,
                    matching_refs,
                } => {
                    return Ok(AtomicStashDropOutcome::DuplicateAmbiguous {
                        count,
                        matching_refs,
                    });
                }
            };
        let is_last_entry = total_count == 1;

        // 紧邻 `pre_spawn_check` 前触发的测试屏障（覆盖取消、关仓、物理目录替换与外部漂移重试窗口）
        #[cfg(test)]
        {
            let hook_to_run = if attempt == 0 {
                before_spawn_hook.take()
            } else {
                None
            };
            if let Some(hook) = hook_to_run {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "执行 Stash 删除启动前测试屏障失败: {err}"
                    ))
                })?;
            }
        }

        let (args, cmd_context) = if is_last_entry {
            (
                vec![
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("update-ref"),
                    OsString::from("--no-deref"),
                    OsString::from("-d"),
                    OsString::from("refs/stash"),
                    OsString::from(expected_oid_lower),
                ],
                "git update-ref -d refs/stash",
            )
        } else {
            (
                vec![
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("stash"),
                    OsString::from("drop"),
                    OsString::from(&matched_ref_name),
                ],
                "git stash drop",
            )
        };

        let cmd = build_write_git_command_with_auth_and_envs(
            runner,
            ctx,
            &args,
            true,
            AuthMode::BackgroundNonInteractive,
            extra_envs,
        )?;
        let spawned_flag = AtomicBool::new(false);
        let ref_drifted_before_spawn = AtomicBool::new(false);
        let external_lock_before_spawn: StdMutex<Option<String>> = StdMutex::new(None);

        let output = match runner
            .run_command_tracking_spawn_with_post_spawn(
                cmd,
                ctx.cancel.as_ref(),
                Some(WRITE_GIT_TIMEOUT),
                Some(&spawned_flag),
                || {
                    check_cancelled(
                        ctx.cancel.as_ref(),
                        &ctx.operation_id,
                        "删除 Stash 操作在启动前已取消",
                    )?;
                    verify_handle_live_identity_sync(handle, ctx)?;
                    if let Some(lock_path) =
                        detect_live_stash_drop_lock_sync(&ctx.common_dir, is_last_entry)
                    {
                        if let Ok(mut guard) = external_lock_before_spawn.lock() {
                            *guard = Some(lock_path.clone());
                        }
                        let mut err = AppError::external_lock(
                            format!("外部 Git 锁（{lock_path}）阻塞了删除 Stash，绝不删除外部锁"),
                            Some(lock_path),
                        );
                        err.operation_id = Some(ctx.operation_id.clone());
                        return Err(err);
                    }
                    if let Some((ref exp_ref, ref exp_logs)) = files_snapshot {
                        let live_ref = read_optional_file_bounded_snapshot_sync(
                            &ref_file,
                            MAX_STASH_REF_FILE_BYTES,
                        )?;
                        let live_logs = read_optional_file_bounded_snapshot_sync(
                            &logs_file,
                            max_logs_in_memory,
                        )?;
                        if &live_ref != exp_ref || &live_logs != exp_logs {
                            ref_drifted_before_spawn.store(true, Ordering::Release);
                            return Err(AppError::stale_state(
                                "启动删除 Stash 前检测到 refs/stash 或 logs/refs/stash 发生外部漂移",
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ));
                        }
                    }
                    acquire_wave3a_spawn_permit(handle, session_token, ctx, "删除 Stash")
                },
                || {},
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                let spawned = spawned_flag.load(Ordering::Acquire);
                if !spawned {
                    if let Some(lock_path) = external_lock_before_spawn
                        .lock()
                        .ok()
                        .and_then(|mut g| g.take())
                    {
                        return Ok(AtomicStashDropOutcome::ExternalLock { lock_path });
                    }
                    if ref_drifted_before_spawn.load(Ordering::Acquire) {
                        if attempt == 0 {
                            continue;
                        }
                        return Err(AppError::stale_state(
                            "删除 Stash 启动前连续检测到 refs/stash 或 reflog 发生外部漂移，已中止执行以防误删，请刷新后重试",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    return Err(err);
                }

                // W3A-R3-P1-08：子进程已启动后发生执行器异常（如 ExitUnconfirmed / PipeReadFailed），保留写入不确定性并实测保留态
                let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                    runner,
                    ctx,
                    expected_oid_lower,
                    extra_envs,
                )
                .await;
                let mut extra = serde_json::Map::new();
                extra.insert(
                    "stashPreserved".to_string(),
                    serde_json::Value::Bool(preserved),
                );
                extra.insert(
                    "preservationUncertain".to_string(),
                    serde_json::Value::Bool(uncertain),
                );
                return Err(enrich_spawned_process_failure_error(
                    err,
                    &ctx.operation_id,
                    "删除 Stash（Drop）",
                    "stash_drop",
                    true,
                    Some(extra),
                ));
            }
        };

        if output.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                "删除 Stash（Drop）",
                spawned_flag.load(Ordering::Acquire),
            ));
        }

        if is_abnormal_spawned_write_output(&output) {
            let (preserved, uncertain) = probe_stash_oid_preserved_readonly(
                runner,
                ctx,
                expected_oid_lower,
                extra_envs,
            )
            .await;
            let mut extra = serde_json::Map::new();
            extra.insert(
                "stashPreserved".to_string(),
                serde_json::Value::Bool(preserved),
            );
            extra.insert(
                "preservationUncertain".to_string(),
                serde_json::Value::Bool(uncertain),
            );
            return Err(enrich_spawned_abnormal_output_error(
                &output,
                &ctx.operation_id,
                cmd_context,
                "删除 Stash（Drop）",
                "stash_drop",
                spawned_flag.load(Ordering::Acquire),
                None,
                Some(extra),
            ));
        }

        if output.success {
            let pre_logs_bytes =
                files_snapshot.and_then(|(_, logs)| logs.into_in_memory_bytes());
            return Ok(AtomicStashDropOutcome::Dropped {
                pre_entries: live_entries,
                dropped_index,
                is_files_backend,
                pre_logs_bytes,
            });
        }

        let raw_stderr = output.stderr_lossy();
        let lower_stderr = raw_stderr.to_ascii_lowercase();

        // 末条 `git update-ref -d refs/stash <expected_oid>` 发生 CAS 失配：零误删，最多重枚举 1 次
        if is_last_entry
            && !output.timed_out
            && lower_stderr.contains("is at ")
            && lower_stderr.contains("but expected")
        {
            if attempt == 0 {
                continue;
            }
            let after_entries =
                enumerate_stash_reflog_in_write_lock(runner, ctx, extra_envs).await?;
            return match locate_unique_stash_in_entries(&after_entries, expected_oid_lower) {
                UniqueStashLocate::NotFound => Ok(AtomicStashDropOutcome::NotFound),
                UniqueStashLocate::Duplicate {
                    count,
                    matching_refs,
                } => Ok(AtomicStashDropOutcome::DuplicateAmbiguous {
                    count,
                    matching_refs,
                }),
                UniqueStashLocate::Unique { .. } => Err(AppError::stale_state(
                    "删除最后一条 Stash 时连续发生引用 CAS 失配（可能存在外部并发更新），已拒绝执行以防误删，请刷新后重试",
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                )),
            };
        }

        let detected_lock = if output.timed_out {
            None
        } else {
            detect_external_lock_from_stderr_with_common_dir(
                &raw_stderr,
                &ctx.git_dir,
                Some(&ctx.common_dir),
            )
        };
        if let Some(lock_opt) = detected_lock {
            let lock_path = lock_opt.unwrap_or_else(|| {
                sanitize_hook_diagnostic(
                    &ctx.common_dir.join("refs").join("stash.lock").to_string_lossy(),
                )
            });
            return Ok(AtomicStashDropOutcome::ExternalLock { lock_path });
        }

        return Err(classify_git_write_error_with_common_dir(
            &output,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            cmd_context,
        ));
    }

    Err(AppError::stale_state(
        "删除 Stash 期间引用持续漂移，已中止执行以防误删，请刷新后重试",
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    ))
}
