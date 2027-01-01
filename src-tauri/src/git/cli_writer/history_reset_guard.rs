//! History Hard Reset 深度工作区与子模块/gitlink 类型转换守卫（W3A-R2-P0-04 / W3A-R2-P0-09 / W3A-R3-P0-05 / W3A-R3-P1-16）：
//! - 覆盖所有可能被 Hard Reset 写入的已跟踪对象（含树间完全未变化的 tracked 文件）以及目标新增路径（含新增 `160000` gitlink）；
//! - 使用同一次可靠读取同时完成 Git blob 字节核验与同源 `WorktreeTargetFingerprint` 生成，彻底消除两次读取窗口；
//! - 严格拒绝不可验证指纹（`IoError` / 缺失摘要 / 缺失节点身份 / 缺失符号链接目标等），绝不放行两次不可验证相等；
//! - 移除无条件 CRLF 归一化：仅在仓库真实 Git 属性/配置启用文本转换时允许 CRLF→LF 匹配；
//! - 将现有 gitlink、已初始化子模块与嵌套仓库视为独立保护边界，拒绝未经确认的类型转换（gitlink→文件/普通目录/父目录替换）；
//! - 精准放行合法的普通文件/符号链接 ↔ 纯 tracked 目录类型转换，并在 spawn 前零 await 递归复核防未跟踪/忽略/硬链接混入。

use super::clone_crypto::{Sha1Hasher, Sha256Hasher};
use super::history_reset_filter_check::verify_clean_filtered_worktree_file_matches_index;
use super::stage_state::insert_parent_dir_prefixes;
use super::wave3a_support::{
    check_gitlink_and_nested_repo_transitions_sync, git_rel_bytes_to_worktree_path,
    is_nested_git_repo_dir_sync, probe_frozen_path_presence_sync, DiskEntryKind,
    FrozenPathPresence,
};
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader::{self, WorktreeTargetFingerprint};
use crate::ipc::{AppError, FileChangeStatus, RepoSnapshot};
use crate::platform::{self, FileIdentity};
use crate::repo_manager::{RepoHandle, WriteContext};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// Hard Reset 临写前需同步复核的单条工作区文件基线
#[derive(Debug, Clone)]
pub(super) struct HardResetWorktreeCheckItem {
    pub(super) rel_path: PathBuf,
    pub(super) expected_fp: WorktreeTargetFingerprint,
    pub(super) allow_missing: bool,
}

/// Hard Reset 临写前完整工作区、目标新增路径祖先、可替换纯 tracked 目录与子模块边界基线集合
#[derive(Debug, Default)]
pub(super) struct HardResetPreSpawnBaselines {
    pub(super) worktree_checks: Vec<HardResetWorktreeCheckItem>,
    pub(super) gitlink_presences: Vec<(Vec<u8>, FrozenPathPresence)>,
    pub(super) missing_ancestor_presences: Vec<(Vec<u8>, FrozenPathPresence)>,
    pub(super) replaceable_tracked_dirs: Vec<(Vec<u8>, FileIdentity)>,
    pub(super) replaceable_empty_gitlink_dirs: Vec<(Vec<u8>, FileIdentity)>,
    pub(super) index_dir_prefixes: HashSet<Vec<u8>>,
    pub(super) verified_tracked_non_gitlink_paths: HashSet<Vec<u8>>,
    pub(super) verified_tracked_identities: HashSet<FileIdentity>,
    pub(super) protected_nested_dirs: HashSet<Vec<u8>>,
}

/// 流式同步计算原始字节与（可选）CRLF→LF 折叠字节的 Git blob OID（零额外二次文件读取）
struct StreamingGitBlobHasher {
    oid_hex_len: usize,
    total_raw_len: u64,
    total_lf_len: u64,
    saw_crlf: bool,
    saw_nul: bool,
    prev_was_cr: bool,
    raw_chunks: Vec<u8>,
}

impl StreamingGitBlobHasher {
    fn new(oid_hex_len: usize) -> Self {
        Self {
            oid_hex_len,
            total_raw_len: 0,
            total_lf_len: 0,
            saw_crlf: false,
            saw_nul: false,
            prev_was_cr: false,
            raw_chunks: Vec::new(),
        }
    }

    fn update(&mut self, chunk: &[u8]) {
        self.total_raw_len = self.total_raw_len.saturating_add(chunk.len() as u64);
        for &b in chunk {
            if b == 0 {
                self.saw_nul = true;
            }
            if self.prev_was_cr {
                if b == b'\n' {
                    self.saw_crlf = true;
                    // 前一个 \r 被折叠，仅计入 \n
                    self.total_lf_len = self.total_lf_len.saturating_add(1);
                    self.prev_was_cr = false;
                    continue;
                } else {
                    self.total_lf_len = self.total_lf_len.saturating_add(1);
                }
            }
            if b == b'\r' {
                self.prev_was_cr = true;
            } else {
                self.prev_was_cr = false;
                self.total_lf_len = self.total_lf_len.saturating_add(1);
            }
        }
        // 仅在文件合理体积内保留原始字节以便与期望长度一致时一次性计算带头 `blob <len>\0` 的准确哈希；
        // 对超大文件使用已知 `expected_len` 预先喂 header 的增量哈希路径
        self.raw_chunks.extend_from_slice(chunk);
    }

    fn finalize_raw_hex(&self) -> Option<String> {
        compute_git_blob_oid_hex(&self.raw_chunks, self.oid_hex_len)
    }

    fn finalize_crlf_folded_hex(&self) -> Option<String> {
        if !self.saw_crlf || self.saw_nul {
            return None;
        }
        let mut lf_bytes = Vec::with_capacity(self.raw_chunks.len());
        let mut i = 0usize;
        while i < self.raw_chunks.len() {
            if i + 1 < self.raw_chunks.len()
                && self.raw_chunks[i] == b'\r'
                && self.raw_chunks[i + 1] == b'\n'
            {
                lf_bytes.push(b'\n');
                i += 2;
            } else {
                lf_bytes.push(self.raw_chunks[i]);
                i += 1;
            }
        }
        compute_git_blob_oid_hex(&lf_bytes, self.oid_hex_len)
    }
}

/// 计算任意原始字节切片对应的 Git blob 对象十六进制 OID（支持 40 位 SHA-1 与 64 位 SHA-256）
fn compute_git_blob_oid_hex(bytes: &[u8], oid_hex_len: usize) -> Option<String> {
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

/// 纯只读解析 `git ls-tree -r -t -z <tree_or_commit>` 的全部条目 `(mode, obj_type, raw_path)`
async fn list_tree_entries_with_types_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    tree_or_commit_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<(String, String, Vec<u8>)>, AppError> {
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
            "扫描目标提交树条目已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-tree -r -t (hard reset)",
        ));
    }

    let mut entries = Vec::new();
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(obj_type), Some(_oid)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        let path = rec[tab_idx + 1..].to_vec();
        if !path.is_empty() {
            entries.push((mode.to_string(), obj_type.to_string(), path));
        }
    }
    Ok(entries)
}

