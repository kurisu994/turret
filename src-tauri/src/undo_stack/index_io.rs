//! 权威 Index 捕获（含扩展语义标志）与临时索引原子构建/校验/发布引擎（P0-03 / P1-03 / P1-11）
//!
//! 严格保证：
//! - 使用 `git ls-files --stage --debug -z` 配合有界 stdout 采集全部条目与 `ce_flags` 语义标志
//!   （`assume-unchanged`、`intent-to-add`、`skip-worktree`），绝不静默丢弃标志或无限缓冲内存；
//! - 恢复 Index 时在 `.git/` 同目录独占临时子目录中通过 `GIT_INDEX_FILE` 完整构造并逐项读回核验，
//!   校验 100% 一致后才原子替换真实 `.git/index`；任何错误/取消均自动清理临时索引且真实暂存区完好无损。

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::cli_writer::{
    check_cancelled, ensure_no_external_index_lock, path_for_git_env, run_command_with_stdin_file,
};
use crate::git::reader::{parse_ls_files_stage_debug_z, Sha256, CE_SEMANTIC_FLAGS_MASK};
use crate::ipc::AppError;
use crate::platform::{self, FileIdentity};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};

use super::fs_safe::parse_safe_worktree_components;
use super::git_exec::{
    build_local_undo_write_git_command, run_local_undo_write_git_with_extra_env,
    run_readonly_git_bounded, UndoProbeContext, UNDO_WRITE_TIMEOUT,
};
use super::types::{CapturedIndexEntry, CapturedIndexSnapshot};

/// 仅测试用：在构造临时索引后、获取 `index.lock` 发布前注入外部 `git add` 并发暂存（R2-03）
#[cfg(test)]
type IndexTestHook = Box<dyn FnOnce() -> Result<(), AppError> + Send + 'static>;

#[cfg(test)]
static INDEX_BEFORE_LOCK_HOOK: std::sync::Mutex<Option<IndexTestHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
static INDEX_PUBLISH_AFTER_HEAD_HOOK: std::sync::Mutex<Option<IndexTestHook>> =
    std::sync::Mutex::new(None);

