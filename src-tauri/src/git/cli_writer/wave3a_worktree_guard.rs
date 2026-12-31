//! Wave 3A 工作区未跟踪/被忽略路径保护与临写前冻结存在性守卫（W3A-R2-P0-02 / W3A-R2-P0-09）：
//! - 使用无损原始字节路径映射，不再因非 UTF-8 路径或底层文件身份读取失败而静默跳过；
//! - 无法可靠判断大小写别名或物理节点身份时一律 fail-closed 拒绝覆盖；
//! - 支持冻结可能被恢复的目标路径及父目录（含原本不存在的路径），并在紧邻 spawn 前零 await 同步复核。

use super::ignored_worktree::collect_ignored_untracked_worktree_paths;
use super::stage_state::insert_parent_dir_prefixes;
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform::{self, FileIdentity};
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 将 Git 相对路径原始字节无损拼接到规范工作区根目录（拒绝绝对路径、空段、`.`、`..`）
pub(super) fn git_rel_bytes_to_worktree_path(
    worktree_root: &Path,
    raw: &[u8],
) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.contains(&0) {
        return Err("路径包含空字节或为空".to_string());
    }
    let rel = platform::path_buf_from_raw_bytes(raw)?;
    let mut full = worktree_root.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(seg) => full.push(seg),
            _ => {
                return Err(format!(
                    "路径 '{}' 包含非法相对分量",
                    String::from_utf8_lossy(raw)
                ));
            }
        }
    }
    Ok(full)
}

/// 工作区受保护的未跟踪与/或被忽略文件及目录集合（含卷大小写折叠、物理文件节点身份、可合法替换的已跟踪非目录祖先与 fail-closed 不可验证记录）
#[derive(Debug, Default)]
pub(super) struct ProtectedWorktreePaths {
    pub(super) files: HashSet<Vec<u8>>,
    pub(super) dirs_and_file_parents: HashSet<Vec<u8>>,
    case_sensitive: bool,
    files_folded: HashSet<String>,
    dirs_folded: HashSet<String>,
    file_identities: HashSet<FileIdentity>,
    dir_identities: HashSet<FileIdentity>,
    /// 本次操作允许替换的当前已跟踪非 gitlink 且磁盘确为非目录（普通文件/符号链接）的路径集合（W3A-R4-P1-02）
    replaceable_tracked_non_dirs: HashSet<Vec<u8>>,
    /// 无法安全解析相对路径、在大小写不敏感卷无法折叠、或节点身份读取失败的受保护路径（fail-closed 拒写）
    unverifiable_paths: BTreeSet<String>,
}

