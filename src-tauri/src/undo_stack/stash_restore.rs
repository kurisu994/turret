//! Drop Stash 撤销的安全校验、预览评估与非破坏性单步原子恢复引擎（R2-01 / R2-02）
//!
//! 关键安全保证：
//! - 绝不执行 `update-ref -d refs/stash` 后再逐条 `stash store` 重建，彻底杜绝中途失败/取消丢失其他 Stash 条目；
//! - 严格基于正向 Drop 最终成功定位轮次的写前列表验证写后列表（逐项核对 OID 与消息），正向 Drop 期间外部插入的新 Stash 绝不会被覆盖删除；
//! - 恢复栈顶条目（`dropped_index == 0`）仅执行单次原子 `git stash store`；
//! - 恢复中间/栈底条目（`dropped_index > 0`）仅在 `files` 后端且完整校验 `refs/stash` 与 `logs/refs/stash` 原始字节后，
//!   持有独占新建的 `refs/stash.lock` 与 `logs/refs/stash.lock`（遇外部锁立即报错且绝不删除外部锁），单步原子替换 `logs/refs/stash`，
//!   100% 保留其余条目的原始 reflog 时间戳、作者与元数据；无法安全恢复时在任何写入前明确拒绝。

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::Sha256;
use crate::ipc::{
    AppError, UndoExternalChangeItem, UndoExternalChangeKind, UndoPreviewScopeItem,
    UndoScopeItemKind,
};
use crate::platform::{self, FileIdentity};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};

use super::fs_safe::sha256_bytes_hex;
use super::git_exec::{
    read_exact_ref_state_readonly, read_stash_entries_readonly,
    verify_commit_object_exists_readonly, UndoProbeContext,
};
use super::types::{short_oid, CapturedStashEntry, ExactRefState};

/// 仅测试用：在中间 Stash 原子发布 `logs/refs/stash` 之前注入取消或 I/O 失败，验证原有全部 Stash 条目零丢失（R2-01）
#[cfg(test)]
type StashRestorePrePublishHook = Box<dyn FnOnce() -> Result<(), AppError> + Send + 'static>;

#[cfg(test)]
static STASH_RESTORE_PRE_PUBLISH_HOOK: std::sync::Mutex<Option<StashRestorePrePublishHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_stash_restore_pre_publish_hook_for_test(
    hook: Option<StashRestorePrePublishHook>,
) {
    let mut g = STASH_RESTORE_PRE_PUBLISH_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

/// 在有界字节预算内读取可选文件（最多读取 `max_bytes + 1` 字节，防无界内存占用，R2-14）
pub(crate) fn read_optional_file_bounded_sync(
    path: &Path,
    max_bytes: usize,
    label: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取 {label} 失败: {err}"
            )));
        }
    };
    let cap = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(cap)
        .read_to_end(&mut buf)
        .map_err(|err| AppError::io_error(format!("流式读取 {label} 失败: {err}")))?;
    if buf.len() > max_bytes {
        return Err(AppError::invalid_input(format!(
            "{label} 体积超过撤销栈内存预算上限（{max_bytes} 字节），已跳过读取"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
            "maxBytes": max_bytes,
        })));
    }
    Ok(Some(buf))
}