/// 仅测试用：位于独占创建 `index.lock` 后、持锁读取真实 `.git/index` 之前（用于复现持锁读取取消/失败时不遗留锁文件，R3-18）
#[cfg(test)]
static INDEX_WHILE_LOCKED_BEFORE_READ_HOOK: std::sync::Mutex<Option<IndexTestHook>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_index_before_lock_hook_for_test(hook: Option<IndexTestHook>) {
    let mut g = INDEX_BEFORE_LOCK_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

#[cfg(test)]
pub(crate) fn set_index_publish_after_head_hook_for_test(hook: Option<IndexTestHook>) {
    let mut g = INDEX_PUBLISH_AFTER_HEAD_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

#[cfg(test)]
pub(crate) fn set_index_while_locked_before_read_hook_for_test(hook: Option<IndexTestHook>) {
    let mut g = INDEX_WHILE_LOCKED_BEFORE_READ_HOOK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = hook;
}

/// 未知或不可无损还原的冲突扩展位（`CE_CONFLICTED = 0x1000_0000`）
const CE_CONFLICTED_FLAG: u32 = 0x1000_0000;

/// 稀疏目录条目模式（无法经标准 `--index-info` 无损恢复，必须明确拒绝）
const SPARSE_DIR_MODE: u32 = 0o040000;

/// Index 只读输出默认内存预算上限（64 MiB，同时可按撤销栈配置收紧）
pub(crate) const DEFAULT_INDEX_STDOUT_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// 计算权威 Index 语义摘要（覆盖全部条目的路径、stage、mode、blob OID 与语义标志位，忽略 stat 缓存）
pub(crate) fn compute_index_entries_sha256(entries: &[CapturedIndexEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"turret-undo-index-v2\0");
    hasher.update(&(entries.len() as u64).to_be_bytes());
    for entry in entries {
        hasher.update(&(entry.raw_path.len() as u64).to_be_bytes());
        hasher.update(&entry.raw_path);
        hasher.update(&[entry.stage]);
        hasher.update(&entry.mode.to_be_bytes());
        hasher.update(&entry.semantic_flags.to_be_bytes());
        hasher.update(entry.blob_oid.as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize_hex()
}

/// 纯只读读取当前仓库（或指定临时 `GIT_INDEX_FILE`）的完整权威 Index 快照（含扩展标志与有界 stdout，P1-03 / P1-11）
pub(crate) async fn read_index_snapshot_readonly_bounded(
    pctx: &UndoProbeContext,
    override_index_file: Option<&Path>,
    max_stdout_bytes: usize,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedIndexSnapshot, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("--debug"),
        OsString::from("-z"),
    ];
    let mut extra_override = Vec::new();
    if let Some(idx_path) = override_index_file {
        extra_override.push((OsString::from("GIT_INDEX_FILE"), path_for_git_env(idx_path)));
    }
    let bounded = run_readonly_git_bounded(
        pctx,
        &args,
        &extra_override,
        max_stdout_bytes,
        cancel,
    )
    .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(format!(
            "暂存区（Index）清单输出超过内存预算上限（{max_stdout_bytes} 字节），已拒绝采集以避免内存无限增长"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_index_stdout_limit_exceeded",
            "maxStdoutBytes": max_stdout_bytes,
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "只读采集暂存区（Index）完整快照失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let debug_entries = parse_ls_files_stage_debug_z(&bounded.output.stdout)?;
    let mut entries = Vec::with_capacity(debug_entries.len());
    for entry in debug_entries {
        if entry.mode == SPARSE_DIR_MODE {
            return Err(AppError::invalid_input(format!(
                "暂存区包含稀疏索引目录条目「{}」，当前无法保证无损还原稀疏目录索引，已拒绝记录或恢复",
                String::from_utf8_lossy(&entry.raw_path)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_unsupported_sparse_dir_index_entry",
            })));
        }
        if (entry.flags & CE_CONFLICTED_FLAG) != 0 {
            return Err(AppError::invalid_input(format!(
                "暂存区条目「{}」包含冲突扩展标志，已拒绝无损索引恢复",
                String::from_utf8_lossy(&entry.raw_path)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_unsupported_index_flags",
            })));
        }
        entries.push(CapturedIndexEntry {
            raw_path: entry.raw_path,
            stage: entry.stage,
            mode: entry.mode,
            blob_oid: entry.blob_oid,
            semantic_flags: entry.flags & CE_SEMANTIC_FLAGS_MASK,
        });
    }
    entries.sort_by(|a, b| {
        a.raw_path
            .cmp(&b.raw_path)
            .then_with(|| a.stage.cmp(&b.stage))
    });

    let entry_count = entries.len();
    let sha256_hex = compute_index_entries_sha256(&entries);
    Ok(CapturedIndexSnapshot {
        entries,
        sha256_hex,
        entry_count,
    })
}

/// 已在 `.git/` 同目录临时路径中完成构建与读回核验、待单步原子发布的暂存区文件守卫（P0-03）
pub(crate) struct PreparedAtomicIndex {
    tmp_dir: PathBuf,
    tmp_index_path: PathBuf,
    published: bool,
}

impl Drop for PreparedAtomicIndex {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.tmp_index_path);
        }
        // 清理临时目录内可能残留的辅助输入文件、ITA 隔离工作区骨架及临时目录自身（仅限本进程独占创建的 `.turret-undo-index-*` 目录）
        let _ = fs::remove_dir_all(&self.tmp_dir);
    }
}

impl PreparedAtomicIndex {
    /// 第一阶段：在同文件系统独占临时目录内通过 `GIT_INDEX_FILE` 完整构造并逐项读回校验目标 Index（绝不触碰真实 `.git/index`，P0-03 / P1-03）
    pub(crate) async fn build_and_verify(
        runner: &ProcessRunner,
        ctx: &WriteContext,
        pctx: &UndoProbeContext,
        pre_index: &CapturedIndexSnapshot,
        extra_envs: &[(OsString, OsString)],
        max_stdout_bytes: usize,
    ) -> Result<Self, AppError> {
        check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "构建暂存区恢复镜像已取消")?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

        // 在 ctx.git_dir 同目录下创建独占私有临时目录，保证同文件系统原子重命名且绝不污染用户工作区
        let git_dir_owned = ctx.git_dir.clone();
        let tmp_dir = tokio::task::spawn_blocking(move || -> Result<PathBuf, AppError> {
            for _ in 0..8 {
                let cand = git_dir_owned.join(format!(
                    ".turret-undo-index-{}",
                    uuid::Uuid::new_v4().simple()
                ));
                match platform::create_private_dir_exclusive(&cand) {
                    Ok(()) => return Ok(cand),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => {
                        return Err(AppError::io_error(format!(
                            "在 .git 目录内创建暂存区原子恢复临时目录失败（真实暂存区完好未动）: {err}"
                        )));
                    }
                }
            }
            Err(AppError::io_error(
                "无法分配独占的暂存区原子恢复临时目录（真实暂存区完好未动）",
            ))
        })
        .await
        .map_err(|err| AppError::internal_error(format!("准备暂存区临时目录任务失败: {err}")))??;

        let tmp_index_path = tmp_dir.join("index");
        let guard = Self {
            tmp_dir: tmp_dir.clone(),
            tmp_index_path: tmp_index_path.clone(),
            published: false,
        };