impl ProtectedWorktreePaths {
    pub(super) fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.dirs_and_file_parents.is_empty()
            && self.unverifiable_paths.is_empty()
    }

    pub(super) fn has_unverifiable_paths(&self) -> bool {
        !self.unverifiable_paths.is_empty()
    }

    pub(super) fn unverifiable_paths(&self) -> &BTreeSet<String> {
        &self.unverifiable_paths
    }

    pub(super) fn is_case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    fn populate_identities_and_aliases(&mut self, worktree_root: &Path) {
        self.case_sensitive = platform::is_dir_case_sensitive(worktree_root);
        for f in &self.files {
            if !self.case_sensitive {
                match std::str::from_utf8(f) {
                    Ok(s) => {
                        self.files_folded.insert(s.to_lowercase());
                    }
                    Err(_) => {
                        self.unverifiable_paths
                            .insert(String::from_utf8_lossy(f).into_owned());
                    }
                }
            }
            match git_rel_bytes_to_worktree_path(worktree_root, f) {
                Ok(disk_path) => match platform::symlink_file_identity(&disk_path) {
                    Ok(id) => {
                        self.file_identities.insert(id);
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        // 扫描瞬间被外部移走，标记为不可验证以防竞态漏检
                        self.unverifiable_paths
                            .insert(String::from_utf8_lossy(f).into_owned());
                    }
                    Err(_) => {
                        self.unverifiable_paths
                            .insert(String::from_utf8_lossy(f).into_owned());
                    }
                },
                Err(_) => {
                    self.unverifiable_paths
                        .insert(String::from_utf8_lossy(f).into_owned());
                }
            }
        }
        for d in &self.dirs_and_file_parents {
            if !self.case_sensitive {
                match std::str::from_utf8(d) {
                    Ok(s) => {
                        self.dirs_folded.insert(s.to_lowercase());
                    }
                    Err(_) => {
                        self.unverifiable_paths
                            .insert(String::from_utf8_lossy(d).into_owned());
                    }
                }
            }
            match git_rel_bytes_to_worktree_path(worktree_root, d) {
                Ok(disk_path) => match platform::symlink_file_identity(&disk_path) {
                    Ok(id) => {
                        self.dir_identities.insert(id);
                    }
                    Err(_) => {
                        self.unverifiable_paths
                            .insert(String::from_utf8_lossy(d).into_owned());
                    }
                },
                Err(_) => {
                    self.unverifiable_paths
                        .insert(String::from_utf8_lossy(d).into_owned());
                }
            }
        }
    }

    /// 登记本次允许替换的当前已跟踪非 gitlink 路径中磁盘确为非目录且不受保护的祖先条目（W3A-R4-P1-02）：
    /// 仅当路径本身不碰撞 `protected` 且磁盘 `symlink_metadata` 确为非目录（普通文件/符号链接）时才纳入，
    /// 避免合法“已跟踪文件/符号链接→目录”转换在存在无关未跟踪/被忽略文件时触发 `ENOTDIR` 误拒。
    pub(super) fn set_replaceable_tracked_non_dirs(
        &mut self,
        worktree_root: &Path,
        tracked_non_gitlinks: &HashSet<Vec<u8>>,
    ) {
        self.replaceable_tracked_non_dirs.clear();
        if self.is_empty() || self.has_unverifiable_paths() || tracked_non_gitlinks.is_empty() {
            return;
        }
        let mut verified = HashSet::new();
        for raw_path in tracked_non_gitlinks {
            if raw_path.is_empty() {
                continue;
            }
            // 仅纳入自身绝对不在受保护集合中的路径，严防真实未跟踪/被忽略文件伪装为可替换祖先
            if self.conflicts_with_target_dir(worktree_root, raw_path) {
                continue;
            }
            if let Ok(disk_path) = git_rel_bytes_to_worktree_path(worktree_root, raw_path) {
                if let Ok(meta) = fs::symlink_metadata(&disk_path) {
                    if !meta.is_dir() {
                        verified.insert(raw_path.clone());
                    }
                }
            }
        }
        self.replaceable_tracked_non_dirs = verified;
    }

    /// 只读读取当前 Index 中全部 stage-0 非 gitlink 路径并填充可合法替换的已跟踪非目录祖先集合（W3A-R4-P1-02）
    pub(super) async fn populate_replaceable_tracked_non_dirs_from_index(
        &mut self,
        runner: &ProcessRunner,
        ctx: &WriteContext,
        extra_envs: &[(OsString, OsString)],
    ) -> Result<(), AppError> {
        if self.is_empty() || self.has_unverifiable_paths() {
            return Ok(());
        }
        let args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-files"),
            OsString::from("--stage"),
            OsString::from("-z"),
        ];
        let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
        let out = runner
            .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "读取当前已跟踪路径以核验合法文件转目录转换已取消",
                None,
                None,
            ));
        }
        if !out.success {
            return Err(classify_git_write_error(
                &out,
                &ctx.git_dir,
                &ctx.operation_id,
                "git ls-files --stage (replaceable tracked non-dirs)",
            ));
        }
        let mut tracked_non_gitlinks = HashSet::new();
        for rec in out.stdout.split(|&b| b == 0) {
            if rec.is_empty() {
                continue;
            }
            let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let meta = String::from_utf8_lossy(&rec[..tab_idx]);
            let mut cols = meta.split_ascii_whitespace();
            let (Some(mode), Some(_oid), Some(stage)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            if stage == "0" && mode != "160000" {
                let path = &rec[tab_idx + 1..];
                if !path.is_empty() {
                    tracked_non_gitlinks.insert(path.to_vec());
                }
            }
        }
        if tracked_non_gitlinks.is_empty() {
            return Ok(());
        }
        self.set_replaceable_tracked_non_dirs(&ctx.worktree_root, &tracked_non_gitlinks);
        Ok(())
    }

    /// 检查 `path` 是否存在已确认属于本次允许替换的已跟踪非目录浅层祖先（W3A-R4-P1-02）
    fn has_replaceable_tracked_non_dir_ancestor(&self, path: &[u8]) -> bool {
        if self.replaceable_tracked_non_dirs.is_empty() {
            return false;
        }
        for (idx, &b) in path.iter().enumerate() {
            if b == b'/' && idx > 0 && self.replaceable_tracked_non_dirs.contains(&path[..idx]) {
                return true;
            }
        }
        false
    }

    pub(super) fn conflicts_with_target_dir(&self, worktree_root: &Path, path: &[u8]) -> bool {
        if self.files.contains(path) {
            return true;
        }
        if !self.case_sensitive {
            match std::str::from_utf8(path) {
                Ok(s) => {
                    if self.files_folded.contains(&s.to_lowercase()) {
                        return true;
                    }
                }
                // 大小写不敏感卷上无法可靠 UTF-8 折叠且存在受保护文件时 fail-closed 拒写
                Err(_) if !self.files.is_empty() => return true,
                Err(_) => {}
            }
        }
        // W3A-R4-P1-02：祖先已确认为本次允许替换的已跟踪非目录条目时，其下尚不存在的后代目标视为缺失（防 ENOTDIR 与符号链接中间分量穿透误拒）
        if self.has_replaceable_tracked_non_dir_ancestor(path) {
            return false;
        }
        match git_rel_bytes_to_worktree_path(worktree_root, path) {
            Ok(disk_path) => match platform::symlink_file_identity(&disk_path) {
                Ok(id) => self.file_identities.contains(&id),
                Err(err) if err.kind() == ErrorKind::NotFound => false,
                // 无法可靠读取目标节点身份（含真实未跟踪普通文件祖先引起的 ENOTDIR 及其他 I/O 错误）时 fail-closed 视为冲突
                Err(_) => true,
            },
            Err(_) => true,
        }
    }

    pub(super) fn conflicts_with_target_file(&self, worktree_root: &Path, path: &[u8]) -> bool {
        if self.files.contains(path) || self.dirs_and_file_parents.contains(path) {
            return true;
        }
        if !self.case_sensitive {
            match std::str::from_utf8(path) {
                Ok(s) => {
                    let folded = s.to_lowercase();
                    if self.files_folded.contains(&folded) || self.dirs_folded.contains(&folded) {
                        return true;
                    }
                }
                Err(_) if !self.files.is_empty() || !self.dirs_and_file_parents.is_empty() => {
                    return true;
                }
                Err(_) => {}
            }
        }
        // W3A-R4-P1-02：祖先已确认为本次允许替换的已跟踪非目录条目时，其下尚不存在的后代目标视为缺失
        if self.has_replaceable_tracked_non_dir_ancestor(path) {
            return false;
        }
        match git_rel_bytes_to_worktree_path(worktree_root, path) {
            Ok(disk_path) => match platform::symlink_file_identity(&disk_path) {
                Ok(id) => self.file_identities.contains(&id) || self.dir_identities.contains(&id),
                Err(err) if err.kind() == ErrorKind::NotFound => false,
                // 无法可靠读取目标节点身份（含真实未跟踪普通文件祖先引起的 ENOTDIR 及其他 I/O 错误）时 fail-closed 视为冲突
                Err(_) => true,
            },
            Err(_) => true,
        }
    }
}