/// 校验写后 Stash 列表是否严格等于写前列表移除 `dropped_index` 后的结果（逐项比对 OID 与消息，R2-02）
pub(crate) fn verify_drop_stash_before_after_relation(
    expected_dropped_oid: &str,
    pre_entries: &[CapturedStashEntry],
    dropped_index: usize,
    post_entries: &[CapturedStashEntry],
) -> Result<(), String> {
    let Some(target) = pre_entries.get(dropped_index) else {
        return Err(format!(
            "删除 Stash 撤销记录校验失败：原定位索引 {dropped_index} 越界（共 {} 条）",
            pre_entries.len()
        ));
    };
    if target.oid != expected_dropped_oid {
        return Err(format!(
            "删除 Stash 撤销记录校验失败：索引 {dropped_index} 对应 OID {} 与预期删除目标 {} 不一致",
            short_oid(&target.oid),
            short_oid(expected_dropped_oid)
        ));
    }
    let expected_post: Vec<&CapturedStashEntry> = pre_entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| (idx != dropped_index).then_some(e))
        .collect();
    if post_entries.len() != expected_post.len()
        || !post_entries
            .iter()
            .zip(expected_post.iter())
            .all(|(actual, expected)| actual.oid == expected.oid && actual.message == expected.message)
    {
        return Err(format!(
            "删除 Stash 期间检测到外部并发改动了 Stash 列表（预期剩余 {} 条，实测 {} 条），为防止撤销时覆盖或删除外部新增 Stash 已跳过本次撤销记录",
            expected_post.len(),
            post_entries.len()
        ));
    }
    Ok(())
}

/// 将 Stash 条目列表编码进 `revalidation_token` 哈希器（同时覆盖 OID、消息与 files 后端 reflog 摘要）
fn feed_stash_entries_to_token(
    token_hasher: &mut Sha256,
    entries: &[CapturedStashEntry],
    live_top_ref_state: &ExactRefState,
    live_logs_sha: Option<&str>,
) {
    token_hasher.update(b"stashes-v2:");
    token_hasher.update(live_top_ref_state.fingerprint_token().as_bytes());
    token_hasher.update(b"|");
    token_hasher.update(live_logs_sha.unwrap_or("none").as_bytes());
    token_hasher.update(b"|");
    for e in entries {
        token_hasher.update(e.oid.as_bytes());
        token_hasher.update(b"=");
        token_hasher.update(e.message.as_bytes());
        token_hasher.update(b"\0");
    }
}