/// 按从浅到深顺序提取 Git 相对路径的全部父目录前缀（如 `a/b/c.txt` -> `[a, a/b]`）
fn collect_ancestor_prefixes_shallow_to_deep(raw_path: &[u8]) -> Vec<Vec<u8>> {
    let mut ancestors = Vec::new();
    for (idx, &b) in raw_path.iter().enumerate() {
        if b == b'/' && idx > 0 {
            ancestors.push(raw_path[..idx].to_vec());
        }
    }
    ancestors
}

/// 将已完成验证的非 gitlink tracked 条目登记至权威路径、物理身份及磁盘存在文件集合（排除 Deleted/Missing）
fn record_verified_tracked_entry(
    raw_path: Vec<u8>,
    fp: &WorktreeTargetFingerprint,
    verified_paths: &mut HashSet<Vec<u8>>,
    verified_identities: &mut HashSet<FileIdentity>,
    verified_existing_files: &mut HashSet<Vec<u8>>,
) {
    verified_paths.insert(raw_path.clone());
    match fp {
        WorktreeTargetFingerprint::Regular {
            identity: Some(id), ..
        }
        | WorktreeTargetFingerprint::Symlink {
            identity: Some(id), ..
        } => {
            verified_identities.insert(*id);
            verified_existing_files.insert(raw_path);
        }
        _ => {}
    }
}

/// 同步检查指定物理目录是否严格为非符号链接空目录（任何读取错误均 fail-closed 返回 Err）
fn is_empty_dir_sync(full_dir: &Path) -> Result<bool, String> {
    let meta = fs::symlink_metadata(full_dir)
        .map_err(|err| format!("读取目录 '{}' 元数据失败: {err}", full_dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(false);
    }
    let mut entries = fs::read_dir(full_dir)
        .map_err(|err| format!("读取目录 '{}' 条目失败: {err}", full_dir.display()))?;
    match entries.next() {
        None => Ok(true),
        Some(Ok(_)) => Ok(false),
        Some(Err(err)) => Err(format!("遍历目录 '{}' 条目失败: {err}", full_dir.display())),
    }
}

/// 递归校验工作区中拟被 Hard Reset 替换为文件/符号链接/新增 gitlink 的目录仅包含已验证的非 gitlink tracked 节点（W3A-R3-P1-16）：
/// - 绝不跟随任何符号链接（仅调用 `fs::symlink_metadata` 与 `platform::symlink_file_identity`）；
/// - 目录下每个子目录必须不含 `.git`、不属于受保护嵌套仓边界且属于 `index_dir_prefixes`；
/// - 目录下每个非目录节点路径必须命中 `verified_tracked_non_gitlink_paths` 且物理身份命中 `verified_tracked_identities`，
///   严防未跟踪文件、被忽略文件、嵌套 Git 仓库或外部硬链接混入被静默删除。
fn verify_replaceable_tracked_dir_sync(
    worktree_root: &Path,
    dir_raw_path: &[u8],
    index_dir_prefixes: &HashSet<Vec<u8>>,
    verified_tracked_non_gitlink_paths: &HashSet<Vec<u8>>,
    verified_tracked_identities: &HashSet<FileIdentity>,
    protected_nested_dirs: &HashSet<Vec<u8>>,
) -> Result<(), String> {
    let dir_display = String::from_utf8_lossy(dir_raw_path);
    if protected_nested_dirs.contains(dir_raw_path) {
        return Err(format!("目录 '{dir_display}' 属于受保护子模块或嵌套仓库边界"));
    }
    if !index_dir_prefixes.contains(dir_raw_path) {
        return Err(format!("目录 '{dir_display}' 不属于当前索引已跟踪目录前缀"));
    }
    let root_full = git_rel_bytes_to_worktree_path(worktree_root, dir_raw_path)?;
    let root_meta = fs::symlink_metadata(&root_full)
        .map_err(|err| format!("读取目录 '{dir_display}' 元数据失败: {err}"))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(format!("路径 '{dir_display}' 当前已不再是真实目录"));
    }
    if is_nested_git_repo_dir_sync(&root_full) {
        return Err(format!("目录 '{dir_display}' 内部包含 .git 标记（嵌套仓库）"));
    }

    let mut stack: Vec<(Vec<u8>, PathBuf)> = vec![(dir_raw_path.to_vec(), root_full)];
    while let Some((cur_raw, cur_full)) = stack.pop() {
        let read_dir = fs::read_dir(&cur_full).map_err(|err| {
            format!(
                "读取目录 '{}' 内容失败: {err}",
                String::from_utf8_lossy(&cur_raw)
            )
        })?;
        for entry_res in read_dir {
            let entry = entry_res.map_err(|err| {
                format!(
                    "遍历目录 '{}' 子项失败: {err}",
                    String::from_utf8_lossy(&cur_raw)
                )
            })?;
            let file_name = entry.file_name();
            let name_bytes = file_name.as_encoded_bytes();
            if name_bytes.eq_ignore_ascii_case(b".git") {
                return Err(format!(
                    "目录 '{}' 包含嵌套仓库标记 '.git'",
                    String::from_utf8_lossy(&cur_raw)
                ));
            }
            let mut child_raw = Vec::with_capacity(cur_raw.len() + 1 + name_bytes.len());
            child_raw.extend_from_slice(&cur_raw);
            child_raw.push(b'/');
            child_raw.extend_from_slice(name_bytes);
            let child_full = cur_full.join(&file_name);
            let child_display = String::from_utf8_lossy(&child_raw);

            let meta = fs::symlink_metadata(&child_full)
                .map_err(|err| format!("读取子节点 '{child_display}' 元数据失败: {err}"))?;
            if !meta.file_type().is_symlink() && meta.is_dir() {
                if protected_nested_dirs.contains(&child_raw)
                    || is_nested_git_repo_dir_sync(&child_full)
                {
                    return Err(format!(
                        "子目录 '{child_display}' 为受保护子模块或嵌套 Git 仓库"
                    ));
                }
                if !index_dir_prefixes.contains(&child_raw) {
                    return Err(format!(
                        "子目录 '{child_display}' 不在已跟踪目录前缀中（可能为未跟踪或被忽略目录）"
                    ));
                }
                stack.push((child_raw, child_full));
            } else {
                if !verified_tracked_non_gitlink_paths.contains(&child_raw) {
                    return Err(format!(
                        "节点 '{child_display}' 不在已验证 tracked 集合中（可能为未跟踪或被忽略文件）"
                    ));
                }
                let id = platform::symlink_file_identity(&child_full).map_err(|err| {
                    format!("读取节点 '{child_display}' 底层物理身份失败: {err}")
                })?;
                if !verified_tracked_identities.contains(&id) {
                    return Err(format!(
                        "节点 '{child_display}' 物理身份未命中已验证 tracked 节点集合（可能被替换或混入外部硬链接）"
                    ));
                }
            }
        }
    }

    Ok(())
}