/// 纯只读收集工作区受保护的未跟踪与/或被忽略本地路径集合（含空目录、父目录前缀与底层文件节点身份）
pub(super) async fn collect_protected_worktree_paths(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    protect_regular_untracked: bool,
    protect_ignored: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<ProtectedWorktreePaths, AppError> {
    let mut result = ProtectedWorktreePaths::default();

    if protect_regular_untracked {
        let files_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-files"),
            OsString::from("-o"),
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
                "探测工作区未跟踪文件已取消",
                None,
                None,
            ));
        }
        if !files_out.success {
            return Err(classify_git_write_error(
                &files_out,
                &ctx.git_dir,
                &ctx.operation_id,
                "git ls-files -o --exclude-standard",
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

        // 同时收集未跟踪空目录与嵌套仓库目录（含 `--directory`）
        let dirs_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-files"),
            OsString::from("-o"),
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
                "探测工作区未跟踪目录已取消",
                None,
                None,
            ));
        }
        if !dirs_out.success {
            return Err(classify_git_write_error(
                &dirs_out,
                &ctx.git_dir,
                &ctx.operation_id,
                "git ls-files -o --exclude-standard --directory",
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
    }

    if protect_ignored {
        let ignored = collect_ignored_untracked_worktree_paths(runner, ctx, extra_envs).await?;
        for f in ignored.files {
            result.files.insert(f);
        }
        for d in ignored.dirs_and_file_parents {
            result.dirs_and_file_parents.insert(d);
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
            AppError::internal_error(format!("填充受保护工作区路径节点身份失败: {err}"))
        })?;
    }

    Ok(result)
}