        let idx_env = [(
            OsString::from("GIT_INDEX_FILE"),
            path_for_git_env(&guard.tmp_index_path),
        )];

        if pre_index.entries.is_empty() {
            let empty_args = [OsString::from("read-tree"), OsString::from("--empty")];
            run_local_undo_write_git_with_extra_env(
                runner,
                ctx,
                &empty_args,
                extra_envs,
                &idx_env,
                "在临时索引中构造空暂存区",
            )
            .await?;
        } else {
            // 1. 拆分普通条目与 intent-to-add（`git add -N`）条目，先核验所有非 gitlink blob 对象仍在本地对象库中，
            //    防止被 GC 清理的悬空 blob 被 `update-index --index-info` 写进损坏的暂存区（P0-03）
            let mut normal_index_info = Vec::new();
            let mut unique_blob_oids = std::collections::BTreeSet::new();
            let mut ita_entries: Vec<(Vec<u8>, u32)> = Vec::new();
            let mut assume_unchanged_paths: Vec<Vec<u8>> = Vec::new();
            let mut skip_worktree_paths: Vec<Vec<u8>> = Vec::new();

            for entry in &pre_index.entries {
                if entry.is_intent_to_add() {
                    if !matches!(entry.mode, 0o100644 | 0o100755 | 0o120000) {
                        return Err(AppError::invalid_input(format!(
                            "待恢复的 intent-to-add 暂存条目「{}」包含不受支持的文件模式 {:06o}，已拒绝撤销（真实暂存区与 HEAD 完好未动）",
                            String::from_utf8_lossy(&entry.raw_path),
                            entry.mode
                        )));
                    }
                    if entry.mode == 0o100755
                        && platform::current_platform() == platform::PlatformTarget::Windows
                    {
                        return Err(AppError::invalid_input(format!(
                            "当前平台无法无损重建可执行模式（100755）的 intent-to-add 暂存条目「{}」，已提前拒绝撤销（真实暂存区与 HEAD 完好未动）",
                            String::from_utf8_lossy(&entry.raw_path)
                        )));
                    }
                    ita_entries.push((entry.raw_path.clone(), entry.mode));
                } else {
                    if entry.mode != 0o160000 {
                        unique_blob_oids.insert(entry.blob_oid.as_str());
                    }
                    let header = format!(
                        "{:06o} {} {}\t",
                        entry.mode, entry.blob_oid, entry.stage
                    );
                    normal_index_info.extend_from_slice(header.as_bytes());
                    normal_index_info.extend_from_slice(&entry.raw_path);
                    normal_index_info.push(0);
                }
                if entry.is_assume_unchanged() {
                    assume_unchanged_paths.push(entry.raw_path.clone());
                }
                if entry.is_skip_worktree() {
                    skip_worktree_paths.push(entry.raw_path.clone());
                }
            }

            if !unique_blob_oids.is_empty() {
                let mut check_input = Vec::with_capacity(unique_blob_oids.len() * 41);
                for oid in &unique_blob_oids {
                    check_input.extend_from_slice(oid.as_bytes());
                    check_input.push(b'\n');
                }
                let check_file_path = guard.tmp_dir.join("blob-oids.txt");
                let check_path_clone = check_file_path.clone();
                let check_stdin = tokio::task::spawn_blocking(move || {
                    let mut f =
                        platform::create_private_file_new(&check_path_clone).map_err(|err| {
                            AppError::io_error(format!(
                                "创建暂存区对象核验输入文件失败（真实暂存区完好未动）: {err}"
                            ))
                        })?;
                    f.write_all(&check_input).map_err(|err| {
                        AppError::io_error(format!(
                            "写入暂存区对象核验清单失败（真实暂存区完好未动）: {err}"
                        ))
                    })?;
                    drop(f);
                    fs::File::open(&check_path_clone).map_err(|err| {
                        AppError::io_error(format!("打开暂存区对象核验输入文件失败: {err}"))
                    })
                })
                .await
                .map_err(|err| AppError::internal_error(format!("准备对象核验任务失败: {err}")))??;

                let check_cmd = build_local_undo_write_git_command(
                    runner,
                    ctx,
                    &[
                        OsString::from("cat-file"),
                        OsString::from("--batch-check=%(objecttype)"),
                    ],
                    extra_envs,
                    &[],
                )?;
                let check_out = run_command_with_stdin_file(
                    &ctx.env_state,
                    check_cmd,
                    check_stdin,
                    ctx.cancel.as_ref(),
                    Some(UNDO_WRITE_TIMEOUT),
                )
                .await?;
                if check_out.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id.clone()),
                        "核验暂存区恢复所需本地对象已取消（真实暂存区完好未动）",
                        None,
                        None,
                    ));
                }
                if !check_out.success {
                    return Err(AppError::git_error(
                        "离线核验暂存区恢复所需本地对象失败（真实暂存区完好未动）",
                        check_out.status_code,
                        Some(check_out.sanitized_stderr()),
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    ));
                }
                let out_str = String::from_utf8_lossy(&check_out.stdout);
                let lines: Vec<&str> = out_str
                    .lines()
                    .map(|l| l.trim_end_matches('\r'))
                    .collect();
                if lines.len() != unique_blob_oids.len()
                    || lines.iter().any(|ty| *ty != "blob")
                {
                    return Err(AppError::stale_state(
                        "待恢复暂存区引用的本地对象已丢失或不再有效（可能已被 GC 清理），已中止临时索引构建，真实暂存区与 HEAD 完好未动",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
            }

            if !normal_index_info.is_empty() {
                let info_file_path = guard.tmp_dir.join("index-info.nul");
                let path_clone = info_file_path.clone();
                let stdin_file = tokio::task::spawn_blocking(move || {
                    let mut f = platform::create_private_file_new(&path_clone).map_err(|err| {
                        AppError::io_error(format!(
                            "创建临时索引输入文件失败（真实暂存区完好未动）: {err}"
                        ))
                    })?;
                    f.write_all(&normal_index_info).map_err(|err| {
                        AppError::io_error(format!(
                            "写入临时索引输入数据失败（真实暂存区完好未动）: {err}"
                        ))
                    })?;
                    drop(f);
                    fs::File::open(&path_clone).map_err(|err| {
                        AppError::io_error(format!("打开临时索引输入文件失败: {err}"))
                    })
                })
                .await
                .map_err(|err| AppError::internal_error(format!("准备临时索引输入失败: {err}")))??;

                let mut cmd = build_local_undo_write_git_command(
                    runner,
                    ctx,
                    &[
                        OsString::from("update-index"),
                        OsString::from("-z"),
                        OsString::from("--index-info"),
                    ],
                    extra_envs,
                    &idx_env,
                )?;
                // 确保走本地离线策略
                cmd.env("GIT_INDEX_FILE", path_for_git_env(&guard.tmp_index_path));
                let out = run_command_with_stdin_file(
                    &ctx.env_state,
                    cmd,
                    stdin_file,
                    ctx.cancel.as_ref(),
                    Some(UNDO_WRITE_TIMEOUT),
                )
                .await?;
                if out.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id.clone()),
                        "构建临时暂存区操作已取消（真实暂存区完好未动）",
                        None,
                        None,
                    ));
                }
                if !out.success {
                    return Err(AppError::git_error(
                        "在临时索引中恢复暂存区基础条目失败（真实暂存区完好未动）",
                        out.status_code,
                        Some(out.sanitized_stderr()),
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    ));
                }
            } else {
                // 全是 ITA 条目时先初始化合法空索引
                let empty_args = [OsString::from("read-tree"), OsString::from("--empty")];
                run_local_undo_write_git_with_extra_env(
                    runner,
                    ctx,
                    &empty_args,
                    extra_envs,
                    &idx_env,
                    "初始化临时暂存区骨架",
                )
                .await?;
            }

            // 2. 无损恢复 `git add -N`（intent-to-add）标志位与原始文件模式（含 100644 / 100755 可执行位 / 120000 符号链接，P1-03 / R2-11 / R3-08）
            // 在本进程独占的隔离临时工作区 `ita-wt/` 中按原条目 mode 重建匹配类型的占位文件，
            // 配合 `-c core.filemode=true -c core.symlinks=true` 确保即使仓库配置了 `core.filemode=false` 或 Hard Reset 已删除原文件，
            // 仍可 100% 无损重建带原始 mode 与 CE_INTENT_TO_ADD 的临时索引，绝不依赖真实工作区！
            if !ita_entries.is_empty() {
                let ita_wt_dir = guard.tmp_dir.join("ita-wt");
                let ita_wt_clone = ita_wt_dir.clone();
                let ita_file = guard.tmp_dir.join("ita-paths.nul");
                let ita_file_clone = ita_file.clone();
                let ita_entries_clone = ita_entries.clone();
                tokio::task::spawn_blocking(move || -> Result<(), AppError> {
                    platform::create_private_dir_exclusive(&ita_wt_clone).map_err(|err| {
                        AppError::io_error(format!("创建 ITA 隔离工作区目录失败: {err}"))
                    })?;
                    let mut nul_buf = Vec::new();
                    for (raw, mode) in &ita_entries_clone {
                        let (_, segments) = parse_safe_worktree_components(raw)?;
                        let mut cur = ita_wt_clone.clone();
                        for seg in &segments[..segments.len() - 1] {
                            cur.push(seg);
                            match fs::symlink_metadata(&cur) {
                                Ok(meta) if meta.is_dir() => {}
                                Ok(_) => {
                                    return Err(AppError::invalid_input(format!(
                                        "无法构造 ITA 暂存条目「{}」：存在同名祖先文件冲突",
                                        String::from_utf8_lossy(raw)
                                    )));
                                }
                                Err(err) if err.kind() == ErrorKind::NotFound => {
                                    fs::create_dir(&cur).map_err(|e| {
                                        AppError::io_error(format!(
                                            "创建 ITA 占位祖先目录失败: {e}"
                                        ))
                                    })?;
                                }
                                Err(err) => {
                                    return Err(AppError::io_error(format!(
                                        "检查 ITA 占位祖先目录失败: {err}"
                                    )));
                                }
                            }
                        }
                        cur.push(&segments[segments.len() - 1]);
                        if let Ok(meta) = fs::symlink_metadata(&cur) {
                            if meta.is_dir() {
                                return Err(AppError::invalid_input(format!(
                                    "无法构造 ITA 暂存条目「{}」：存在同名目录冲突",
                                    String::from_utf8_lossy(raw)
                                )));
                            }
                        } else {
                            match *mode {
                                0o100644 => {
                                    let _ = platform::create_private_file_new(&cur).map_err(|err| {
                                        AppError::io_error(format!("创建 ITA 占位文件失败: {err}"))
                                    })?;
                                }
                                0o100755 => {
                                    let f = platform::create_private_file_new(&cur).map_err(|err| {
                                        AppError::io_error(format!(
                                            "创建可执行 ITA 占位文件失败: {err}"
                                        ))
                                    })?;
                                    drop(f);
                                    platform::set_executable_permissions(&cur).map_err(|err| {
                                        AppError::io_error(format!(
                                            "设置可执行 ITA 占位文件「{}」执行位失败: {err}",
                                            String::from_utf8_lossy(raw)
                                        ))
                                    })?;
                                }
                                0o120000 => {
                                    platform::create_symlink_entry(
                                        Path::new("turret-ita-placeholder"),
                                        &cur,
                                        false,
                                    )
                                    .map_err(|err| {
                                        AppError::io_error(format!(
                                            "创建符号链接 ITA 占位条目「{}」失败（当前环境可能不支持创建符号链接，真实暂存区与 HEAD 完好未动）: {err}",
                                            String::from_utf8_lossy(raw)
                                        ))
                                    })?;
                                }
                                other => {
                                    return Err(AppError::invalid_input(format!(
                                        "不支持恢复模式为 {:06o} 的 ITA 暂存条目「{}」",
                                        other,
                                        String::from_utf8_lossy(raw)
                                    )));
                                }
                            }
                        }
                        nul_buf.extend_from_slice(raw);
                        nul_buf.push(0);
                    }
                    let mut f = platform::create_private_file_new(&ita_file_clone).map_err(|err| {
                        AppError::io_error(format!("创建 ITA 路径清单临时文件失败: {err}"))
                    })?;
                    f.write_all(&nul_buf).map_err(|err| {
                        AppError::io_error(format!("写入 ITA 路径清单失败: {err}"))
                    })?;
                    Ok(())
                })
                .await
                .map_err(|err| AppError::internal_error(format!("准备 ITA 隔离骨架失败: {err}")))??;

                let mut ps_arg = OsString::from("--pathspec-from-file=");
                ps_arg.push(path_for_git_env(&ita_file));
                let add_args = [
                    OsString::from("-c"),
                    OsString::from("core.filemode=true"),
                    OsString::from("-c"),
                    OsString::from("core.symlinks=true"),
                    OsString::from("--literal-pathspecs"),
                    OsString::from("add"),
                    OsString::from("-f"),
                    OsString::from("-N"),
                    ps_arg,
                    OsString::from("--pathspec-file-nul"),
                ];
                let ita_override_env = [
                    (
                        OsString::from("GIT_INDEX_FILE"),
                        path_for_git_env(&guard.tmp_index_path),
                    ),
                    (
                        OsString::from("GIT_WORK_TREE"),
                        path_for_git_env(&ita_wt_dir),
                    ),
                ];
                let mut cmd = build_local_undo_write_git_command(
                    runner,
                    ctx,
                    &add_args,
                    extra_envs,
                    &ita_override_env,
                )?;
                cmd.current_dir(&ita_wt_dir);
                let out = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(UNDO_WRITE_TIMEOUT))
                    .await?;
                if out.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id.clone()),
                        "在临时索引中恢复 intent-to-add 标志已取消（真实暂存区完好未动）",
                        None,
                        None,
                    ));
                }
                if !out.success {
                    return Err(AppError::git_error(
                        "在临时索引中恢复 intent-to-add 标志失败（真实暂存区完好未动）",
                        out.status_code,
                        Some(out.sanitized_stderr()),
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    ));
                }
            }

            // 3. 无损恢复 `--assume-unchanged`（CE_VALID）标志（P1-03）
            if !assume_unchanged_paths.is_empty() {
                apply_index_flag_batch(
                    runner,
                    ctx,
                    &guard.tmp_dir,
                    &guard.tmp_index_path,
                    "assume-unchanged.nul",
                    "--assume-unchanged",
                    &assume_unchanged_paths,
                    extra_envs,
                )
                .await?;
            }

            // 4. 无损恢复 `--skip-worktree`（CE_SKIP_WORKTREE）标志（P1-03）
            if !skip_worktree_paths.is_empty() {
                apply_index_flag_batch(
                    runner,
                    ctx,
                    &guard.tmp_dir,
                    &guard.tmp_index_path,
                    "skip-worktree.nul",
                    "--skip-worktree",
                    &skip_worktree_paths,
                    extra_envs,
                )
                .await?;
            }
        }

        // 5. 完整读回校验构造好的临时索引：与 `pre_index` 必须 100% 语义逐项一致，否则拒绝发布（P0-03 / P1-03）
        let verified = read_index_snapshot_readonly_bounded(
            pctx,
            Some(&guard.tmp_index_path),
            max_stdout_bytes,
            ctx.cancel.as_ref(),
        )
        .await?;
        if verified.sha256_hex != pre_index.sha256_hex || verified.entries != pre_index.entries {
            return Err(AppError::internal_error(format!(
                "构造的临时暂存区校验不一致（预期 {} 条 #{}，实际 {} 条 #{}），已中止发布且真实暂存区完好未动",
                pre_index.entry_count,
                &pre_index.sha256_hex[..12.min(pre_index.sha256_hex.len())],
                verified.entry_count,
                &verified.sha256_hex[..12.min(verified.sha256_hex.len())],
            )));
        }

        Ok(guard)
    }

    /// 返回已验证临时索引文件的路径（供锁内暂存复制到 `index.lock` 使用）
    pub(crate) fn tmp_index_path(&self) -> &Path {
        &self.tmp_index_path
    }

    /// 兼容独立单步发布路径（Checkout 切回后补刷 Index）：获取独占 `index.lock`、锁内重验当前真实 Index 并原子替换（R2-03）
    pub(crate) async fn publish_atomic_verified(
        self,
        handle: &RepoHandle,
        session_token: &RepoSessionToken,
        ctx: &WriteContext,
        pctx: &UndoProbeContext,
        expected_live_index_sha256: &str,
        max_stdout_bytes: usize,
    ) -> Result<(), AppError> {
        let locked = LockedAtomicIndexPublisher::acquire_and_stage(
            Some(self),
            handle,
            session_token,
            ctx,
            pctx,
            expected_live_index_sha256,
            max_stdout_bytes,
        )
        .await?;
        locked.commit(handle, session_token, ctx).await
    }
}

