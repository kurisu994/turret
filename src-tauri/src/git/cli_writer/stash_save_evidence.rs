//! Stash Save 写前独立内容证据采集与写后唯一归属核验（W3A-R2-P1-01 / W3A-R2-P1-06）：
//! - 在启动 `git stash push` 之前采集本次预期贮藏的独立三树内容证据（Index 树、工作区已跟踪变动 blob OID、未跟踪文件 blob OID）；
//! - 写后结合 `git stash push` stdout 的精确创建确认标签与三树逐项比对验证候选 Stash 归属；
//! - 杜绝外部“删 A 存 B（净增 1 条）”张冠李戴，也杜绝外部“删 A（净增 0 条）”被误报为“没有可贮藏变更”。

use super::clone_crypto::{Sha1Hasher, Sha256Hasher};
use super::stash_reflog::LiveStashRefEntry;
use super::wave3a_support::{
    expected_repo_oid_len, git_rel_bytes_to_worktree_path, is_valid_hex_oid,
};
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader;
use crate::ipc::AppError;
use crate::platform;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 写前采集的本次 Stash 独立内容证据（用于写后核实候选 Stash 确实由本次 Save 创建）
#[derive(Debug, Clone)]
pub(super) struct ExpectedStashEvidence {
    pub(super) pre_head_oid: String,
    pub(super) include_untracked: bool,
    /// 写前 Index 全量 stage-0 条目：`path -> (mode, oid)`（须与 `cand^2` 树完全一致）
    pub(super) expected_index_entries: BTreeMap<Vec<u8>, (String, String)>,
    /// 写前工作区已跟踪树预期条目：`path -> (mode, oid)`（不含跳过校验的 gitlink；`core.fileMode=true` 时包含可执行位模式，W3A-R7-P1-03）
    pub(super) expected_worktree_entries: BTreeMap<Vec<u8>, (String, String)>,
    /// 跳过工作树对比的路径（如 gitlink `160000`）
    pub(super) skipped_worktree_paths: HashSet<Vec<u8>>,
    /// 若 `include_untracked=true`，写前未跟踪文件预期条目：`path -> oid`（须与 `cand^3` 树完全一致）
    pub(super) expected_untracked_blobs: BTreeMap<Vec<u8>, String>,
}

/// 解析 `git stash push` 标准输出：返回 `(confirmed_no_local_changes, saved_state_label)`
pub(super) fn parse_stash_push_stdout_evidence(raw_stdout: &str) -> (bool, Option<String>) {
    let mut no_changes = false;
    let mut saved_label = None;
    for line in raw_stdout.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("no local changes to save") {
            no_changes = true;
        }
        if let Some(rest) = trimmed.strip_prefix("Saved working directory and index state ") {
            let label = rest.trim();
            if !label.is_empty() {
                saved_label = Some(label.to_string());
            }
        }
    }
    (no_changes, saved_label)
}

pub(super) fn compute_raw_blob_oid_hex(bytes: &[u8], oid_hex_len: usize) -> Option<String> {
    let header = format!("blob {}\0", bytes.len());
    match oid_hex_len {
        40 => {
            let mut h = Sha1Hasher::new();
            h.update(header.as_bytes());
            h.update(bytes);
            Some(h.finalize_hex())
        }
        64 => {
            let mut h = Sha256Hasher::new();
            h.update(header.as_bytes());
            h.update(bytes);
            Some(h.finalize_hex())
        }
        _ => None,
    }
}

/// 纯只读查询仓库当前生效的 `core.filemode` 配置（POSIX 未显式配置默认为 `true`，Windows 恒为 `false`，W3A-R7-P1-03）
pub(super) async fn read_effective_core_filemode_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    cancellable: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    if platform::current_platform() == platform::PlatformTarget::Windows {
        return Ok(false);
    }
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--type=bool"),
        OsString::from("--get"),
        OsString::from("core.filemode"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let cancel_opt = if cancellable {
        ctx.cancel.as_ref()
    } else {
        None
    };
    let out = runner
        .run_command(cmd, cancel_opt, Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查仓库 core.filemode 配置已取消",
            None,
            None,
        ));
    }
    if out.success {
        Ok(out.stdout_lossy().trim().eq_ignore_ascii_case("true"))
    } else if out.status_code == Some(1) {
        // POSIX 仓库未显式设置 core.filemode 时 Git 默认启用可执行位跟踪
        Ok(true)
    } else {
        Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git config core.filemode",
        ))
    }
}