/// 扫描目标提交/树的所有文件与目录条目，返回与 `protected` 发生覆盖或类型冲突的路径集合（存在不可验证受保护路径时 fail-closed 返回）
pub(super) async fn find_tree_conflicts_with_protected_paths(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tree_or_commit_oid: &str,
    protected: &ProtectedWorktreePaths,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeSet<String>, AppError> {
    let mut conflicts = BTreeSet::new();
    if protected.is_empty() {
        return Ok(conflicts);
    }
    if protected.has_unverifiable_paths() {
        conflicts.extend(protected.unverifiable_paths().iter().cloned());
        return Ok(conflicts);
    }

    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-t"),
        OsString::from("-z"),
        OsString::from("--"),
        OsString::from(tree_or_commit_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "扫描目标树路径覆盖冲突已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-tree -r -t",
        ));
    }

    for record in out.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_idx) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = &record[..tab_idx];
        let path = &record[tab_idx + 1..];
        if path.is_empty() {
            continue;
        }
        let is_tree = meta.starts_with(b"040000 ") || meta.windows(6).any(|w| w == b" tree ");
        if is_tree {
            if protected.conflicts_with_target_dir(&ctx.worktree_root, path) {
                conflicts.insert(String::from_utf8_lossy(path).into_owned());
            }
        } else if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
            conflicts.insert(String::from_utf8_lossy(path).into_owned());
        }
    }

    Ok(conflicts)
}

/// 扫描当前 Index 全部已暂存文件路径及其父目录前缀，检查是否与 `protected` 冲突（供 `stash push --keep-index` 保护）
pub(super) async fn find_index_conflicts_with_protected_paths(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    protected: &ProtectedWorktreePaths,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeSet<String>, AppError> {
    let mut conflicts = BTreeSet::new();
    if protected.is_empty() {
        return Ok(conflicts);
    }
    if protected.has_unverifiable_paths() {
        conflicts.extend(protected.unverifiable_paths().iter().cloned());
        return Ok(conflicts);
    }

    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "扫描索引树路径覆盖冲突已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files --stage",
        ));
    }

    let mut parent_dirs: HashSet<Vec<u8>> = HashSet::new();
    for record in out.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_idx) = record.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let path = &record[tab_idx + 1..];
        if path.is_empty() {
            continue;
        }
        if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
            conflicts.insert(String::from_utf8_lossy(path).into_owned());
        }
        insert_parent_dir_prefixes(path, &mut parent_dirs);
    }
    for dir in parent_dirs {
        if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
            conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
        }
    }

    Ok(conflicts)
}

/// 磁盘节点类型分类（用于冻结路径存在性与类型转换检测）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DiskEntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// 单条工作区相对路径在预检时刻冻结的存在性、类型与底层物理节点身份（覆盖原本不存在的路径，W3A-R2-P0-02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FrozenPathPresence {
    Missing,
    Present {
        kind: DiskEntryKind,
        identity: FileIdentity,
    },
}

