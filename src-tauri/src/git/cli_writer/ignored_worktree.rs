//! 工作区忽略/未跟踪文件与活动 Git 操作探测：收集保护路径、锁标记并检测 rebase merge。

use super::commit_oid::sanitize_hook_diagnostic;
use super::identity_core::sha256_bytes_32;
use super::identity_read::parse_git_config_null_values;
use super::stage_state::insert_parent_dir_prefixes;
use super::sync_command::build_sync_git_command;
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{AppError, SyncAuthMode};
use crate::platform;
use crate::repo_manager::WriteContext;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 工作区中处于未跟踪且被 `.gitignore` 等忽略规则命中的本地文件与目录集合（含卷大小写敏感性与底层节点身份，RES-R1-P0-02）
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct IgnoredWorktreePaths {
    pub(super) files: HashSet<Vec<u8>>,
    /// 未跟踪被忽略目录（含空忽略目录）以及被忽略文件的所有父目录前缀
    pub(super) dirs_and_file_parents: HashSet<Vec<u8>>,
    /// 工作区所在卷是否区分大小写
    pub(super) case_sensitive: bool,
    /// 大小写不敏感卷上用于别名碰撞匹配的小写折叠集合
    pub(super) files_folded: HashSet<String>,
    pub(super) dirs_folded: HashSet<String>,
    /// 磁盘上已存在的被忽略文件与目录的底层文件系统节点身份集合（精准覆盖大小写/NFC/NFD 别名）
    pub(super) file_identities: HashSet<platform::FileIdentity>,
    pub(super) dir_identities: HashSet<platform::FileIdentity>,
}

impl IgnoredWorktreePaths {
    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs_and_file_parents.is_empty()
    }

    fn git_rel_bytes_to_worktree_path(worktree_root: &Path, raw: &[u8]) -> Option<PathBuf> {
        let rel_str = std::str::from_utf8(raw).ok()?;
        let mut p = worktree_root.to_path_buf();
        for seg in rel_str.split('/') {
            if !seg.is_empty() {
                p.push(seg);
            }
        }
        Some(p)
    }

    fn populate_identities_and_aliases(&mut self, worktree_root: &Path) {
        self.case_sensitive = platform::is_dir_case_sensitive(worktree_root);
        for f in &self.files {
            if !self.case_sensitive {
                if let Ok(s) = std::str::from_utf8(f) {
                    self.files_folded.insert(s.to_lowercase());
                }
            }
            if let Some(disk_path) = Self::git_rel_bytes_to_worktree_path(worktree_root, f) {
                if let Ok(id) = platform::symlink_file_identity(&disk_path) {
                    self.file_identities.insert(id);
                }
            }
        }
        for d in &self.dirs_and_file_parents {
            if !self.case_sensitive {
                if let Ok(s) = std::str::from_utf8(d) {
                    self.dirs_folded.insert(s.to_lowercase());
                }
            }
            if let Some(disk_path) = Self::git_rel_bytes_to_worktree_path(worktree_root, d) {
                if let Ok(id) = platform::symlink_file_identity(&disk_path) {
                    self.dir_identities.insert(id);
                }
            }
        }
    }

    pub(super) fn conflicts_with_target_dir(&self, worktree_root: &Path, path: &[u8]) -> bool {
        if self.files.contains(path) {
            return true;
        }
        if !self.case_sensitive {
            if let Ok(s) = std::str::from_utf8(path) {
                if self.files_folded.contains(&s.to_lowercase()) {
                    return true;
                }
            }
        }
        if let Some(disk_path) = Self::git_rel_bytes_to_worktree_path(worktree_root, path) {
            if let Ok(id) = platform::symlink_file_identity(&disk_path) {
                if self.file_identities.contains(&id) {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn conflicts_with_target_file(&self, worktree_root: &Path, path: &[u8]) -> bool {
        if self.files.contains(path) || self.dirs_and_file_parents.contains(path) {
            return true;
        }
        if !self.case_sensitive {
            if let Ok(s) = std::str::from_utf8(path) {
                let folded = s.to_lowercase();
                if self.files_folded.contains(&folded) || self.dirs_folded.contains(&folded) {
                    return true;
                }
            }
        }
        if let Some(disk_path) = Self::git_rel_bytes_to_worktree_path(worktree_root, path) {
            if let Ok(id) = platform::symlink_file_identity(&disk_path) {
                if self.file_identities.contains(&id) || self.dir_identities.contains(&id) {
                    return true;
                }
            }
        }
        false
    }
}

/// 纯只读枚举工作区全部未跟踪被忽略文件及目录（显式禁用可选锁，零工作区写入，RES-R1-P0-02）
pub(super) async fn collect_ignored_untracked_worktree_paths(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<IgnoredWorktreePaths, AppError> {
    let mut result = IgnoredWorktreePaths::default();

    // 1. 收集所有未跟踪被忽略的单个文件路径（不含 `--directory`，穿透被忽略子目录列出每个文件）
    let files_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("-o"),
        OsString::from("-i"),
        OsString::from("--exclude-standard"),
        OsString::from("-z"),
    ];
    let files_cmd = build_readonly_aux_git_command(runner, ctx, &files_args, extra_envs)?;
    let files_out = runner
        .run_command(files_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if files_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git ls-files ignored probe cancelled",
            None,
            None,
        ));
    }
    if !files_out.success {
        return Err(classify_git_write_error(
            &files_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files -o -i",
        ));
    }
    for raw in files_out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let cleaned = raw.strip_suffix(b"/").unwrap_or(raw);
        if cleaned.is_empty() {
            continue;
        }
        if raw.ends_with(b"/") {
            result.dirs_and_file_parents.insert(cleaned.to_vec());
            insert_parent_dir_prefixes(cleaned, &mut result.dirs_and_file_parents);
        } else {
            result.files.insert(cleaned.to_vec());
            insert_parent_dir_prefixes(cleaned, &mut result.dirs_and_file_parents);
        }
    }

    // 2. 额外以 `--directory` 收集空忽略目录（`-o -i` 不带 `--directory` 不会列出空目录）
    let dirs_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("-o"),
        OsString::from("-i"),
        OsString::from("--exclude-standard"),
        OsString::from("--directory"),
        OsString::from("-z"),
    ];
    let dirs_cmd = build_readonly_aux_git_command(runner, ctx, &dirs_args, extra_envs)?;
    let dirs_out = runner
        .run_command(dirs_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if dirs_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git ls-files ignored directory probe cancelled",
            None,
            None,
        ));
    }
    if !dirs_out.success {
        return Err(classify_git_write_error(
            &dirs_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files -o -i --directory",
        ));
    }
    for raw in dirs_out.stdout.split(|&b| b == 0) {
        if let Some(dir_path) = raw.strip_suffix(b"/") {
            if !dir_path.is_empty() {
                result.dirs_and_file_parents.insert(dir_path.to_vec());
                insert_parent_dir_prefixes(dir_path, &mut result.dirs_and_file_parents);
            }
        }
    }

    if !result.is_empty() {
        let wt_owned = ctx.worktree_root.clone();
        result = tokio::task::spawn_blocking(move || {
            result.populate_identities_and_aliases(&wt_owned);
            result
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed populating ignored path identities/aliases: {err}"
            ))
        })?;
    }

    Ok(result)
}