/// 在移动 HEAD 之前独占持有的 `.git/index.lock` 发布守卫（R2-03 / R2-04 / R3-18）：
/// - 通过 `O_CREAT | O_EXCL` 独占创建本操作自有的 `.git/index.lock`，遇外部锁直接返回 `ExternalLock` 且绝不删除外部锁；
/// - 由同一 RAII 对象统一持有独占文件句柄与锁路径，任何提前返回/取消析构时均先关闭句柄再核验身份删除锁文件，
///   确保 Windows 零共享模式下绝不遗留自身创建的 `index.lock`（零新增平台 `#[cfg]`，R3-18）；
/// - 持锁后立即重新核验真实 `.git/index` 指纹等于预期基线，彻底封死构建期间外部 `git add` 被静默覆盖的窗口；
/// - 将已验证的新 Index 字节预先写入并刷盘到 `.git/index.lock`，HEAD 移动后仅需单步原子 `rename` 即可完成提交与解锁。
pub(crate) struct LockedAtomicIndexPublisher {
    /// 独占新建的 `index.lock` 句柄，析构时必须先于删除锁文件释放（R3-18）
    lock_file: Option<fs::File>,
    index_lock_path: PathBuf,
    index_lock_identity: FileIdentity,
    index_path: PathBuf,
    needs_replace: bool,
    published: bool,
}