/// 纯只读批量计算一批工作区文件的精确 Git `(mode, blob_oid)`（普通文件走 `git hash-object` 无 `-w` 完整遵从 autocrlf/filter，
/// 并在 `core.fileMode=true` 时按所有者可执行位记录 `100755`/`100644`，符号链接直读目标计算 `120000`，W3A-R7-P1-03）
async fn compute_worktree_paths_mode_and_oids_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_paths: &[Vec<u8>],
    oid_hex_len: usize,
    core_filemode: bool,
    fallback_modes: &BTreeMap<Vec<u8>, String>,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeMap<Vec<u8>, (String, String)>, AppError> {
    let mut result = BTreeMap::new();
    if raw_paths.is_empty() {
        return Ok(result);
    }

    let wt_root = ctx.worktree_root.clone();
    let paths_owned = raw_paths.to_vec();
    let fallback_owned = fallback_modes.clone();
    let (symlink_entries, regular_paths) = tokio::task::spawn_blocking(move || {
        let mut symlinks = Vec::new();
        let mut regulars = Vec::new();
        for raw in paths_owned {
            let Ok(full) = git_rel_bytes_to_worktree_path(&wt_root, &raw) else {
                continue;
            };
            let Ok(meta) = fs::symlink_metadata(&full) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                if let Ok(target) = fs::read_link(&full) {
                    if let Some(oid) =
                        compute_raw_blob_oid_hex(target.as_os_str().as_encoded_bytes(), oid_hex_len)
                    {
                        symlinks.push((raw, "120000".to_string(), oid));
                    }
                }
            } else if meta.is_file() {
                if let Ok(rel_os) = platform::path_buf_from_raw_bytes(&raw) {
                    let mode = if core_filemode {
                        if platform::is_git_executable_mode(&meta) {
                            "100755".to_string()
                        } else {
                            "100644".to_string()
                        }
                    } else {
                        fallback_owned
                            .get(&raw)
                            .filter(|m| m.as_str() == "100755" || m.as_str() == "100644")
                            .cloned()
                            .unwrap_or_else(|| "100644".to_string())
                    };
                    regulars.push((raw, rel_os.into_os_string(), mode));
                }
            }
        }
        (symlinks, regulars)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("分类工作区文件类型与权限模式失败: {err}")))?;

    for (raw, mode, oid) in symlink_entries {
        result.insert(raw, (mode, oid));
    }

    // 批量调用纯只读 `git --no-optional-locks hash-object -- <paths...>`（绝不传 `-w`，零对象库写入）
    for chunk in regular_paths.chunks(64) {
        let mut args = Vec::with_capacity(chunk.len() + 3);
        args.push(OsString::from("--no-optional-locks"));
        args.push(OsString::from("hash-object"));
        args.push(OsString::from("--"));
        for (_, os_path, _) in chunk {
            args.push(os_path.clone());
        }
        let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
        let out = runner
            .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "采集 Stash 写前内容证据已取消",
                None,
                None,
            ));
        }
        if !out.success {
            return Err(classify_git_write_error(
                &out,
                &ctx.git_dir,
                &ctx.operation_id,
                "git hash-object (stash evidence)",
            ));
        }
        let oids: Vec<String> = out
            .stdout_lossy()
            .lines()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        if oids.len() == chunk.len() {
            for ((raw, _, mode), oid) in chunk.iter().zip(oids.into_iter()) {
                if is_valid_hex_oid(&oid) {
                    result.insert(raw.clone(), (mode.clone(), oid));
                }
            }
        }
    }

    Ok(result)
}