/// 收集并验证 Hard Reset 全部工作区基线与 gitlink 保护边界（W3A-R2-P0-04 / W3A-R2-P0-09）：
/// 1. 校验子模块 gitlink / 嵌套仓库边界不被类型转换为普通文件/普通目录或父目录替换；
/// 2. 拦截确认快照后新出现的脏改动；
/// 3. 复核确认前已有脏修改的文件实时指纹（不可验证指纹一律 fail-closed 拒绝）；
/// 4. 对**当前 Index 中全部 stage-0 已跟踪文件**（包含 `HEAD` 与目标树之间完全无变化的 tracked 文件！）用单次读取同时完成字节校验与同源指纹构建（按真实 Git 属性控制 CRLF）；
/// 5. 对**目标提交新增路径**（目标树有、当前 Index 无的路径及其新增父目录）记录 `Missing` 基线，纳入 spawn 前零 await 终检！
pub(super) async fn verify_and_capture_hard_reset_baselines(
    handle: &RepoHandle,
    confirmed_snapshot: &RepoSnapshot,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pre_head_oid: &str,
    target_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<HardResetPreSpawnBaselines, AppError> {
    let (pub_state, pub_index, published_targets) = handle.latest_published_worktree_targets();
    let published_aligned =
        pub_state == ctx.base_state_version && pub_index == ctx.base_index_version;

    // 确认快照时刻已有工作区改动的已跟踪路径集合（记录是否原本为 Deleted）
    let mut snapshot_dirty_worktree: HashMap<String, bool> = HashMap::new();
    for entry in &confirmed_snapshot.files {
        if entry.worktree_status != FileChangeStatus::Unmodified
            && entry.worktree_status != FileChangeStatus::Untracked
        {
            snapshot_dirty_worktree.insert(
                entry.repo_path.clone(),
                entry.worktree_status == FileChangeStatus::Deleted,
            );
        }
    }

    // 读取当前 Index 全部 stage-0 条目、HEAD 树条目与目标提交树条目
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let ls_cmd = build_readonly_aux_git_command(runner, ctx, &ls_args, extra_envs)?;
    let ls_out = runner
        .run_command(ls_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if ls_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取索引条目校验 Hard Reset 已取消",
            None,
            None,
        ));
    }
    if !ls_out.success {
        return Err(classify_git_write_error(
            &ls_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files --stage",
        ));
    }

    let mut index_blobs: HashMap<Vec<u8>, (String, String)> = HashMap::new();
    let mut existing_gitlinks: HashSet<Vec<u8>> = HashSet::new();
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
            if mode == "160000" {
                existing_gitlinks.insert(path.clone());
            }
            index_blobs.insert(path, (mode.to_string(), oid.to_ascii_lowercase()));
        }
    }

    let head_tree_entries =
        list_tree_entries_with_types_readonly(runner, ctx, pre_head_oid, extra_envs).await?;
    for (mode, _ty, path) in &head_tree_entries {
        if mode == "160000" {
            existing_gitlinks.insert(path.clone());
        }
    }

    // 确认快照中处于脏态的 gitlink（如子模块内部有未提交修改）在磁盘上表现为目录，
    // 已由下方 gitlink 类型转换边界与冻结目录身份独立守护，不再按常规文件指纹校验
    let existing_gitlink_encoded: HashSet<String> = existing_gitlinks
        .iter()
        .map(|raw| reader::encode_repo_path_bytes(raw))
        .collect();
    snapshot_dirty_worktree.retain(|repo_path, _| !existing_gitlink_encoded.contains(repo_path));

    let target_tree_entries =
        list_tree_entries_with_types_readonly(runner, ctx, target_oid_lower, extra_envs).await?;

    // 1. W3A-R2-P0-09：严格校验所有 gitlink、已初始化子模块与嵌套仓库边界（复用共享守卫）
    let wt_for_gitlink = ctx.worktree_root.clone();
    let existing_gitlinks_for_check = existing_gitlinks.clone();
    let target_entries_for_check = target_tree_entries.clone();
    let op_id_g = ctx.operation_id.clone();
    let base_s_g = ctx.base_state_version;
    let base_i_g = ctx.base_index_version;
    let (mut protected_nested_dirs, mut gitlink_presences) = tokio::task::spawn_blocking(move || {
        check_gitlink_and_nested_repo_transitions_sync(
            &wt_for_gitlink,
            &existing_gitlinks_for_check,
            &target_entries_for_check,
            &op_id_g,
            base_s_g,
            base_i_g,
            "Hard Reset",
            "hard_reset_gitlink_type_transition_blocked",
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("校验 Hard Reset 子模块边界失败: {err}")))??;

    // 维护 3 个权威集合，用于步骤 5 与临写前复核精准区分合法 tracked 类型转换与未跟踪/忽略碰撞（W3A-R3-P0-05 / W3A-R3-P1-16）
    let mut index_dir_prefixes: HashSet<Vec<u8>> = HashSet::new();
    for (raw_path, (mode, _oid)) in &index_blobs {
        if mode != "160000" {
            insert_parent_dir_prefixes(raw_path, &mut index_dir_prefixes);
        }
    }
    let mut verified_tracked_non_gitlink_paths: HashSet<Vec<u8>> = HashSet::new();
    let mut verified_tracked_identities: HashSet<FileIdentity> = HashSet::new();
    let mut verified_existing_tracked_file_paths: HashSet<Vec<u8>> = HashSet::new();

    // 2. 实时检查已跟踪工作区状态，拦截确认后新出现的脏修改
    let status_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uno"),
    ];
    let status_cmd = build_readonly_aux_git_command(runner, ctx, &status_args, extra_envs)?;
    let status_out = runner
        .run_command(status_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if status_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Hard Reset 工作区状态已取消",
            None,
            None,
        ));
    }
    if !status_out.success {
        return Err(classify_git_write_error(
            &status_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git status (hard reset worktree check)",
        ));
    }

    let mut newly_dirty_paths: Vec<String> = Vec::new();
    let mut records = status_out.stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let raw_path = &rec[3..];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = records.next();
        }
        if y != b' ' && y != b'?' && y != b'!' {
            let encoded = reader::encode_repo_path_bytes(raw_path);
            if !existing_gitlink_encoded.contains(&encoded)
                && !snapshot_dirty_worktree.contains_key(&encoded)
            {
                newly_dirty_paths.push(String::from_utf8_lossy(raw_path).into_owned());
            }
        }
    }
    if !newly_dirty_paths.is_empty() {
        let preview = newly_dirty_paths
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::stale_state(
            format!(
                "检测到确认 Hard Reset 后工作区新增了未确认改动（{preview}），已拒绝执行以防覆盖刚保存的内容，请刷新后重新确认"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "hard_reset_worktree_changed_after_confirm",
            "changedPaths": newly_dirty_paths,
        })));
    }

    let mut worktree_checks: Vec<HardResetWorktreeCheckItem> = Vec::new();
    let mut seen_rel_paths: HashSet<PathBuf> = HashSet::new();

    // 3. 逐项复核确认前已有脏改动的文件：严格要求基线与实时指纹均为可验证状态且完全相等（W3A-R2-P0-04）
    if !snapshot_dirty_worktree.is_empty() {
        if !published_aligned {
            return Err(AppError::stale_state(
                "当前工作区包含已修改文件，但确认快照对应的工作区基线指纹已过期，无法确认 Hard Reset 覆盖范围，请刷新后重试",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "hard_reset_worktree_baseline_unverifiable",
            })));
        }

        type DirtyWorktreeCheckItem = (
            Vec<u8>,
            String,
            PathBuf,
            Option<WorktreeTargetFingerprint>,
            bool,
        );
        let dirty_items: Vec<DirtyWorktreeCheckItem> = snapshot_dirty_worktree
                .iter()
                .map(|(repo_path, &allow_missing)| {
                    let expected_fp = published_targets.get(repo_path).cloned();
                    let raw = reader::decode_repo_path_bytes(repo_path)?;
                    let rel =
                        platform::path_buf_from_raw_bytes(&raw).map_err(AppError::invalid_input)?;
                    Ok((raw, repo_path.clone(), rel, expected_fp, allow_missing))
                })
                .collect::<Result<Vec<_>, AppError>>()?;

        let wt_root = ctx.worktree_root.clone();
        let cancel_opt = ctx.cancel.clone();
        let op_id = ctx.operation_id.clone();
        let base_s = ctx.base_state_version;
        let base_i = ctx.base_index_version;
        let checked = tokio::task::spawn_blocking(
            move || -> Result<Vec<(Vec<u8>, HardResetWorktreeCheckItem)>, AppError> {
                let mut out = Vec::with_capacity(dirty_items.len());
                for (raw_path, repo_path, rel_path, expected_fp_opt, allow_missing) in dirty_items {
                    let Some(expected_fp) = expected_fp_opt else {
                        return Err(AppError::stale_state(
                            format!(
                                "文件 '{repo_path}' 缺少确认快照对应的工作区内容指纹（可能超出扫描缓存上限），无法确认 Hard Reset 覆盖范围，已拒绝执行"
                            ),
                            Some(op_id),
                            Some(base_s),
                            Some(base_i),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "hard_reset_worktree_baseline_unverifiable",
                            "path": repo_path,
                        })));
                    };
                    if !reader::is_worktree_fingerprint_verifiable(&expected_fp, allow_missing) {
                        return Err(AppError::stale_state(
                            format!(
                                "文件 '{repo_path}' 的确认基线指纹不可验证，无法证明内容未变，已拒绝执行 Hard Reset"
                            ),
                            Some(op_id),
                            Some(base_s),
                            Some(base_i),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "hard_reset_worktree_baseline_unverifiable",
                            "path": repo_path,
                        })));
                    }
                    let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                        &wt_root,
                        &rel_path,
                        cancel_opt.as_ref(),
                    )?;
                    if !reader::is_worktree_fingerprint_verifiable(&live_fp, allow_missing) {
                        return Err(AppError::stale_state(
                            format!(
                                "文件 '{repo_path}' 的当前工作区状态不可可靠读取验证，已拒绝执行 Hard Reset"
                            ),
                            Some(op_id),
                            Some(base_s),
                            Some(base_i),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "hard_reset_worktree_baseline_unverifiable",
                            "path": repo_path,
                        })));
                    }
                    if live_fp != expected_fp {
                        return Err(AppError::stale_state(
                            format!(
                                "文件 '{repo_path}' 的工作区内容在确认 Hard Reset 后已被外部修改，已拒绝覆盖，请刷新后重新确认"
                            ),
                            Some(op_id),
                            Some(base_s),
                            Some(base_i),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "hard_reset_worktree_changed_after_confirm",
                            "path": repo_path,
                        })));
                    }
                    out.push((
                        raw_path,
                        HardResetWorktreeCheckItem {
                            rel_path,
                            expected_fp: live_fp,
                            allow_missing,
                        },
                    ));
                }
                Ok(out)
            },
        )
        .await
        .map_err(|err| {
            AppError::internal_error(format!("等待 Hard Reset 脏文件指纹校验任务失败: {err}"))
        })??;

        for (raw_path, item) in checked {
            record_verified_tracked_entry(
                raw_path,
                &item.expected_fp,
                &mut verified_tracked_non_gitlink_paths,
                &mut verified_tracked_identities,
                &mut verified_existing_tracked_file_paths,
            );
            seen_rel_paths.insert(item.rel_path.clone());
            worktree_checks.push(item);
        }
    }

    // 4. W3A-R2-P0-04：对当前 Index 中**全部**确认时为干净的 stage-0 已跟踪文件（涵盖树间完全无变化的 tracked 文件！），
    //    使用**单次读取**同时验证磁盘字节 == Index blob OID 与构建同源可验证指纹，绝不再读第二次！
    let mut clean_index_items: Vec<(Vec<u8>, String, PathBuf, String, String)> = Vec::new();
    for (raw_path, (mode, blob_oid)) in &index_blobs {
        if mode == "160000" {
            // gitlink 已在步骤 1 作为独立保护边界核验并冻结
            continue;
        }
        let encoded = reader::encode_repo_path_bytes(raw_path);
        if snapshot_dirty_worktree.contains_key(&encoded) {
            continue;
        }
        let rel_path = platform::path_buf_from_raw_bytes(raw_path).map_err(|err| {
            AppError::stale_state(
                format!(
                    "无法解码已跟踪路径 '{}' 校验 Hard Reset 安全边界：{err}",
                    String::from_utf8_lossy(raw_path)
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
        })?;
        clean_index_items.push((
            raw_path.clone(),
            String::from_utf8_lossy(raw_path).into_owned(),
            rel_path,
            mode.clone(),
            blob_oid.clone(),
        ));
    }

    if !clean_index_items.is_empty() {
        let wt_root = ctx.worktree_root.clone();
        let cancel_opt = ctx.cancel.clone();
        let op_id = ctx.operation_id.clone();
        let base_s = ctx.base_state_version;
        let base_i = ctx.base_index_version;

        // 单次读取验证，并分别收集仅通过 CRLF 折叠匹配的候选路径与可能经 clean filter / LFS / encoding 转换的候选路径
        struct CrlfCandidate {
            raw_path: Vec<u8>,
            display_p: String,
            blob_oid: String,
            item: HardResetWorktreeCheckItem,
        }
        struct CleanFilterCandidate {
            raw_path: Vec<u8>,
            display_p: String,
            blob_oid: String,
            item: HardResetWorktreeCheckItem,
        }

        type CleanIndexCheckPartition = (
            Vec<(Vec<u8>, HardResetWorktreeCheckItem)>,
            Vec<CrlfCandidate>,
            Vec<CleanFilterCandidate>,
        );
        let (verified_clean, crlf_candidates, clean_filter_candidates) = tokio::task::spawn_blocking(
            move || -> Result<CleanIndexCheckPartition, AppError> {
                let mut verified = Vec::with_capacity(clean_index_items.len());
                let mut crlf_cands = Vec::new();
                let mut filter_cands = Vec::new();
                for (raw_path, display_p, rel_path, mode, blob_oid) in clean_index_items {
                    let mut stream_hasher = StreamingGitBlobHasher::new(blob_oid.len());
                    let fp = reader::probe_worktree_target_fingerprint_single_read_with_consumer(
                        &wt_root,
                        &rel_path,
                        cancel_opt.as_ref(),
                        |chunk| stream_hasher.update(chunk),
                    )?;

                    // 严格检查指纹可验证且类型匹配 Index mode
                    let type_ok = match (&fp, mode.as_str()) {
                        (WorktreeTargetFingerprint::Symlink { .. }, "120000") => true,
                        (WorktreeTargetFingerprint::Regular { .. }, m) if m != "120000" => true,
                        _ => false,
                    };
                    if !type_ok || !reader::is_worktree_fingerprint_verifiable(&fp, false) {
                        return Err(AppError::stale_state(
                            format!(
                                "已跟踪工作区文件 '{display_p}' 类型变化、缺失或无法可靠验证内容，已拒绝执行 Hard Reset，请刷新后重试"
                            ),
                            Some(op_id),
                            Some(base_s),
                            Some(base_i),
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "hard_reset_worktree_changed_after_confirm",
                            "path": display_p,
                        })));
                    }

                    let raw_matches = stream_hasher
                        .finalize_raw_hex()
                        .is_some_and(|oid| oid.eq_ignore_ascii_case(&blob_oid));
                    if raw_matches {
                        verified.push((
                            raw_path,
                            HardResetWorktreeCheckItem {
                                rel_path,
                                expected_fp: fp,
                                allow_missing: false,
                            },
                        ));
                        continue;
                    }

                    // 不允许无条件 CRLF 归一化：仅当普通文件且折叠匹配时送往真实属性核查
                    let crlf_folded_matches = mode != "120000"
                        && stream_hasher
                            .finalize_crlf_folded_hex()
                            .is_some_and(|oid| oid.eq_ignore_ascii_case(&blob_oid));
                    if crlf_folded_matches {
                        crlf_cands.push(CrlfCandidate {
                            raw_path,
                            display_p,
                            blob_oid,
                            item: HardResetWorktreeCheckItem {
                                rel_path,
                                expected_fp: fp,
                                allow_missing: false,
                            },
                        });
                        continue;
                    }

                    // W3A-R4-P1-03：普通文件原始字节不等于 Index blob 时，送往 Git 有效属性与 clean 转换核查
                    // （支持干净 Git LFS / clean filter / working-tree-encoding / ident，同时保留独立原始字节指纹）
                    if mode != "120000" {
                        filter_cands.push(CleanFilterCandidate {
                            raw_path,
                            display_p,
                            blob_oid,
                            item: HardResetWorktreeCheckItem {
                                rel_path,
                                expected_fp: fp,
                                allow_missing: false,
                            },
                        });
                        continue;
                    }

                    return Err(AppError::stale_state(
                        format!(
                            "工作区文件 '{display_p}' 字节内容已与确认快照不一致（可能刚被外部编辑保存），已拒绝覆盖，请刷新后重新确认"
                        ),
                        Some(op_id),
                        Some(base_s),
                        Some(base_i),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "hard_reset_worktree_changed_after_confirm",
                        "path": display_p,
                    })));
                }
                Ok((verified, crlf_cands, filter_cands))
            },
        )
        .await
        .map_err(|err| {
            AppError::internal_error(format!("等待 Hard Reset 单次读取字节核验失败: {err}"))
        })??;

        for (raw_path, item) in verified_clean {
            record_verified_tracked_entry(
                raw_path,
                &item.expected_fp,
                &mut verified_tracked_non_gitlink_paths,
                &mut verified_tracked_identities,
                &mut verified_existing_tracked_file_paths,
            );
            if seen_rel_paths.insert(item.rel_path.clone()) {
                worktree_checks.push(item);
            }
        }

        if !crlf_candidates.is_empty() {
            for cand in crlf_candidates {
                // W3A-R6-P0-04 / W3A-R5-P1-02：自行计算的 CRLF 折叠结果仅用于候选分类，绝不凭 `text=auto` 等属性字符串单独放行；
                // 统一以 Git 原生 `hash-object --path` 实际 clean 转换结果（含二进制/独立 CR 内容判定及任意具名 clean filter）
                // 与 Index blob 精确匹配作为最终放行依据，并复核独立原始字节指纹。
                let clean_filter_allowed = verify_clean_filtered_worktree_file_matches_index(
                    runner,
                    ctx,
                    &cand.raw_path,
                    &cand.item.rel_path,
                    &cand.blob_oid,
                    &cand.item.expected_fp,
                    extra_envs,
                )
                .await?;
                if !clean_filter_allowed {
                    return Err(AppError::stale_state(
                        format!(
                            "工作区文件 '{}' 存在未被 Git 实际转换消除的 CRLF 换行字节变动（当前路径经 Git 实际 clean 转换后与暂存区不一致），已拒绝覆盖，请刷新后重新确认",
                            cand.display_p
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "hard_reset_crlf_change_without_text_attr",
                        "path": cand.display_p,
                    })));
                }
                record_verified_tracked_entry(
                    cand.raw_path,
                    &cand.item.expected_fp,
                    &mut verified_tracked_non_gitlink_paths,
                    &mut verified_tracked_identities,
                    &mut verified_existing_tracked_file_paths,
                );
                if seen_rel_paths.insert(cand.item.rel_path.clone()) {
                    worktree_checks.push(cand.item);
                }
            }
        }

        if !clean_filter_candidates.is_empty() {
            for cand in clean_filter_candidates {
                let clean_matches = verify_clean_filtered_worktree_file_matches_index(
                    runner,
                    ctx,
                    &cand.raw_path,
                    &cand.item.rel_path,
                    &cand.blob_oid,
                    &cand.item.expected_fp,
                    extra_envs,
                )
                .await?;
                if !clean_matches {
                    return Err(AppError::stale_state(
                        format!(
                            "工作区文件 '{}' 字节内容已与确认快照不一致（可能刚被外部编辑保存），已拒绝覆盖，请刷新后重新确认",
                            cand.display_p
                        ),
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "hard_reset_worktree_changed_after_confirm",
                        "path": cand.display_p,
                    })));
                }
                record_verified_tracked_entry(
                    cand.raw_path,
                    &cand.item.expected_fp,
                    &mut verified_tracked_non_gitlink_paths,
                    &mut verified_tracked_identities,
                    &mut verified_existing_tracked_file_paths,
                );
                if seen_rel_paths.insert(cand.item.rel_path.clone()) {
                    worktree_checks.push(cand.item);
                }
            }
        }
    }

    // 5. W3A-R2-P0-04 / W3A-R3-P0-05 / W3A-R3-P1-16：
    //    覆盖目标提交全部新增路径（含普通文件、符号链接与新增 `160000` gitlink）：
    //    - 先遍历祖先前缀：命中已验证存在的 tracked 文件/符号链接则放行合法「文件/符号链接→目录」转换；
    //      否则拦截任意磁盘非目录祖先，并将原本 `Missing` 的祖先冻结进 `missing_ancestor_presences`；
    //    - 对普通文件/符号链接遇 `Dir` 时，经 `verify_replaceable_tracked_dir_sync` 放行纯 tracked 目录转换并记录至 `replaceable_tracked_dirs`；
    //    - 对新增 `160000` gitlink 全面校验占用（拦截文件/符号链接/非空未跟踪目录，放行 Missing、已通过嵌套边界、干净空目录或纯 tracked 目录）。
    enum TargetNewEntry {
        RegularOrSymlink { raw_path: Vec<u8>, rel_path: PathBuf },
        NewGitlink { raw_path: Vec<u8> },
    }

    let mut target_new_entries: Vec<TargetNewEntry> = Vec::new();
    let mut seen_new_gitlinks: HashSet<Vec<u8>> = HashSet::new();
    for (t_mode, _t_type, t_path) in &target_tree_entries {
        if t_mode == "040000" {
            continue;
        }
        if t_mode == "160000" {
            if existing_gitlinks.contains(t_path) || index_blobs.contains_key(t_path) {
                continue;
            }
            if seen_new_gitlinks.insert(t_path.clone()) {
                target_new_entries.push(TargetNewEntry::NewGitlink {
                    raw_path: t_path.clone(),
                });
            }
            continue;
        }
        if index_blobs.contains_key(t_path) {
            continue;
        }
        let rel_path = platform::path_buf_from_raw_bytes(t_path).map_err(|err| {
            AppError::stale_state(
                format!(
                    "无法解码目标新增路径 '{}' 校验 Hard Reset 安全边界：{err}",
                    String::from_utf8_lossy(t_path)
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
        })?;
        if seen_rel_paths.insert(rel_path.clone()) {
            target_new_entries.push(TargetNewEntry::RegularOrSymlink {
                raw_path: t_path.clone(),
                rel_path,
            });
        }
    }

    let mut missing_ancestor_presences: Vec<(Vec<u8>, FrozenPathPresence)> = Vec::new();
    let mut replaceable_tracked_dirs: Vec<(Vec<u8>, FileIdentity)> = Vec::new();
    let mut replaceable_empty_gitlink_dirs: Vec<(Vec<u8>, FileIdentity)> = Vec::new();

    if !target_new_entries.is_empty() {
        let wt_root = ctx.worktree_root.clone();
        let cancel_opt = ctx.cancel.clone();
        let op_id = ctx.operation_id.clone();
        let base_s = ctx.base_state_version;
        let base_i = ctx.base_index_version;
        let seen_gitlink_presences_init: HashSet<Vec<u8>> = gitlink_presences
            .iter()
            .map(|(p, _)| p.clone())
            .collect();

        struct Step5Outcome {
            missing_checks: Vec<HardResetWorktreeCheckItem>,
            new_gitlink_presences: Vec<(Vec<u8>, FrozenPathPresence)>,
            missing_ancestor_presences: Vec<(Vec<u8>, FrozenPathPresence)>,
            replaceable_tracked_dirs: Vec<(Vec<u8>, FileIdentity)>,
            replaceable_empty_gitlink_dirs: Vec<(Vec<u8>, FileIdentity)>,
            index_dir_prefixes: HashSet<Vec<u8>>,
            verified_tracked_non_gitlink_paths: HashSet<Vec<u8>>,
            verified_tracked_identities: HashSet<FileIdentity>,
            protected_nested_dirs: HashSet<Vec<u8>>,
        }

        let step5 = tokio::task::spawn_blocking(move || -> Result<Step5Outcome, AppError> {
            let mut missing_checks = Vec::new();
            let mut new_gitlink_presences = Vec::new();
            let mut missing_ancestors = Vec::new();
            let mut rep_tracked_dirs = Vec::new();
            let mut rep_empty_gitlink_dirs = Vec::new();
            let mut seen_gitlink_presences = seen_gitlink_presences_init;
            let mut seen_missing_ancestors: HashSet<Vec<u8>> = HashSet::new();
            let mut seen_rep_tracked_dirs: HashSet<Vec<u8>> = HashSet::new();
            let mut seen_rep_empty_dirs: HashSet<Vec<u8>> = HashSet::new();

            for entry in target_new_entries {
                let raw_p = match &entry {
                    TargetNewEntry::RegularOrSymlink { raw_path, .. } => raw_path.as_slice(),
                    TargetNewEntry::NewGitlink { raw_path } => raw_path.as_slice(),
                };
                let display_p = String::from_utf8_lossy(raw_p);

                // 先遍历祖先前缀（从浅到深）：放行合法「已验证 tracked 文件/符号链接 → 目录」转换，并冻结 Missing 祖先
                let mut allowed_by_tracked_file_ancestor = false;
                for anc in collect_ancestor_prefixes_shallow_to_deep(raw_p) {
                    if verified_existing_tracked_file_paths.contains(&anc) {
                        allowed_by_tracked_file_ancestor = true;
                        break;
                    }
                    match probe_frozen_path_presence_sync(&wt_root, &anc)? {
                        FrozenPathPresence::Missing => {
                            if seen_missing_ancestors.insert(anc.clone()) {
                                missing_ancestors.push((anc, FrozenPathPresence::Missing));
                            }
                            break;
                        }
                        FrozenPathPresence::Present {
                            kind: DiskEntryKind::Dir,
                            ..
                        } => {}
                        FrozenPathPresence::Present { kind, .. } => {
                            return Err(AppError::repo_conflict(
                                format!(
                                    "目标提交新增路径 '{display_p}' 的祖先路径 '{}' 当前磁盘上已存在非目录项（类型 {:?}），已拒绝 Hard Reset 覆盖",
                                    String::from_utf8_lossy(&anc),
                                    kind
                                ),
                                Some(op_id.clone()),
                                Some(base_s),
                                Some(base_i),
                            )
                            .with_sanitized_details(serde_json::json!({
                                "reason": "hard_reset_target_new_path_occupied",
                                "path": display_p,
                                "ancestorPath": String::from_utf8_lossy(&anc),
                            })));
                        }
                    }
                }
                if allowed_by_tracked_file_ancestor {
                    continue;
                }

                match entry {
                    TargetNewEntry::RegularOrSymlink { raw_path, rel_path } => {
                        let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                            &wt_root,
                            &rel_path,
                            cancel_opt.as_ref(),
                        )?;
                        match live_fp {
                            WorktreeTargetFingerprint::Missing => {
                                missing_checks.push(HardResetWorktreeCheckItem {
                                    rel_path,
                                    expected_fp: WorktreeTargetFingerprint::Missing,
                                    allow_missing: true,
                                });
                            }
                            WorktreeTargetFingerprint::Dir => {
                                if index_dir_prefixes.contains(&raw_path)
                                    && !protected_nested_dirs.contains(&raw_path)
                                {
                                    if let Err(detail) = verify_replaceable_tracked_dir_sync(
                                        &wt_root,
                                        &raw_path,
                                        &index_dir_prefixes,
                                        &verified_tracked_non_gitlink_paths,
                                        &verified_tracked_identities,
                                        &protected_nested_dirs,
                                    ) {
                                        return Err(AppError::repo_conflict(
                                            format!(
                                                "目标提交新增路径 '{}' 当前目录无法确认仅含已跟踪文件（{detail}），已拒绝 Hard Reset 覆盖",
                                                String::from_utf8_lossy(&raw_path)
                                            ),
                                            Some(op_id.clone()),
                                            Some(base_s),
                                            Some(base_i),
                                        )
                                        .with_sanitized_details(serde_json::json!({
                                            "reason": "hard_reset_target_new_path_occupied",
                                            "path": String::from_utf8_lossy(&raw_path),
                                            "detail": detail,
                                        })));
                                    }
                                    match probe_frozen_path_presence_sync(&wt_root, &raw_path)? {
                                        FrozenPathPresence::Present {
                                            kind: DiskEntryKind::Dir,
                                            identity,
                                        } => {
                                            if seen_rep_tracked_dirs.insert(raw_path.clone()) {
                                                rep_tracked_dirs.push((raw_path, identity));
                                            }
                                        }
                                        _ => {
                                            return Err(AppError::repo_conflict(
                                                format!(
                                                    "目标提交新增路径 '{}' 目录状态在校验瞬间发生漂移，已拒绝 Hard Reset 覆盖",
                                                    String::from_utf8_lossy(&raw_path)
                                                ),
                                                Some(op_id.clone()),
                                                Some(base_s),
                                                Some(base_i),
                                            )
                                            .with_sanitized_details(serde_json::json!({
                                                "reason": "hard_reset_target_new_path_occupied",
                                                "path": String::from_utf8_lossy(&raw_path),
                                            })));
                                        }
                                    }
                                } else {
                                    return Err(AppError::repo_conflict(
                                        format!(
                                            "目标提交新增路径 '{}' 当前磁盘上已存在未跟踪或受保护目录，已拒绝 Hard Reset 覆盖",
                                            String::from_utf8_lossy(&raw_path)
                                        ),
                                        Some(op_id.clone()),
                                        Some(base_s),
                                        Some(base_i),
                                    )
                                    .with_sanitized_details(serde_json::json!({
                                        "reason": "hard_reset_target_new_path_occupied",
                                        "path": String::from_utf8_lossy(&raw_path),
                                    })));
                                }
                            }
                            _ => {
                                return Err(AppError::repo_conflict(
                                    format!(
                                        "目标提交新增路径 '{}' 当前磁盘上已存在未跟踪或冲突项，已拒绝 Hard Reset 覆盖",
                                        String::from_utf8_lossy(&raw_path)
                                    ),
                                    Some(op_id.clone()),
                                    Some(base_s),
                                    Some(base_i),
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "hard_reset_target_new_path_occupied",
                                    "path": String::from_utf8_lossy(&raw_path),
                                })));
                            }
                        }
                    }
                    TargetNewEntry::NewGitlink { raw_path } => {
                        match probe_frozen_path_presence_sync(&wt_root, &raw_path)? {
                            FrozenPathPresence::Missing => {
                                if seen_gitlink_presences.insert(raw_path.clone()) {
                                    new_gitlink_presences
                                        .push((raw_path, FrozenPathPresence::Missing));
                                }
                            }
                            FrozenPathPresence::Present {
                                kind: DiskEntryKind::Dir,
                                identity,
                            } => {
                                if protected_nested_dirs.contains(&raw_path) {
                                    // 步骤 1 已校验放行并冻结进 gitlink_presences
                                    continue;
                                }
                                let full_dir = git_rel_bytes_to_worktree_path(&wt_root, &raw_path)
                                    .map_err(|reason| {
                                        AppError::repo_conflict(
                                            format!(
                                                "无法解析新增子模块路径 '{}': {reason}",
                                                String::from_utf8_lossy(&raw_path)
                                            ),
                                            Some(op_id.clone()),
                                            Some(base_s),
                                            Some(base_i),
                                        )
                                        .with_sanitized_details(serde_json::json!({
                                            "reason": "hard_reset_target_new_path_occupied",
                                            "path": String::from_utf8_lossy(&raw_path),
                                        }))
                                    })?;
                                match is_empty_dir_sync(&full_dir) {
                                    Ok(true) => {
                                        if seen_rep_empty_dirs.insert(raw_path.clone()) {
                                            rep_empty_gitlink_dirs.push((raw_path, identity));
                                        }
                                    }
                                    Ok(false) => {
                                        if index_dir_prefixes.contains(&raw_path)
                                            && verify_replaceable_tracked_dir_sync(
                                                &wt_root,
                                                &raw_path,
                                                &index_dir_prefixes,
                                                &verified_tracked_non_gitlink_paths,
                                                &verified_tracked_identities,
                                                &protected_nested_dirs,
                                            )
                                            .is_ok()
                                        {
                                            if seen_rep_tracked_dirs.insert(raw_path.clone()) {
                                                rep_tracked_dirs.push((raw_path, identity));
                                            }
                                        } else {
                                            return Err(AppError::repo_conflict(
                                                format!(
                                                    "目标提交新增子模块 gitlink 路径 '{}' 当前磁盘上已存在非空未跟踪或受保护目录，已拒绝 Hard Reset 覆盖",
                                                    String::from_utf8_lossy(&raw_path)
                                                ),
                                                Some(op_id.clone()),
                                                Some(base_s),
                                                Some(base_i),
                                            )
                                            .with_sanitized_details(serde_json::json!({
                                                "reason": "hard_reset_target_new_path_occupied",
                                                "path": String::from_utf8_lossy(&raw_path),
                                            })));
                                        }
                                    }
                                    Err(detail) => {
                                        return Err(AppError::repo_conflict(
                                            format!(
                                                "无法校验目标提交新增子模块 gitlink 路径 '{}' 目录状态（{detail}），已拒绝 Hard Reset 覆盖",
                                                String::from_utf8_lossy(&raw_path)
                                            ),
                                            Some(op_id.clone()),
                                            Some(base_s),
                                            Some(base_i),
                                        )
                                        .with_sanitized_details(serde_json::json!({
                                            "reason": "hard_reset_target_new_path_occupied",
                                            "path": String::from_utf8_lossy(&raw_path),
                                            "detail": detail,
                                        })));
                                    }
                                }
                            }
                            FrozenPathPresence::Present { kind, .. } => {
                                return Err(AppError::repo_conflict(
                                    format!(
                                        "目标提交新增子模块 gitlink 路径 '{}' 当前磁盘上已被非目录项（类型 {:?}）占用，已拒绝 Hard Reset 覆盖",
                                        String::from_utf8_lossy(&raw_path),
                                        kind
                                    ),
                                    Some(op_id.clone()),
                                    Some(base_s),
                                    Some(base_i),
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "hard_reset_target_new_path_occupied",
                                    "path": String::from_utf8_lossy(&raw_path),
                                })));
                            }
                        }
                    }
                }
            }

            // 缺失祖先按路径深度从浅到深排序，确保临写前复核先捕获浅层文件碰撞而绝不触发深层 ENOTDIR
            missing_ancestors.sort_by(|(a, _), (b, _)| {
                let da = a.iter().filter(|&&byte| byte == b'/').count();
                let db = b.iter().filter(|&&byte| byte == b'/').count();
                da.cmp(&db).then_with(|| a.cmp(b))
            });

            Ok(Step5Outcome {
                missing_checks,
                new_gitlink_presences,
                missing_ancestor_presences: missing_ancestors,
                replaceable_tracked_dirs: rep_tracked_dirs,
                replaceable_empty_gitlink_dirs: rep_empty_gitlink_dirs,
                index_dir_prefixes,
                verified_tracked_non_gitlink_paths,
                verified_tracked_identities,
                protected_nested_dirs,
            })
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("等待 Hard Reset 目标新增路径核验失败: {err}"))
        })??;

        worktree_checks.extend(step5.missing_checks);
        gitlink_presences.extend(step5.new_gitlink_presences);
        missing_ancestor_presences = step5.missing_ancestor_presences;
        replaceable_tracked_dirs = step5.replaceable_tracked_dirs;
        replaceable_empty_gitlink_dirs = step5.replaceable_empty_gitlink_dirs;
        index_dir_prefixes = step5.index_dir_prefixes;
        verified_tracked_non_gitlink_paths = step5.verified_tracked_non_gitlink_paths;
        verified_tracked_identities = step5.verified_tracked_identities;
        protected_nested_dirs = step5.protected_nested_dirs;
    }

    Ok(HardResetPreSpawnBaselines {
        worktree_checks,
        gitlink_presences,
        missing_ancestor_presences,
        replaceable_tracked_dirs,
        replaceable_empty_gitlink_dirs,
        index_dir_prefixes,
        verified_tracked_non_gitlink_paths,
        verified_tracked_identities,
        protected_nested_dirs,
    })
}