/// Pull 整合前核验与 HEAD / 当前分支 / packed-refs 相关的外部锁不存在（绝不删除外部锁）
pub(super) fn ensure_no_pull_integration_locks(
    git_dir: &Path,
    common_dir: &Path,
    head_branch: Option<&str>,
    operation_id: &str,
) -> Result<(), AppError> {
    let mut candidates = vec![
        git_dir.join("HEAD.lock"),
        common_dir.join("HEAD.lock"),
        common_dir.join("packed-refs.lock"),
    ];
    if let Some(branch) = head_branch {
        let mut branch_lock = common_dir.join("refs").join("heads");
        for seg in branch.split('/') {
            if !seg.is_empty() {
                branch_lock.push(seg);
            }
        }
        let mut lock_os = branch_lock.into_os_string();
        lock_os.push(".lock");
        candidates.push(PathBuf::from(lock_os));
    }
    for lock_path in candidates {
        if fs::symlink_metadata(&lock_path).is_ok() {
            let lock_str = sanitize_hook_diagnostic(&lock_path.to_string_lossy());
            let mut err = AppError::external_lock(
                format!(
                    "External Git lock detected at '{lock_str}'; refusing to integrate pull or remove lock"
                ),
                Some(lock_str),
            );
            err.operation_id = Some(operation_id.to_string());
            return Err(err);
        }
    }
    Ok(())
}

/// 与 `git/state.rs::probe_operation_state`（及 `git/reader.rs` Bisect 判定）严格对齐的活动操作标记探测（NARROW-P1-01）：
/// - 覆盖 `rebase-merge`、`rebase-apply`、`MERGE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`BISECT_LOG`、`BISECT_START`
///   以及包含有效非注释指令行的 `sequencer/todo`；
/// - 绝不将 `git rebase --continue` 正常完成后 Git 合法保留的单独伪引用 `REBASE_HEAD` 误判为进行中的变基操作。
pub(crate) fn collect_active_git_operation_markers(git_dir: &Path) -> Vec<&'static str> {
    const ACTIVE_MARKERS: [&str; 7] = [
        "rebase-merge",
        "rebase-apply",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
        "BISECT_START",
    ];
    let mut found = Vec::new();
    for name in ACTIVE_MARKERS {
        if fs::symlink_metadata(git_dir.join(name)).is_ok() {
            found.push(name);
        }
    }
    let todo_path = git_dir.join("sequencer").join("todo");
    if let Ok(bytes) = fs::read(&todo_path) {
        let has_active_instruction = bytes.split(|&b| b == b'\n').any(|raw_line| {
            let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let trimmed = line.trim_ascii();
            !trimmed.is_empty() && !trimmed.starts_with(b"#")
        });
        if has_active_instruction {
            found.push("sequencer/todo");
        }
    }
    found
}