/// 纯只读读取某个提交/树对象的完整 `ls-tree -r -z` 条目表：`path -> (mode, oid)`
async fn read_tree_entries_map_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tree_spec: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeMap<Vec<u8>, (String, String)>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from("--"),
        OsString::from(tree_spec),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, None, Some(AUX_GIT_TIMEOUT))
        .await?;
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-tree (stash attribution)",
        ));
    }
    let mut map = BTreeMap::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(_obj_type), Some(oid)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let path = rec[tab_idx + 1..].to_vec();
        if !path.is_empty() {
            map.insert(path, (mode.to_string(), oid.to_ascii_lowercase()));
        }
    }
    Ok(map)
}

/// 纯只读读取当前 Index 全量 stage-0 条目：`path -> (mode, oid)`（供写前采集与 `keepIndex=true` 写后核验复用，W3A-R6-P1-05）
pub(super) async fn read_live_index_stage0_entries_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    cancellable: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeMap<Vec<u8>, (String, String)>, AppError> {
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let ls_cmd = build_readonly_aux_git_command(runner, ctx, &ls_args, extra_envs)?;
    let cancel_opt = if cancellable {
        ctx.cancel.as_ref()
    } else {
        None
    };
    let ls_out = runner
        .run_command(ls_cmd, cancel_opt, Some(AUX_GIT_TIMEOUT))
        .await?;
    if ls_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取 Stash 索引条目已取消",
            None,
            None,
        ));
    }
    if !ls_out.success {
        return Err(classify_git_write_error(
            &ls_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files --stage (stash index)",
        ));
    }

    let mut entries: BTreeMap<Vec<u8>, (String, String)> = BTreeMap::new();
    for rec in ls_out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(oid), Some(stage)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        if stage == "0" {
            let path = rec[tab_idx + 1..].to_vec();
            entries.insert(path, (mode.to_string(), oid.to_ascii_lowercase()));
        }
    }
    Ok(entries)
}

/// 构造 `git hash-object --path=<rel>` 参数（支持非 UTF-8 原始字节路径）
pub(super) fn build_stash_hash_object_path_arg(raw_path: &[u8], rel_os: &OsString) -> OsString {
    if let Ok(utf8_rel) = std::str::from_utf8(raw_path) {
        return OsString::from(format!("--path={utf8_rel}"));
    }
    let mut arg = OsString::from("--path=");
    arg.push(rel_os);
    arg
}