/// 在紧邻 `git reset --hard` spawn 前零 await 同步复核全部工作区文件指纹、缺失祖先、可替换纯 tracked 目录、空 gitlink 目录与子模块边界（W3A-R2-P0-04 / W3A-R2-P0-09 / W3A-R3-P0-05 / W3A-R3-P1-16）
pub(super) fn verify_hard_reset_baselines_before_spawn_sync(
    ctx: &WriteContext,
    baselines: &HardResetPreSpawnBaselines,
) -> Result<(), AppError> {
    // 1. 先按从浅到深复核原本 Missing 的祖先路径，防 spawn 前祖先被新建为文件导致后续深层路径报 ENOTDIR
    super::wave3a_support::verify_frozen_path_presences_sync(
        &ctx.worktree_root,
        &baselines.missing_ancestor_presences,
        &ctx.operation_id,
        ctx.base_state_version,
        ctx.base_index_version,
        "Hard Reset（目标新增路径祖先）",
    )?;

    // 2. 复核全部已跟踪工作区文件与目标新增文件指纹
    for item in &baselines.worktree_checks {
        let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
            &ctx.worktree_root,
            &item.rel_path,
            ctx.cancel.as_ref(),
        )?;
        if !reader::is_worktree_fingerprint_verifiable(&live_fp, item.allow_missing)
            || live_fp != item.expected_fp
        {
            return Err(AppError::stale_state(
                format!(
                    "启动 Hard Reset 紧邻前检测到工作区路径 '{}' 状态变化或不可验证，已中止覆盖",
                    item.rel_path.display()
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "hard_reset_worktree_changed_before_spawn",
                "path": item.rel_path.display().to_string(),
            })));
        }
    }

    // 3. 复核全部保留与新增 gitlink 边界存在性
    super::wave3a_support::verify_frozen_path_presences_sync(
        &ctx.worktree_root,
        &baselines.gitlink_presences,
        &ctx.operation_id,
        ctx.base_state_version,
        ctx.base_index_version,
        "Hard Reset（子模块边界）",
    )?;

    // 4. 复核拟放行的新增 gitlink 空目录仍为同物理身份的空目录
    for (raw_path, expected_identity) in &baselines.replaceable_empty_gitlink_dirs {
        let display_p = String::from_utf8_lossy(raw_path);
        let live = probe_frozen_path_presence_sync(&ctx.worktree_root, raw_path)?;
        let identity_ok = matches!(
            live,
            FrozenPathPresence::Present {
                kind: DiskEntryKind::Dir,
                identity,
            } if identity == *expected_identity
        );
        let full_dir = git_rel_bytes_to_worktree_path(&ctx.worktree_root, raw_path).map_err(
            |reason| {
                AppError::stale_state(
                    format!("启动 Hard Reset 前解析空子模块目录 '{display_p}' 失败：{reason}"),
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                )
            },
        )?;
        let still_empty = matches!(is_empty_dir_sync(&full_dir), Ok(true));
        if !identity_ok || !still_empty {
            return Err(AppError::stale_state(
                format!(
                    "启动 Hard Reset 紧邻前检测到新增子模块目录 '{display_p}' 已不再是原空目录，已中止覆盖"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "hard_reset_worktree_changed_before_spawn",
                "path": display_p,
            })));
        }
    }

    // 5. 零 await 再次递归复核所有允许替换的纯 tracked 目录，严防 spawn 前混入未跟踪/忽略/硬链接节点
    for (raw_path, expected_identity) in &baselines.replaceable_tracked_dirs {
        let display_p = String::from_utf8_lossy(raw_path);
        let live = probe_frozen_path_presence_sync(&ctx.worktree_root, raw_path)?;
        let identity_ok = matches!(
            live,
            FrozenPathPresence::Present {
                kind: DiskEntryKind::Dir,
                identity,
            } if identity == *expected_identity
        );
        if !identity_ok {
            return Err(AppError::stale_state(
                format!(
                    "启动 Hard Reset 紧邻前检测到待替换已跟踪目录 '{display_p}' 物理身份发生变化，已中止覆盖"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "hard_reset_worktree_changed_before_spawn",
                "path": display_p,
            })));
        }
        if let Err(detail) = verify_replaceable_tracked_dir_sync(
            &ctx.worktree_root,
            raw_path,
            &baselines.index_dir_prefixes,
            &baselines.verified_tracked_non_gitlink_paths,
            &baselines.verified_tracked_identities,
            &baselines.protected_nested_dirs,
        ) {
            return Err(AppError::stale_state(
                format!(
                    "启动 Hard Reset 紧邻前检测到待替换已跟踪目录 '{display_p}' 内容不再纯净（{detail}），已中止覆盖"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "hard_reset_worktree_changed_before_spawn",
                "path": display_p,
                "detail": detail,
            })));
        }
    }

    Ok(())
}