/// 预览与执行前共享评估 Drop Stash 撤销项：校验对象存活、列表完全一致（OID + 消息）及中间位非破坏性恢复前提（R2-01 / R2-02）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn evaluate_drop_stash_readonly(
    pctx: &UndoProbeContext,
    stash_oid: &str,
    stash_message: &str,
    dropped_index: usize,
    pre_stash_entries: &[CapturedStashEntry],
    post_stash_entries: &[CapturedStashEntry],
    is_files_backend: bool,
    pre_logs_bytes: Option<&[u8]>,
    post_logs_bytes: Option<&[u8]>,
    max_logs_bytes: usize,
    scope_items: &mut Vec<UndoPreviewScopeItem>,
    external_changes: &mut Vec<UndoExternalChangeItem>,
    blocking_reason: &mut Option<String>,
    token_hasher: &mut Sha256,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<CapturedStashEntry>, AppError> {
    let live_entries = read_stash_entries_readonly(pctx, cancel).await?;
    let live_top_ref = read_exact_ref_state_readonly(pctx, "refs/stash", cancel).await?;
    let obj_exists = verify_commit_object_exists_readonly(pctx, stash_oid, cancel).await?;

    let live_logs_bytes = if is_files_backend {
        let logs_path = pctx.common_dir.join("logs").join("refs").join("stash");
        let cap = max_logs_bytes.max(1024 * 1024);
        tokio::task::spawn_blocking(move || {
            read_optional_file_bounded_sync(&logs_path, cap, "logs/refs/stash")
        })
        .await
        .map_err(|err| AppError::internal_error(format!("读取 Stash reflog 任务失败: {err}")))??
    } else {
        None
    };
    let live_logs_sha = live_logs_bytes.as_deref().map(sha256_bytes_hex);
    feed_stash_entries_to_token(
        token_hasher,
        &live_entries,
        &live_top_ref,
        live_logs_sha.as_deref(),
    );

    if !obj_exists {
        return Err(AppError::stale_state(
            format!(
                "已删除贮藏对应的对象 {} 已不在本地对象库中，无法恢复",
                short_oid(stash_oid)
            ),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    scope_items.push(UndoPreviewScopeItem {
        kind: UndoScopeItemKind::Stash,
        target: format!("stash@{{{dropped_index}}}"),
        restore_target_value: Some(format!("{}（{}）", short_oid(stash_oid), stash_message)),
        current_value: Some(format!("当前共 {} 条贮藏", live_entries.len())),
        description: format!(
            "无损恢复贮藏「{stash_message}」至原位置 stash@{{{dropped_index}}}（还原后共 {} 条，不删除任何现有贮藏）",
            pre_stash_entries.len()
        ),
    });

    // 1. 目标 OID 已存在于当前 Stash 列表 -> 硬阻断防重复
    if live_entries.iter().any(|e| e.oid == stash_oid) {
        let msg = format!(
            "目标贮藏 {} 已存在于当前 Stash 列表中，为防止制造重复条目已阻断恢复",
            short_oid(stash_oid)
        );
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::StashChanged,
            target: "refs/stash".to_string(),
            expected_post_write_value: Some(format!(
                "{} 条贮藏（不含目标）",
                post_stash_entries.len()
            )),
            actual_current_value: Some(format!("已包含目标 {}", short_oid(stash_oid))),
            description: msg.clone(),
        });
        blocking_reason.get_or_insert(msg);
        return Ok(live_entries);
    }

    // 2. 严格核对全部现有条目 OID 与消息完全一致（任何外部插入/删除/改写一律硬阻断，绝不覆盖外部新增 Stash）
    if live_entries != post_stash_entries {
        let msg = format!(
            "删除 Stash 后仓库 Stash 列表发生了外部变动（预期 {} 条，当前 {} 条），为保护现有贮藏且避免错序已阻断恢复",
            post_stash_entries.len(),
            live_entries.len()
        );
        external_changes.push(UndoExternalChangeItem {
            kind: UndoExternalChangeKind::StashChanged,
            target: "refs/stash".to_string(),
            expected_post_write_value: Some(format!("{} 条贮藏", post_stash_entries.len())),
            actual_current_value: Some(format!("{} 条贮藏", live_entries.len())),
            description: msg.clone(),
        });
        blocking_reason.get_or_insert(msg);
        return Ok(live_entries);
    }

    // 3. 中间/栈底条目（dropped_index > 0）必须满足非破坏性单步原子恢复前提，否则在任何写入前明确拒绝（R2-01）
    if dropped_index > 0 {
        let expected_top_oid = pre_stash_entries.first().map(|e| e.oid.as_str());
        let top_ref_matches = matches!(
            (&live_top_ref, expected_top_oid),
            (ExactRefState::Direct(cur_top), Some(exp_top)) if cur_top == exp_top
        );
        let logs_match = is_files_backend
            && pre_logs_bytes.is_some()
            && post_logs_bytes.is_some()
            && live_logs_bytes.as_deref() == post_logs_bytes;

        if !is_files_backend || pre_logs_bytes.is_none() || post_logs_bytes.is_none() {
            let msg = format!(
                "当前仓库引用后端不支持以非破坏性单步原子方式恢复中间位置 stash@{{{dropped_index}}}，为保护其余现有 Stash 条目已拒绝执行"
            );
            external_changes.push(UndoExternalChangeItem {
                kind: UndoExternalChangeKind::StashChanged,
                target: "refs/stash".to_string(),
                expected_post_write_value: Some("files 后端完整 reflog 快照".to_string()),
                actual_current_value: Some("非 files 后端或缺少完整 reflog 快照".to_string()),
                description: msg.clone(),
            });
            blocking_reason.get_or_insert(msg);
        } else if !top_ref_matches || !logs_match {
            let msg = format!(
                "检测到 refs/stash 或 logs/refs/stash 底层记录在删除后发生了外部变更，无法安全单步原子恢复中间位置 stash@{{{dropped_index}}}，已阻断以保护现有 Stash"
            );
            external_changes.push(UndoExternalChangeItem {
                kind: UndoExternalChangeKind::StashChanged,
                target: "logs/refs/stash".to_string(),
                expected_post_write_value: Some("与删除后一致的 reflog 状态".to_string()),
                actual_current_value: Some("底层 reflog 或顶部引用已变化".to_string()),
                description: msg.clone(),
            });
            blocking_reason.get_or_insert(msg);
        }
    }

    Ok(live_entries)
}

/// 独占新建的 Git 锁文件 RAII 守卫：统一持有句柄与锁路径，析构时先关闭自身句柄再核验身份清理，绝不删除外部锁（R3-18）
struct OwnedGitLockGuard {
    lock_file: Option<fs::File>,
    lock_path: PathBuf,
    identity: FileIdentity,
    armed: bool,
}

impl OwnedGitLockGuard {
    fn acquire_exclusive(lock_path: PathBuf, label: &str) -> Result<Self, AppError> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                AppError::io_error(format!("准备锁文件目录 '{}' 失败: {err}", parent.display()))
            })?;
        }
        let file = match platform::create_private_file_new(&lock_path) {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                let display = lock_path.to_string_lossy().into_owned();
                return Err(AppError::external_lock(
                    format!("检测到外部 {label} 锁文件（{display}），已拒绝恢复且绝不删除外部锁"),
                    Some(display),
                ));
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "独占创建 {label} 锁文件失败: {err}"
                )));
            }
        };
        let identity = match platform::symlink_file_identity(&lock_path) {
            Ok(id) => id,
            Err(err) => {
                drop(file);
                let _ = fs::remove_file(&lock_path);
                return Err(AppError::io_error(format!(
                    "读取新建 {label} 锁文件身份失败: {err}"
                )));
            }
        };
        Ok(Self {
            lock_file: Some(file),
            lock_path,
            identity,
            armed: true,
        })
    }

    fn take_file(&mut self) -> Option<fs::File> {
        self.lock_file.take()
    }

    fn disarm(&mut self) {
        let _ = self.lock_file.take();
        self.armed = false;
    }
}