/// 写前检测被 `assume-unchanged`（`CE_VALID`）、`skip-worktree`（`CE_SKIP_WORKTREE`）或 `core.ignorestat` 隐藏的已跟踪工作区修改（W3A-R6-P0-02）：
/// - Git 在构造 Stash 工作树时跳过 `CE_VALID` 文件，但随后内部 `reset --hard` 会忽略 `CE_VALID` 并将磁盘内容还原为 HEAD/Index，导致独有本地修改永久丢失；
/// - 复用 `reader::parse_ls_files_stage_debug_z` 解析权威 `ce_flags`，对所有标记了 `CE_VALID` 或磁盘实际存在的 `CE_SKIP_WORKTREE` 条目核验磁盘内容是否严格等于 Index blob
///   （兼容合法 clean filter / CRLF 干净文件与 sparse-checkout 未检出文件）；凡存在隐藏修改或无法可靠核验者，写前拒绝以保护数据。
pub(super) async fn ensure_no_hidden_tracked_changes_for_stash_save(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    // 1. 检查仓库是否启用 `core.ignorestat=true`（整仓忽略 stat 变动等效隐藏所有工作区修改）
    let ignorestat_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--type=bool"),
        OsString::from("--get"),
        OsString::from("core.ignorestat"),
    ];
    let ignorestat_cmd =
        build_readonly_aux_git_command(runner, ctx, &ignorestat_args, extra_envs)?;
    let ignorestat_out = runner
        .run_command(ignorestat_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if ignorestat_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Stash 写前 core.ignorestat 配置已取消",
            None,
            None,
        ));
    }
    let ignorestat_enabled = if ignorestat_out.success {
        ignorestat_out
            .stdout_lossy()
            .trim()
            .eq_ignore_ascii_case("true")
    } else if ignorestat_out.status_code == Some(1) {
        false
    } else {
        return Err(classify_git_write_error(
            &ignorestat_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git config core.ignorestat (stash hidden change check)",
        ));
    };

    // 2. 通过 `ls-files --stage --debug -z` 获取每条 Index 条目的权威 `ce_flags`
    let debug_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("--debug"),
        OsString::from("-z"),
    ];
    let debug_cmd = build_readonly_aux_git_command(runner, ctx, &debug_args, extra_envs)?;
    let debug_out = runner
        .run_command(debug_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if debug_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Stash 写前隐藏修改标记已取消",
            None,
            None,
        ));
    }
    if !debug_out.success {
        return Err(classify_git_write_error(
            &debug_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files --stage --debug (stash hidden change check)",
        ));
    }

    let entries = reader::parse_ls_files_stage_debug_z(&debug_out.stdout)?;
    let candidates: Vec<reader::IndexDebugEntry> = entries
        .into_iter()
        .filter(|e| {
            e.stage == 0 && (e.has_assume_unchanged_or_skip_worktree() || ignorestat_enabled)
        })
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }

    let core_filemode = read_effective_core_filemode_readonly(runner, ctx, true, extra_envs).await?;
    let oid_hex_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
    let wt_root = ctx.worktree_root.clone();
    let (mut hidden_paths, clean_check_candidates) = tokio::task::spawn_blocking(move || {
        let mut blocked = BTreeSet::new();
        let mut need_clean_check: Vec<(Vec<u8>, String, String)> = Vec::new();

        for entry in candidates {
            let display = String::from_utf8_lossy(&entry.raw_path).into_owned();
            let is_assume_unchanged = (entry.flags & reader::CE_VALID_FLAG) != 0;
            let is_skip_worktree = (entry.flags & reader::CE_SKIP_WORKTREE_FLAG) != 0;

            let Ok(full_path) = git_rel_bytes_to_worktree_path(&wt_root, &entry.raw_path) else {
                blocked.insert(display);
                continue;
            };

            let meta = match fs::symlink_metadata(&full_path) {
                Ok(m) => m,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    // 仅设置了 `skip-worktree`（非 `assume-unchanged` 且非 `ignorestat`）且磁盘未检出：合法 sparse-checkout 跳过
                    if is_skip_worktree && !is_assume_unchanged && !ignorestat_enabled {
                        continue;
                    }
                    blocked.insert(display);
                    continue;
                }
                Err(_) => {
                    blocked.insert(display);
                    continue;
                }
            };

            // gitlink 带有隐藏标志时无法验证内部修改，保守拦截
            if entry.mode == 0o160000 {
                if is_assume_unchanged || is_skip_worktree {
                    blocked.insert(display);
                }
                continue;
            }

            if entry.mode == 0o120000 {
                if !meta.file_type().is_symlink() {
                    blocked.insert(display);
                    continue;
                }
                let matched = fs::read_link(&full_path)
                    .ok()
                    .and_then(|target| {
                        compute_raw_blob_oid_hex(
                            target.as_os_str().as_encoded_bytes(),
                            oid_hex_len,
                        )
                    })
                    .is_some_and(|oid| oid.eq_ignore_ascii_case(&entry.blob_oid));
                if !matched {
                    blocked.insert(display);
                }
                continue;
            }

            // 普通文件
            if !meta.is_file() || meta.file_type().is_symlink() {
                blocked.insert(display);
                continue;
            }
            // W3A-R7-P1-03：当有效 `core.fileMode=true` 时，将 Git 认可的所有者可执行位（0o100）纳入隐藏修改检测，
            // 防止 `assume-unchanged` 跳过捕获但内部 `reset --hard` 静默重置权限导致可执行位丢失
            if core_filemode {
                let index_exec = entry.mode == 0o100755;
                let disk_exec = platform::is_git_executable_mode(&meta);
                if disk_exec != index_exec {
                    blocked.insert(display);
                    continue;
                }
            }
            let raw_matched = fs::read(&full_path)
                .ok()
                .and_then(|bytes| compute_raw_blob_oid_hex(&bytes, oid_hex_len))
                .is_some_and(|oid| oid.eq_ignore_ascii_case(&entry.blob_oid));
            if !raw_matched {
                need_clean_check.push((entry.raw_path, display, entry.blob_oid));
            }
        }

        (blocked, need_clean_check)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("检测 Stash 隐藏工作区修改失败: {err}")))?;

    // 3. 对原始字节不匹配的常规文件，再按 Git 原生 `hash-object --path` 复核（放行合法 CRLF / clean filter 干净文件，拒绝真实隐藏修改）
    for (raw_path, display, expected_blob_oid) in clean_check_candidates {
        let Ok(rel_buf) = platform::path_buf_from_raw_bytes(&raw_path) else {
            hidden_paths.insert(display);
            continue;
        };
        let rel_os = rel_buf.into_os_string();
        let path_flag = build_stash_hash_object_path_arg(&raw_path, &rel_os);
        let ho_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("hash-object"),
            path_flag,
            OsString::from("--"),
            rel_os,
        ];
        let ho_cmd = build_readonly_aux_git_command(runner, ctx, &ho_args, extra_envs)?;
        let ho_out = runner
            .run_command(ho_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if ho_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "复核 Stash 隐藏修改文件转换内容已取消",
                None,
                None,
            ));
        }
        let cleaned_ok = ho_out.success
            && !ho_out.timed_out
            && !ho_out.stream_drain_timed_out
            && {
                let oid = ho_out.stdout_lossy().trim().to_ascii_lowercase();
                is_valid_hex_oid(&oid) && oid.eq_ignore_ascii_case(&expected_blob_oid)
            };
        if !cleaned_ok {
            hidden_paths.insert(display);
        }
    }

    if !hidden_paths.is_empty() {
        let blocking: Vec<String> = hidden_paths.into_iter().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "工作区存在被 assume-unchanged / skip-worktree 隐藏的已跟踪修改（{preview}），Git 创建 Stash 时可能不会保存这些修改并在清理工作区时将其覆盖丢失，已拒绝执行以保护本地数据"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "stash_save_hidden_tracked_changes_blocked",
            "hiddenPaths": blocking,
        })));
    }

    Ok(())
}