/// 统一探测当前仓库 Rebase 是否生效 `--rebase-merges`（NARROW-P0-04）：
/// 同步覆盖 `pull.rebase=merges` 与仓库 `rebase.rebaseMerges`（含无等号真值、`true`、`rebase-cousins`、`no-rebase-cousins`），
/// 无法解析为明确假值时保守返回 `true` 以便推演阶段拒绝不可验证的多父合并重放。
pub(super) async fn detect_effective_rebase_merges_for_sync(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pull_rebase_val: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    if pull_rebase_val.is_some_and(|v| {
        let lower = v.trim().to_ascii_lowercase();
        lower == "merges" || lower.starts_with("merges:")
    }) {
        return Ok(true);
    }

    // 先以 `--type=bool --null --get-all` 精确区分未设置、无等号隐式真值、显式空值假与布尔值
    let bool_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--type=bool"),
        OsString::from("--null"),
        OsString::from("--get-all"),
        OsString::from("--"),
        OsString::from("rebase.rebaseMerges"),
    ];
    let mut bool_cmd = build_sync_git_command(
        runner,
        ctx,
        &bool_args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    bool_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let bool_out = runner
        .run_command(bool_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if bool_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git config rebase.rebaseMerges lookup cancelled",
            None,
            None,
        ));
    }
    if bool_out.timed_out {
        return Err(bool_out.to_git_error(
            "git config rebase.rebaseMerges",
            Some(ctx.operation_id.clone()),
        ));
    }
    if bool_out.success {
        let vals = parse_git_config_null_values(&bool_out.stdout);
        return Ok(vals
            .last()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true")));
    }
    if bool_out.status_code == Some(1) && bool_out.stderr_lossy().trim().is_empty() {
        return Ok(false);
    }

    // 若因字符串模式（如 `rebase-cousins` / `no-rebase-cousins`）导致 `--type=bool` 退出码 128，读取原始字符串值判定
    let raw_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--null"),
        OsString::from("--get-all"),
        OsString::from("--"),
        OsString::from("rebase.rebaseMerges"),
    ];
    let mut raw_cmd = build_sync_git_command(
        runner,
        ctx,
        &raw_args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    raw_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let raw_out = runner
        .run_command(raw_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if raw_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git config rebase.rebaseMerges raw lookup cancelled",
            None,
            None,
        ));
    }
    if !raw_out.success {
        if raw_out.status_code == Some(1) && raw_out.stderr_lossy().trim().is_empty() {
            return Ok(false);
        }
        return Err(classify_git_write_error(
            &raw_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git config rebase.rebaseMerges",
        ));
    }
    let raw_vals = parse_git_config_null_values(&raw_out.stdout);
    let Some(last_raw) = raw_vals.last() else {
        return Ok(false);
    };
    let lower = last_raw.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "false" | "no" | "0" | "off") {
        Ok(false)
    } else {
        // `rebase-cousins` / `no-rebase-cousins` 或其他非假配置值一律保守按启用 rebase-merges 处理
        Ok(true)
    }
}

/// 零写入读取 `.git/index` 原始字节的 SHA-256（缺失返回 `Ok(None)`，拒绝符号链接/重解析点或非常规文件）
pub(super) async fn read_git_index_sha256_async(
    git_dir: &Path,
    operation_id: &str,
) -> Result<Option<[u8; 32]>, AppError> {
    let index_path = git_dir.join("index");
    let op_id = operation_id.to_string();
    tokio::task::spawn_blocking(move || -> Result<Option<[u8; 32]>, AppError> {
        match fs::symlink_metadata(&index_path) {
            Ok(meta) => {
                if platform::is_symlink_or_reparse_point(&index_path).unwrap_or(true)
                    || !meta.file_type().is_file()
                {
                    let mut err = AppError::io_error(format!(
                        "仓库索引文件 '{}' 为符号链接/重解析点或非常规文件，拒绝继续操作",
                        index_path.display()
                    ));
                    err.operation_id = Some(op_id);
                    return Err(err.sanitize());
                }
                let bytes = platform::read_regular_file_nonblocking(&index_path).map_err(|io| {
                    let mut err = AppError::io_error(format!(
                        "读取仓库索引文件 '{}' 失败: {io}",
                        index_path.display()
                    ));
                    err.operation_id = Some(op_id);
                    err.sanitize()
                })?;
                Ok(Some(sha256_bytes_32(&bytes)))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(io) => {
                let mut err = AppError::io_error(format!(
                    "检查仓库索引文件 '{}' 元数据失败: {io}",
                    index_path.display()
                ));
                err.operation_id = Some(op_id);
                Err(err.sanitize())
            }
        }
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining git index sha256 probe: {err}"))
    })?
}