impl Drop for OwnedGitLockGuard {
    fn drop(&mut self) {
        // R3-18：先显式关闭并释放文件句柄，再核验身份删除锁文件（兼容 Windows 零共享 DeleteFileW 语义）
        let _ = self.lock_file.take();
        if !self.armed {
            return;
        }
        if let Ok(live_id) = platform::symlink_file_identity(&self.lock_path) {
            if live_id == self.identity {
                let _ = fs::remove_file(&self.lock_path);
            }
        }
    }
}

/// 解析 `logs/refs/stash` 末行（栈顶条目）的 committer 姓名、邮箱与时间戳，
/// 用于 `git stash store` 恢复栈顶条目时尽可能原样保留原始 reflog 元数据（R3-16）
pub(crate) fn parse_last_reflog_committer_envs(pre_logs_bytes: &[u8]) -> Vec<(OsString, OsString)> {
    let Some(last_line) = pre_logs_bytes
        .split(|&b| b == b'\n')
        .rev()
        .find(|line| !line.is_empty())
    else {
        return Vec::new();
    };
    let line = last_line.strip_suffix(b"\r").unwrap_or(last_line);
    let header_bytes = match line.iter().position(|&b| b == b'\t') {
        Some(pos) => &line[..pos],
        None => line,
    };
    let Ok(header) = std::str::from_utf8(header_bytes) else {
        return Vec::new();
    };
    // 格式：`<old_oid> <new_oid> <name> <<email>> <unix_ts> <tz>`
    let Some((_, after_old)) = header.split_once(' ') else {
        return Vec::new();
    };
    let Some((_, after_new)) = after_old.split_once(' ') else {
        return Vec::new();
    };
    let Some(lt_pos) = after_new.rfind('<') else {
        return Vec::new();
    };
    let Some(gt_rel) = after_new[lt_pos + 1..].find('>') else {
        return Vec::new();
    };
    let gt_pos = lt_pos + 1 + gt_rel;
    let name = after_new[..lt_pos].trim();
    let email = &after_new[lt_pos + 1..gt_pos];
    let date = after_new[gt_pos + 1..].trim();
    if name.is_empty() || date.is_empty() {
        return Vec::new();
    }
    vec![
        (OsString::from("GIT_COMMITTER_NAME"), OsString::from(name)),
        (OsString::from("GIT_COMMITTER_EMAIL"), OsString::from(email)),
        (OsString::from("GIT_COMMITTER_DATE"), OsString::from(date)),
    ]
}