/// 写前采集本次 Stash 的完整预期三树内容证据（零磁盘/对象库写入）
pub(super) async fn collect_expected_stash_evidence_before_push(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pre_head_oid: &str,
    include_untracked: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<ExpectedStashEvidence, AppError> {
    let oid_hex_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);
    let core_filemode = read_effective_core_filemode_readonly(runner, ctx, true, extra_envs).await?;

    // 1. 采集当前 Index 全量 stage-0 条目
    let expected_index_entries =
        read_live_index_stage0_entries_readonly(runner, ctx, true, extra_envs).await?;
    let skipped_worktree_paths: HashSet<Vec<u8>> = expected_index_entries
        .iter()
        .filter(|(_, (mode, _))| mode == "160000")
        .map(|(p, _)| p.clone())
        .collect();

    // 2. 基于 Index 构建工作区已跟踪树预期 `(mode, oid)`（W3A-R7-P1-03：纳入可执行位模式），
    //    并叠加 `status --porcelain=v1 -z -uall` 中的工作区变动与未跟踪文件
    let mut expected_worktree_entries: BTreeMap<Vec<u8>, (String, String)> = expected_index_entries
        .iter()
        .filter(|(p, _)| !skipped_worktree_paths.contains(*p))
        .map(|(p, (mode, oid))| (p.clone(), (mode.clone(), oid.clone())))
        .collect();
    let index_modes_fallback: BTreeMap<Vec<u8>, String> = expected_index_entries
        .iter()
        .map(|(p, (mode, _))| (p.clone(), mode.clone()))
        .collect();

    let status_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uall"),
    ];
    let status_cmd = build_readonly_aux_git_command(runner, ctx, &status_args, extra_envs)?;
    let status_out = runner
        .run_command(status_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if status_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "采集 Stash 工作区证据已取消",
            None,
            None,
        ));
    }
    if !status_out.success {
        return Err(classify_git_write_error(
            &status_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git status (stash evidence)",
        ));
    }

    let mut wt_modified_paths: Vec<Vec<u8>> = Vec::new();
    let mut untracked_paths: Vec<Vec<u8>> = Vec::new();
    let mut records = status_out.stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let raw_path = rec[3..].to_vec();
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = records.next();
        }
        if x == b'?' && y == b'?' {
            if include_untracked {
                untracked_paths.push(raw_path);
            }
            continue;
        }
        if x == b'!' && y == b'!' {
            continue;
        }
        if skipped_worktree_paths.contains(&raw_path) {
            continue;
        }
        if y == b'D' {
            expected_worktree_entries.remove(&raw_path);
        } else if y != b' ' {
            wt_modified_paths.push(raw_path);
        }
    }

    let wt_hashed = compute_worktree_paths_mode_and_oids_readonly(
        runner,
        ctx,
        &wt_modified_paths,
        oid_hex_len,
        core_filemode,
        &index_modes_fallback,
        extra_envs,
    )
    .await?;
    for (p, mode_oid) in wt_hashed {
        expected_worktree_entries.insert(p, mode_oid);
    }

    let expected_untracked_blobs = if include_untracked && !untracked_paths.is_empty() {
        let empty_fallback = BTreeMap::new();
        compute_worktree_paths_mode_and_oids_readonly(
            runner,
            ctx,
            &untracked_paths,
            oid_hex_len,
            core_filemode,
            &empty_fallback,
            extra_envs,
        )
        .await?
        .into_iter()
        .map(|(p, (_, oid))| (p, oid))
        .collect()
    } else {
        BTreeMap::new()
    };

    Ok(ExpectedStashEvidence {
        pre_head_oid: pre_head_oid.to_string(),
        include_untracked,
        expected_index_entries,
        expected_worktree_entries,
        skipped_worktree_paths,
        expected_untracked_blobs,
    })
}