/// 同步探测单条路径的实时磁盘存在性与物理节点身份（任何读取失败均 fail-closed 返回错误）
pub(super) fn probe_frozen_path_presence_sync(
    worktree_root: &Path,
    raw_rel_path: &[u8],
) -> Result<FrozenPathPresence, AppError> {
    let full = git_rel_bytes_to_worktree_path(worktree_root, raw_rel_path).map_err(|reason| {
        AppError::io_error(format!(
            "无法可靠解析工作区保护路径 '{}': {reason}",
            String::from_utf8_lossy(raw_rel_path)
        ))
    })?;
    match fs::symlink_metadata(&full) {
        Ok(meta) => {
            let kind = if meta.file_type().is_symlink() {
                DiskEntryKind::Symlink
            } else if meta.is_dir() {
                DiskEntryKind::Dir
            } else if meta.is_file() {
                DiskEntryKind::File
            } else {
                DiskEntryKind::Other
            };
            let identity = platform::symlink_file_identity(&full).map_err(|err| {
                AppError::io_error(format!(
                    "无法读取受保护路径 '{}' 的底层物理节点身份: {err}",
                    String::from_utf8_lossy(raw_rel_path)
                ))
            })?;
            Ok(FrozenPathPresence::Present { kind, identity })
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(FrozenPathPresence::Missing),
        Err(err) => Err(AppError::io_error(format!(
            "检查工作区路径 '{}' 状态失败: {err}",
            String::from_utf8_lossy(raw_rel_path)
        ))),
    }
}

/// 同步采集并冻结一组可能被恢复的目标路径及父目录的磁盘身份（含原本不存在的路径，W3A-R2-P0-02 / W3A-R3-P0-11）：
/// - 按路径深度从浅到深探测；
/// - 若某浅层祖先当前为非目录物理节点（普通文件/符号链接/特殊节点），冻结该祖先并跳过更深后代，
///   既避免“文件→目录”合法转换时子路径探测触发 POSIX `ENOTDIR` 误报，又通过锁定浅层祖先物理身份保证后代在 spawn 前不可能被静默创建。
pub(super) fn capture_frozen_path_presences_sync(
    worktree_root: &Path,
    raw_paths: &HashSet<Vec<u8>>,
) -> Result<Vec<(Vec<u8>, FrozenPathPresence)>, AppError> {
    let mut expanded: HashSet<Vec<u8>> = HashSet::with_capacity(raw_paths.len() * 2);
    for p in raw_paths {
        if p.is_empty() {
            continue;
        }
        expanded.insert(p.clone());
        insert_parent_dir_prefixes(p, &mut expanded);
    }
    let mut sorted_paths: Vec<Vec<u8>> = expanded.into_iter().collect();
    sorted_paths.sort_by(|a, b| {
        let da = a.iter().filter(|&&b| b == b'/').count();
        let db = b.iter().filter(|&&b| b == b'/').count();
        da.cmp(&db).then_with(|| a.cmp(b))
    });

    let mut non_dir_ancestors: HashSet<Vec<u8>> = HashSet::new();
    let mut frozen = Vec::with_capacity(sorted_paths.len());
    for raw in sorted_paths {
        let mut blocked_by_non_dir_ancestor = false;
        for (idx, &byte) in raw.iter().enumerate() {
            if byte == b'/' && non_dir_ancestors.contains(&raw[..idx]) {
                blocked_by_non_dir_ancestor = true;
                break;
            }
        }
        if blocked_by_non_dir_ancestor {
            continue;
        }
        let presence = probe_frozen_path_presence_sync(worktree_root, &raw)?;
        if matches!(
            presence,
            FrozenPathPresence::Present {
                kind: DiskEntryKind::File | DiskEntryKind::Symlink | DiskEntryKind::Other,
                ..
            }
        ) {
            non_dir_ancestors.insert(raw.clone());
        }
        frozen.push((raw, presence));
    }
    Ok(frozen)
}

/// 在临写前零 await 同步复核全部已冻结的目标路径及父目录身份：
/// - 原本不存在的路径若此时出现新文件/目录/大小写别名，或原本路径类型/物理节点身份发生变化（含目录互换、硬链接替换），一律拦截！
pub(super) fn verify_frozen_path_presences_sync(
    worktree_root: &Path,
    frozen: &[(Vec<u8>, FrozenPathPresence)],
    operation_id: &str,
    base_state_version: u64,
    base_index_version: u64,
    op_label: &str,
) -> Result<(), AppError> {
    for (raw, expected) in frozen {
        let live = probe_frozen_path_presence_sync(worktree_root, raw)?;
        if &live != expected {
            let display = String::from_utf8_lossy(raw);
            return Err(AppError::repo_conflict(
                format!(
                    "启动{op_label}前检测到受影响路径 '{display}' 磁盘状态发生漂移（可能新增了未跟踪/忽略文件、发生目录互换或硬链接替换），已拒绝执行以保护本地内容"
                ),
                Some(operation_id.to_string()),
                Some(base_state_version),
                Some(base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "protected_worktree_path_drifted_before_spawn",
                "driftedPath": display,
            })));
        }
    }
    Ok(())
}

/// 检测指定工作区目录路径是否为嵌套 Git 仓库或已初始化子模块（内部包含 `.git` 文件或目录，W3A-R2-P0-09）
pub(super) fn is_nested_git_repo_dir_sync(dir_path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(dir_path) else {
        return false;
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return false;
    }
    fs::symlink_metadata(dir_path.join(".git")).is_ok()
}