/// 单条 reflog 行拆分后的 4 个字段切片：`(old_oid, new_oid, ident_and_date, message)`
pub(crate) type ReflogLineParts<'a> = (&'a [u8], &'a [u8], &'a [u8], &'a [u8]);

/// 拆分单条 reflog 行的 `(old_oid, new_oid, ident_and_date, message)`（用于连续撤销 Stash 元数据对齐校验，R3-16）
pub(crate) fn split_reflog_line_parts(line: &[u8]) -> Option<ReflogLineParts<'_>> {
    let clean = line.strip_suffix(b"\r").unwrap_or(line);
    let tab_pos = clean.iter().position(|&b| b == b'\t')?;
    let header = &clean[..tab_pos];
    let msg = &clean[tab_pos + 1..];
    let sp1 = header.iter().position(|&b| b == b' ')?;
    let old_oid = &header[..sp1];
    let rest1 = &header[sp1 + 1..];
    let sp2 = rest1.iter().position(|&b| b == b' ')?;
    let new_oid = &rest1[..sp2];
    let ident_and_date = &rest1[sp2 + 1..];
    if old_oid.is_empty() || new_oid.is_empty() || ident_and_date.is_empty() {
        return None;
    }
    Some((old_oid, new_oid, ident_and_date, msg))
}

/// 当栈顶 Stash 通过 `git stash store` 恢复后导致末行 reflog 元数据（作者/时间戳）被重写时，
/// 严格验证除末行元数据外其余所有行与末行 `(old_oid, new_oid, message)` 均 100% 匹配，
/// 并返回同步更新后的 `(new_next_post_logs, new_next_pre_logs)` 供相邻前一条 DropStash 记录无损连续撤销（R3-16）
pub(crate) fn reconcile_logs_after_top_stash_restore(
    next_post_logs: &[u8],
    next_pre_logs: &[u8],
    actual_after_logs: &[u8],
) -> Option<(Vec<u8>, Vec<u8>)> {
    let expected_lines: Vec<&[u8]> = next_post_logs
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    let actual_lines: Vec<&[u8]> = actual_after_logs
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    if expected_lines.is_empty() || expected_lines.len() != actual_lines.len() {
        return None;
    }
    // 除栈顶（最后一行）之外，所有更早的 reflog 行必须逐字节完全一致
    let top_idx = expected_lines.len() - 1;
    if expected_lines[..top_idx] != actual_lines[..top_idx] {
        return None;
    }
    let (exp_old, exp_new, _, exp_msg) = split_reflog_line_parts(expected_lines[top_idx])?;
    let (act_old, act_new, act_ident, act_msg) = split_reflog_line_parts(actual_lines[top_idx])?;
    if exp_old != act_old || exp_new != act_new || exp_msg != act_msg {
        return None;
    }

    // 同步对齐 next_pre_logs 的末行元数据（保留 next_pre_logs 末行原有的 old_oid 链与消息！）
    let pre_lines: Vec<&[u8]> = next_pre_logs
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    if pre_lines.is_empty() {
        return None;
    }
    let pre_top_idx = pre_lines.len() - 1;
    let (pre_old, pre_new, _, pre_msg) = split_reflog_line_parts(pre_lines[pre_top_idx])?;
    if pre_new != act_new || pre_msg != act_msg {
        return None;
    }
    let mut updated_pre = Vec::with_capacity(next_pre_logs.len().saturating_add(64));
    for line in &pre_lines[..pre_top_idx] {
        updated_pre.extend_from_slice(line);
        updated_pre.push(b'\n');
    }
    updated_pre.extend_from_slice(pre_old);
    updated_pre.push(b' ');
    updated_pre.extend_from_slice(pre_new);
    updated_pre.push(b' ');
    updated_pre.extend_from_slice(act_ident);
    updated_pre.push(b'\t');
    updated_pre.extend_from_slice(pre_msg);
    updated_pre.push(b'\n');

    Some((actual_after_logs.to_vec(), updated_pre))
}