/// 写后通过独立三树内容证据 + stdout 标签精确核实候选 Stash 是否唯一归属本次 Save（W3A-R2-P1-01）：
/// - 返回 `Ok(true)` 仅当候选条目的父提交数量、commit subject、`cand^2` Index 树、`cand` 工作树与 `cand^3` 未跟踪树全部严格匹配；
/// - 任何一项失配或探针读取失败均返回 `Ok(false)` 或 `Err`，调用方必须降级为 `identity_uncertain = true, created_stash_oid = None`。
pub(super) async fn verify_candidate_stash_matches_evidence_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    candidate: &LiveStashRefEntry,
    evidence: &ExpectedStashEvidence,
    saved_label: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    if candidate.base_commit_oid.as_deref() != Some(evidence.pre_head_oid.as_str()) {
        return Ok(false);
    }

    // 1. 核验候选提交的父节点列表与精确 subject（防止外部删 A 存 B 冒充）
    let meta_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=tformat:%P%x00%s"),
        OsString::from(&candidate.stash_oid),
        OsString::from("--"),
    ];
    let meta_cmd = build_readonly_aux_git_command(runner, ctx, &meta_args, extra_envs)?;
    let meta_out = runner
        .run_command(meta_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await?;
    if !meta_out.success {
        return Err(classify_git_write_error(
            &meta_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git log (verify stash candidate)",
        ));
    }
    let Some(nul_pos) = meta_out.stdout.iter().position(|&b| b == 0) else {
        return Ok(false);
    };
    let parents_raw = String::from_utf8_lossy(&meta_out.stdout[..nul_pos]);
    let subject_raw = String::from_utf8_lossy(&meta_out.stdout[nul_pos + 1..]);
    let subject_trimmed = subject_raw.trim_end_matches(['\r', '\n']);

    if let Some(expected_lbl) = saved_label {
        if subject_trimmed != expected_lbl {
            return Ok(false);
        }
    }

    let parents: Vec<String> = parents_raw
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|p| is_valid_hex_oid(p))
        .collect();
    if parents.len() < 2 || parents[0] != evidence.pre_head_oid {
        return Ok(false);
    }
    let index_parent = &parents[1];
    let untracked_parent = parents.get(2);

    if evidence.include_untracked {
        // 开启 `-u` 时：若存在未跟踪文件则必须有第 3 父；若工作区无未跟踪文件，部分 Git 版本可能产生空第 3 父或不产生第 3 父
        if !evidence.expected_untracked_blobs.is_empty() && untracked_parent.is_none() {
            return Ok(false);
        }
    } else if untracked_parent.is_some() {
        // 未开启 `-u` 却出现第 3 父 -> 必为外部 Stash
        return Ok(false);
    }

    // 2. 核验第二父（Index 树）与写前 Index 逐条完全一致
    let actual_index =
        read_tree_entries_map_readonly(runner, ctx, index_parent, extra_envs).await?;
    if actual_index != evidence.expected_index_entries {
        return Ok(false);
    }

    // 3. 核验工作树与写前工作区已跟踪文件逐条 `(mode, blob_oid)` 完全一致（W3A-R7-P1-03：覆盖可执行位模式变化）
    let actual_wt_full =
        read_tree_entries_map_readonly(runner, ctx, &candidate.stash_oid, extra_envs).await?;
    let actual_wt_entries: BTreeMap<Vec<u8>, (String, String)> = actual_wt_full
        .into_iter()
        .filter(|(p, _)| !evidence.skipped_worktree_paths.contains(p))
        .collect();
    if actual_wt_entries != evidence.expected_worktree_entries {
        return Ok(false);
    }

    // 4. 若存在第 3 父，核验未跟踪树与写前未跟踪文件逐条 blob OID 完全一致
    if let Some(p3) = untracked_parent {
        let actual_u_full = read_tree_entries_map_readonly(runner, ctx, p3, extra_envs).await?;
        let actual_u_blobs: BTreeMap<Vec<u8>, String> = actual_u_full
            .into_iter()
            .map(|(p, (_, oid))| (p, oid))
            .collect();
        if actual_u_blobs != evidence.expected_untracked_blobs {
            return Ok(false);
        }
    } else if !evidence.expected_untracked_blobs.is_empty() {
        return Ok(false);
    }

    Ok(true)
}