impl Drop for LockedAtomicIndexPublisher {
    fn drop(&mut self) {
        // R3-18：严格先关闭底层独占文件句柄，再核验身份并删除自身锁文件（兼容 Windows 零共享 DeleteFileW 语义）
        let _ = self.lock_file.take();
        if self.published {
            return;
        }
        if let Ok(live_id) = platform::symlink_file_identity(&self.index_lock_path) {
            if live_id == self.index_lock_identity {
                let _ = fs::remove_file(&self.index_lock_path);
            }
        }
    }
}

impl LockedAtomicIndexPublisher {
    /// 获取自有独占 `.git/index.lock`，在锁内重验当前真实 `.git/index` 未漂移，并将 `prepared` 预写刷盘就绪（HEAD 此时尚未移动，R2-03 / R3-18）
    pub(crate) async fn acquire_and_stage(
        prepared: Option<PreparedAtomicIndex>,
        handle: &RepoHandle,
        session_token: &RepoSessionToken,
        ctx: &WriteContext,
        pctx: &UndoProbeContext,
        expected_live_index_sha256: &str,
        max_stdout_bytes: usize,
    ) -> Result<Self, AppError> {
        // 测试钩子：位于临时索引构造完成之后、独占获取 `index.lock` 之前（用于复现外部并发 `git add`）
        #[cfg(test)]
        {
            let hook = INDEX_BEFORE_LOCK_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(f) = hook {
                f()?;
            }
        }

        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "获取暂存区发布锁前已取消",
        )?;
        if session_token.is_closed() || !handle.is_session_token_current(session_token) {
            return Err(AppError::stale_state(
                "仓库会话在获取暂存区发布锁前已关闭，已中止撤销",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        handle
            .verify_live_worktree_identity_async(Some(ctx.operation_id.clone()))
            .await?;

        let index_path = ctx.git_dir.join("index");
        let index_lock_path = ctx.git_dir.join("index.lock");
        let lock_path_for_create = index_lock_path.clone();
        let op_id = ctx.operation_id.clone();

        // 1. 独占创建自有 `.git/index.lock`（绝不删除已存在的外部锁）；若读取身份失败先关闭句柄再清理
        let (lock_identity, lock_file) =
            tokio::task::spawn_blocking(move || -> Result<(FileIdentity, fs::File), AppError> {
                let file = match platform::create_private_file_new(&lock_path_for_create) {
                    Ok(f) => f,
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                        let lock_str = lock_path_for_create.to_string_lossy().into_owned();
                        let mut e = AppError::external_lock(
                            format!(
                                "检测到外部 Git 暂存区锁（{lock_str}），已拒绝发布暂存区且绝不删除外部锁"
                            ),
                            Some(lock_str),
                        );
                        e.operation_id = Some(op_id);
                        return Err(e);
                    }
                    Err(err) => {
                        return Err(AppError::io_error(format!(
                            "独占创建暂存区发布锁失败（真实暂存区与 HEAD 完好未动）: {err}"
                        )));
                    }
                };
                match platform::symlink_file_identity(&lock_path_for_create) {
                    Ok(identity) => Ok((identity, file)),
                    Err(err) => {
                        drop(file);
                        let _ = fs::remove_file(&lock_path_for_create);
                        Err(AppError::io_error(format!("读取新建 index.lock 身份失败: {err}")))
                    }
                }
            })
            .await
            .map_err(|err| AppError::internal_error(format!("获取暂存区发布锁任务失败: {err}")))??;

        let needs_replace = prepared.is_some();
        let mut guard = Self {
            lock_file: Some(lock_file),
            index_lock_path: index_lock_path.clone(),
            index_lock_identity: lock_identity,
            index_path,
            needs_replace,
            published: false,
        };

        // 测试钩子：位于独占创建 `index.lock` 后、持锁读取真实 Index 之前（用于复现持锁读取错误/取消，R3-18）
        #[cfg(test)]
        {
            let hook = INDEX_WHILE_LOCKED_BEFORE_READ_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(f) = hook {
                f()?;
            }
        }

        // 2. 持锁后立即重新校验真实 `.git/index` 指纹（外部进程此时已被我们的 index.lock 互斥；
        //    若此处返回 Err 或 Future 被取消，guard::drop 将先关闭 lock_file 再删除自身 index.lock，R3-18）
        let live_index_now = read_index_snapshot_readonly_bounded(
            pctx,
            Some(&guard.index_path),
            max_stdout_bytes,
            ctx.cancel.as_ref(),
        )
        .await?;
        if live_index_now.sha256_hex != expected_live_index_sha256 {
            return Err(AppError::stale_state(
                "原子发布暂存区前检测到真实暂存区已被外部修改（例如期间外部执行了 git add），已中止撤销并完整保留外部暂存内容与原 HEAD",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_index_drifted_before_publish",
                "requiresRePreview": true,
            })));
        }