/// 非破坏性恢复已删除 Stash（R2-01 / R2-02 / R3-16）：
/// - `dropped_index == 0`：单步原子 `git stash store`（尽可能保留原始 reflog 元数据），绝不触碰或删除其他条目；
/// - `dropped_index > 0`：在独占 `refs/stash.lock` 与 `logs/refs/stash.lock` 保护下复核后单步原子替换 `logs/refs/stash`，
///   绝不执行 `update-ref -d refs/stash`，并 100% 保留其他条目的原始 reflog 时间与元数据；
/// - 返回 `files` 后端恢复完成后的最新 `logs/refs/stash` 字节（供连续 LIFO 撤销 Stash 同步基线，R3-16）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn restore_stash_non_destructively(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pctx: &UndoProbeContext,
    stash_oid: &str,
    stash_message: &str,
    dropped_index: usize,
    pre_stash_entries: &[CapturedStashEntry],
    post_stash_entries: &[CapturedStashEntry],
    is_files_backend: bool,
    pre_logs_bytes: Option<&[u8]>,
    post_logs_bytes: Option<&[u8]>,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<Vec<u8>>, AppError> {
    // 复核全部待还原对象均存在于本地对象库
    for entry in pre_stash_entries {
        if !verify_commit_object_exists_readonly(pctx, &entry.oid, ctx.cancel.as_ref()).await? {
            return Err(AppError::stale_state(
                format!(
                    "还原 Stash 序列所需的提交对象 {} 已不在本地对象库中，无法安全恢复",
                    short_oid(&entry.oid)
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
    }

    if dropped_index == 0 {
        // 复核无外部 stash 锁，绝不删除外部锁
        for lock_path in [
            ctx.common_dir.join("refs").join("stash.lock"),
            ctx.common_dir
                .join("logs")
                .join("refs")
                .join("stash.lock"),
        ] {
            if fs::symlink_metadata(&lock_path).is_ok() {
                return Err(AppError::external_lock(
                    format!(
                        "检测到外部 Stash 引用锁（{}），已拒绝恢复 Stash 且绝不删除外部锁",
                        lock_path.display()
                    ),
                    Some(lock_path.to_string_lossy().into_owned()),
                ));
            }
        }
        let mut args = vec![OsString::from("stash"), OsString::from("store")];
        if !stash_message.trim().is_empty() {
            args.push(OsString::from("-m"));
            args.push(OsString::from(stash_message));
        }
        args.push(OsString::from(stash_oid));
        // R3-16：在 files 后端下尽量还原原栈顶 reflog 的作者与时间戳元数据，避免破坏连续 LIFO 撤销基线
        let committer_envs = if is_files_backend {
            pre_logs_bytes
                .map(parse_last_reflog_committer_envs)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        super::git_exec::run_local_undo_write_git_with_extra_env(
            runner,
            ctx,
            &args,
            extra_envs,
            &committer_envs,
            "单步原子恢复栈顶 Stash",
        )
        .await?;
    } else {
        // R2-01：恢复中间/栈底条目绝不先删除 refs/stash！仅在 files 后端下走锁文件单步原子替换 logs/refs/stash
        if !is_files_backend {
            return Err(AppError::repo_conflict(
                format!(
                    "当前仓库引用后端不支持非破坏性单步恢复中间位置 stash@{{{dropped_index}}}，已拒绝执行以保护现有 Stash"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        let (Some(pre_logs), Some(post_logs)) = (pre_logs_bytes, post_logs_bytes) else {
            return Err(AppError::repo_conflict(
                format!(
                    "缺少完整的 logs/refs/stash 原始快照，无法安全恢复中间位置 stash@{{{dropped_index}}}，已拒绝执行"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        };

        let expected_top_oid = pre_stash_entries
            .first()
            .map(|e| e.oid.clone())
            .ok_or_else(|| AppError::internal_error("写前 Stash 列表意外为空"))?;

        let common_dir = ctx.common_dir.clone();
        let pre_logs_owned = pre_logs.to_vec();
        let post_logs_owned = post_logs.to_vec();
        let cancel_owned = ctx.cancel.clone();
        let op_id = ctx.operation_id.clone();
        let base_state = ctx.base_state_version;
        let base_index = ctx.base_index_version;
        let expected_wt_id = handle.physical_identity().worktree_identity;
        let worktree_root = handle.worktree_root().to_path_buf();
        let session_closed_flag = session_token.closed_flag();

        // 在阻塞线程内独占持有 refs/stash.lock 与 logs/refs/stash.lock，验证无漂移后单步原子替换 logs/refs/stash
        let live_top_before = read_exact_ref_state_readonly(pctx, "refs/stash", ctx.cancel.as_ref()).await?;
        if live_top_before != ExactRefState::Direct(expected_top_oid.clone()) {
            return Err(AppError::stale_state(
                format!(
                    "恢复中间 Stash 前检测到 refs/stash 顶部指向已变化（预期 {}，当前 {}），已中止且未改动任何 Stash",
                    short_oid(&expected_top_oid),
                    live_top_before.display_label()
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            let ref_lock_path = common_dir.join("refs").join("stash.lock");
            let logs_file_path = common_dir.join("logs").join("refs").join("stash");
            let logs_lock_path = common_dir.join("logs").join("refs").join("stash.lock");

            // 1. 独占获取 refs/stash.lock（互斥并发 git stash push/drop，绝不删除外部锁）
            let _ref_lock_guard = OwnedGitLockGuard::acquire_exclusive(ref_lock_path, "refs/stash")?;
            // 2. 独占获取 logs/refs/stash.lock，并直接将原始 pre_logs 写入该锁文件准备原子提交
            let mut logs_lock_guard =
                OwnedGitLockGuard::acquire_exclusive(logs_lock_path.clone(), "logs/refs/stash")?;

            // 3. 锁内零 await 复核磁盘 logs/refs/stash 仍 100% 等于 post_logs
            let live_logs_now = read_optional_file_bounded_sync(
                &logs_file_path,
                post_logs_owned.len().saturating_add(1024 * 1024),
                "logs/refs/stash",
            )?;
            if live_logs_now.as_deref() != Some(post_logs_owned.as_slice()) {
                return Err(AppError::stale_state(
                    "在锁内复核时检测到 logs/refs/stash 已被外部修改，已中止恢复且未改动任何现有 Stash",
                    Some(op_id),
                    Some(base_state),
                    Some(base_index),
                ));
            }
            // 若 loose refs/stash 文件存在，以有界读取确认其中 OID 未变化（R3-10）
            let loose_ref_path = common_dir.join("refs").join("stash");
            if let Some(loose_bytes) =
                read_optional_file_bounded_sync(&loose_ref_path, 64 * 1024, "refs/stash")?
            {
                let loose_oid = String::from_utf8_lossy(&loose_bytes)
                    .trim_end_matches(['\r', '\n'])
                    .to_ascii_lowercase();
                if loose_oid != expected_top_oid {
                    return Err(AppError::stale_state(
                        "在锁内复核时检测到 refs/stash 顶部 OID 已被外部修改，已中止恢复且未改动任何现有 Stash",
                        Some(op_id),
                        Some(base_state),
                        Some(base_index),
                    ));
                }
            }

            // 4. 将完整写前 reflog 写入锁文件并刷盘，然后立即关闭句柄
            let mut logs_lock_file = logs_lock_guard
                .take_file()
                .ok_or_else(|| AppError::internal_error("缺少独占 logs/refs/stash.lock 文件句柄"))?;
            logs_lock_file.write_all(&pre_logs_owned).map_err(|err| {
                AppError::io_error(format!("写入 logs/refs/stash.lock 失败（原有 Stash 完好未动）: {err}"))
            })?;
            logs_lock_file.sync_all().map_err(|err| {
                AppError::io_error(format!("刷盘 logs/refs/stash.lock 失败（原有 Stash 完好未动）: {err}"))
            })?;
            drop(logs_lock_file);

            // 测试故障/取消注入钩子：位于锁文件刷盘完成之后、原子替换发布之前（验证原有全部 Stash 零丢失）
            #[cfg(test)]
            {
                let hook = STASH_RESTORE_PRE_PUBLISH_HOOK
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(f) = hook {
                    f()?;
                }
            }

            // 5. 紧邻原子发布前再次复核取消态、会话关闭态与物理仓库身份
            if cancel_owned
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(AppError::cancelled(
                    Some(op_id),
                    "恢复中间 Stash 在原子发布前已取消（原有 Stash 列表完好未动）",
                    None,
                    None,
                ));
            }
            if session_closed_flag.load(std::sync::atomic::Ordering::Acquire) {
                return Err(AppError::stale_state(
                    "恢复中间 Stash 前仓库会话已关闭（原有 Stash 列表完好未动）",
                    Some(op_id),
                    Some(base_state),
                    Some(base_index),
                ));
            }
            let live_wt_id = platform::symlink_file_identity(&worktree_root).map_err(|err| {
                AppError::stale_state(
                    format!("核验工作区身份失败，已中止恢复 Stash: {err}"),
                    Some(op_id.clone()),
                    Some(base_state),
                    Some(base_index),
                )
            })?;
            if live_wt_id != expected_wt_id {
                return Err(AppError::stale_state(
                    "工作区物理身份发生漂移，已中止恢复 Stash（原有 Stash 列表完好未动）",
                    Some(op_id),
                    Some(base_state),
                    Some(base_index),
                ));
            }

            // 6. 单步原子替换 logs/refs/stash（无中间删除态，绝不丢失其余条目！）
            platform::atomic_replace_file(&logs_lock_path, &logs_file_path).map_err(|err| {
                AppError::io_error(format!(
                    "单步原子发布 logs/refs/stash 失败（原有 Stash 列表完好未动）: {err}"
                ))
            })?;
            logs_lock_guard.disarm();
            Ok(())
        })
        .await
        .map_err(|err| AppError::internal_error(format!("等待中间 Stash 原子恢复任务失败: {err}")))??;
    }

    // 写后立即读回核验完整 Stash 序列（同时核对 OID 与消息）与写前 100% 一致
    let restored_entries = read_stash_entries_readonly(pctx, None).await?;
    if restored_entries != pre_stash_entries {
        return Err(AppError::internal_error(format!(
            "恢复 Stash 后读回核验列表不一致（预期 {} 条，实际 {} 条；写前基线剩余 {} 条）",
            pre_stash_entries.len(),
            restored_entries.len(),
            post_stash_entries.len()
        )));
    }

    // R3-16：有界读取恢复后实际落盘的 logs/refs/stash 字节，供连续撤销 DropStash 对齐相邻记录的元数据基线
    let actual_after_logs = if is_files_backend {
        let logs_path = ctx.common_dir.join("logs").join("refs").join("stash");
        let max_logs = handle
            .undo_stack()
            .config()
            .max_entry_total_bytes
            .min(16 * 1024 * 1024);
        tokio::task::spawn_blocking(move || {
            read_optional_file_bounded_sync(&logs_path, max_logs, "logs/refs/stash")
        })
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
    } else {
        None
    };
    Ok(actual_after_logs)
}