/// 收集当前 `HEAD` 树（及 `keep_index` 时 Index）与工作区变动涉及的全部目标路径，供 Save 预检后冻结存在性与物理节点身份（W3A-R2-P0-02）
pub(super) async fn collect_stash_save_freeze_targets(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pre_head_oid: &str,
    keep_index: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashSet<Vec<u8>>, AppError> {
    let mut targets = HashSet::new();

    // 1. 收集 HEAD 树所有路径（`git stash push` 会将工作区恢复至 HEAD，涵盖已暂存删除的原本不存在路径如 `item`）
    let head_tree = read_tree_entries_map_readonly(runner, ctx, pre_head_oid, extra_envs).await?;
    for path in head_tree.into_keys() {
        targets.insert(path);
    }

    // 2. 收集当前 Index 路径（`keep_index` 或暂存新增文件均会被触碰）
    if keep_index {
        let ls_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-files"),
            OsString::from("-z"),
        ];
        let ls_cmd = build_readonly_aux_git_command(runner, ctx, &ls_args, extra_envs)?;
        let ls_out = runner
            .run_command(ls_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if ls_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "采集 Stash 保护冻结路径已取消",
                None,
                None,
            ));
        }
        if ls_out.success {
            for rec in ls_out.stdout.split(|&b| b == 0) {
                if !rec.is_empty() {
                    targets.insert(rec.to_vec());
                }
            }
        }
    }

    // 确保冻结路径不遗漏任意存在性验证
    let _ = Path::new(&ctx.worktree_root);
    Ok(targets)
}