        // 3. 若需要替换，将已校验通过的临时索引字节流式写入并刷盘到我们独占持有的 `.git/index.lock`
        if let Some(prep) = prepared {
            let src_path = prep.tmp_index_path().to_path_buf();
            let dst = guard
                .lock_file
                .take()
                .ok_or_else(|| AppError::internal_error("缺少独占暂存区锁文件句柄"))?;
            tokio::task::spawn_blocking(move || -> Result<(), AppError> {
                let mut src = fs::File::open(&src_path).map_err(|err| {
                    AppError::io_error(format!("打开已校验临时索引失败: {err}"))
                })?;
                let mut dst = dst;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    match src.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => dst.write_all(&buf[..n]).map_err(|err| {
                            AppError::io_error(format!("写入 index.lock 暂存镜像失败: {err}"))
                        })?,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            return Err(AppError::io_error(format!(
                                "读取已校验临时索引失败: {err}"
                            )));
                        }
                    }
                }
                dst.sync_all().map_err(|err| {
                    AppError::io_error(format!("刷盘 index.lock 暂存镜像失败: {err}"))
                })?;
                drop(dst);
                Ok(())
            })
            .await
            .map_err(|err| AppError::internal_error(format!("等待写入 index.lock 任务失败: {err}")))??;
            drop(prep);
        } else {
            let _ = guard.lock_file.take();
        }

        Ok(guard)
    }

    /// HEAD 移动完成后执行单步原子提交 `index.lock -> index`（已预写刷盘就绪，R2-03 / R2-04）
    pub(crate) async fn commit(
        mut self,
        handle: &RepoHandle,
        session_token: &RepoSessionToken,
        ctx: &WriteContext,
    ) -> Result<(), AppError> {
        // 测试故障/取消注入钩子：位于 HEAD 移动之后、原子发布 `.git/index` 之前（R2-04）
        #[cfg(test)]
        {
            let hook = INDEX_PUBLISH_AFTER_HEAD_HOOK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(f) = hook {
                f()?;
            }
        }

        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "发布暂存区恢复镜像前已取消",
        )?;
        if session_token.is_closed() || !handle.is_session_token_current(session_token) {
            return Err(AppError::stale_state(
                "仓库会话在原子发布暂存区前已关闭，已中止发布",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        if !self.needs_replace {
            // Index 本身与目标完全一致，无需重写真实 .git/index；离开作用域由 Drop 释放自有 index.lock
            return Ok(());
        }

        let lock_src = self.index_lock_path.clone();
        let expected_lock_id = self.index_lock_identity;
        let dst = self.index_path.clone();
        let op_id = ctx.operation_id.clone();
        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            let live_lock_id = platform::symlink_file_identity(&lock_src).map_err(|err| {
                AppError::stale_state(
                    format!("原子提交前校验自有 index.lock 身份失败: {err}"),
                    Some(op_id.clone()),
                    None,
                    None,
                )
            })?;
            if live_lock_id != expected_lock_id {
                return Err(AppError::stale_state(
                    "原子提交前检测到 index.lock 身份被外部替换，已中止发布",
                    Some(op_id),
                    None,
                    None,
                ));
            }
            platform::atomic_replace_file(&lock_src, &dst).map_err(|err| {
                AppError::io_error(format!("原子替换发布真实暂存区文件失败: {err}"))
            })
        })
        .await
        .map_err(|err| AppError::internal_error(format!("等待暂存区原子发布任务失败: {err}")))??;
        self.published = true;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply_index_flag_batch(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tmp_dir: &Path,
    tmp_index_path: &Path,
    file_name: &str,
    flag_arg: &str,
    paths: &[Vec<u8>],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let mut nul_buf = Vec::new();
    for p in paths {
        nul_buf.extend_from_slice(p);
        nul_buf.push(0);
    }
    let path_file = tmp_dir.join(file_name);
    let path_clone = path_file.clone();
    let stdin_file = tokio::task::spawn_blocking(move || {
        let mut f = platform::create_private_file_new(&path_clone).map_err(|err| {
            AppError::io_error(format!("创建索引标志路径清单文件失败: {err}"))
        })?;
        f.write_all(&nul_buf)
            .map_err(|err| AppError::io_error(format!("写入索引标志路径清单失败: {err}")))?;
        drop(f);
        fs::File::open(&path_clone)
            .map_err(|err| AppError::io_error(format!("打开索引标志路径清单文件失败: {err}")))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备索引标志恢复任务失败: {err}")))??;

    let idx_env = [(
        OsString::from("GIT_INDEX_FILE"),
        path_for_git_env(tmp_index_path),
    )];
    let cmd = build_local_undo_write_git_command(
        runner,
        ctx,
        &[
            OsString::from("update-index"),
            OsString::from(flag_arg),
            OsString::from("-z"),
            OsString::from("--stdin"),
        ],
        extra_envs,
        &idx_env,
    )?;
    let out = run_command_with_stdin_file(
        &ctx.env_state,
        cmd,
        stdin_file,
        ctx.cancel.as_ref(),
        Some(UNDO_WRITE_TIMEOUT),
    )
    .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("恢复暂存区 {flag_arg} 标志已取消（真实暂存区完好未动）"),
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            format!("在临时索引中恢复 {flag_arg} 标志失败（真实暂存区完好未动）"),
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}
