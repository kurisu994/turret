//! 文件 Discard 队列内权威 Index、工作区可见状态、ITA 与忽略文件视图采集（P0-02 / P1-04）

use super::stage_state::insert_parent_dir_prefixes;
use super::write_errors::classify_git_write_error;
use super::write_support::{
    build_readonly_aux_git_command, build_readonly_aux_git_command_for_paths,
};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{
    parse_ls_files_stage_debug_z, IndexDebugEntry, Sha256, CE_SEMANTIC_FLAGS_MASK,
};
use crate::ipc::AppError;
use crate::platform::{self, FileIdentity, PlatformTarget};
use crate::repo_manager::WriteContext;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;
use std::sync::OnceLock;

/// 按目标平台规范化仓库相对路径分隔符：
/// Windows 将反斜杠 `\` 视为路径分隔符归一化为 `/`；POSIX 保留 `\` 为合法普通文件名字符（P1-N03）
pub(super) fn normalize_repo_path_separators_for_target(
    target: PlatformTarget,
    raw: &[u8],
) -> Vec<u8> {
    if target == PlatformTarget::Windows {
        raw.iter()
            .map(|&b| if b == b'\\' { b'/' } else { b })
            .collect()
    } else {
        raw.to_vec()
    }
}

/// 按目标平台生成大小写折叠键（Windows 先把 `\` 规范为 `/` 再折叠大小写，POSIX 保留字面 `\`；P1-04 / P1-N03）
pub(super) fn fold_path_case_key_for_target(target: PlatformTarget, raw: &[u8]) -> Vec<u8> {
    let sep_norm = normalize_repo_path_separators_for_target(target, raw);
    match std::str::from_utf8(&sep_norm) {
        Ok(s) => s.to_lowercase().into_bytes(),
        Err(_) => sep_norm.iter().map(u8::to_ascii_lowercase).collect(),
    }
}

/// 大小写折叠键（供大小写不敏感卷拦截路径别名绕过已跟踪文件/目录保护，P1-04 / P1-N03）
pub(super) fn fold_path_case_key(raw: &[u8]) -> Vec<u8> {
    fold_path_case_key_for_target(platform::current_platform(), raw)
}

/// 统一可复用的已跟踪文件与目录底层物理节点身份集合（全量覆盖，不设 16,384 截断，供单文件与目录成员碰撞检查共用，P1-R4-05）
#[derive(Debug, Default)]
pub(super) struct TrackedPhysicalIdentityIndex {
    pub(super) file_identities: HashMap<FileIdentity, Vec<u8>>,
    pub(super) dir_identities: HashMap<FileIdentity, Vec<u8>>,
}

/// 权威 Index + 实时 Status + 被忽略集合综合视图
#[derive(Debug, Default)]
pub(super) struct DiscardAuthoritativeView {
    /// stage == 0 条目：原始字节路径 -> (文件模式, blob OID)
    pub(super) stage0_entries: HashMap<Vec<u8>, (u32, String)>,
    /// stage != 0 冲突条目路径集合
    pub(super) unmerged_paths: HashSet<Vec<u8>>,
    /// Index 中全部祖先目录前缀（不含尾部 `/`）
    pub(super) dir_prefixes: HashSet<Vec<u8>>,
    /// 大小写折叠 -> 原始已跟踪路径（用于大小写不敏感卷识别路径别名）
    pub(super) folded_stage0: HashMap<Vec<u8>, Vec<u8>>,
    pub(super) folded_unmerged: HashMap<Vec<u8>, Vec<u8>>,
    pub(super) folded_dir_prefixes: HashMap<Vec<u8>, Vec<u8>>,
    /// `git add -N`（intent-to-add）占位条目路径集合（直接来自 Index `CE_INTENT_TO_ADD` 标志 + 兜底检测，P0-02）
    pub(super) intent_to_add_paths: HashSet<Vec<u8>>,
    /// 带有 `assume-unchanged`（`CE_VALID`）或 `skip-worktree`（`CE_SKIP_WORKTREE`）标志的 Index 条目路径集合（P0-02）
    pub(super) assume_unchanged_or_skip_worktree_paths: HashSet<Vec<u8>>,
    /// 仅覆盖 Index 语义内容（路径、stage、mode、blob OID、语义 flags）的确定性摘要，忽略 stat 缓存刷新（P1-R3-02）
    pub(super) index_semantic_digest: String,
    /// 实时可见未跟踪文件路径集合（`git status --porcelain=v1 -z -uall` 中的 `??`，P1-04）
    pub(super) visible_untracked_files: HashSet<Vec<u8>>,
    /// 实时可见工作区已修改的已跟踪路径集合（`porcelain Y != ' '` 且非 `??`/`!!`）
    pub(super) worktree_changed_tracked: HashSet<Vec<u8>>,
    /// 实时被 `.gitignore` 等规则忽略的路径集合（P1-04）
    pub(super) ignored_paths: HashSet<Vec<u8>>,
    /// 惰性构建的全量已跟踪物理节点身份索引（避免重复全量 stat 且绝不因 16,384 上限跳过候选；
    /// 遇权限错误或非 NotFound/NotADirectory 的 I/O 错误时安全记录错误并阻断操作，P1-R4-05 / P1-R5-04）
    physical_identity_index: OnceLock<Result<TrackedPhysicalIdentityIndex, String>>,
}

impl DiscardAuthoritativeView {
    /// 构建全量已跟踪物理节点身份索引的统一生产核心（支持测试在任意平台注入 `PermissionDenied` 等真实 I/O 失败，P1-R5-04 / P2-R6-01）
    pub(super) fn build_tracked_physical_identities_with<F>(
        &self,
        canonical_worktree_root: &Path,
        mut query_identity: F,
    ) -> Result<TrackedPhysicalIdentityIndex, String>
    where
        F: FnMut(&Path) -> std::io::Result<FileIdentity>,
    {
        let mut file_identities = HashMap::with_capacity(
            self.stage0_entries.len()
                + self.unmerged_paths.len()
                + self.intent_to_add_paths.len(),
        );
        for candidate_raw in self
            .stage0_entries
            .keys()
            .chain(self.unmerged_paths.iter())
            .chain(self.intent_to_add_paths.iter())
        {
            let disp = String::from_utf8_lossy(candidate_raw);
            let tracked_rel = platform::path_buf_from_raw_bytes(candidate_raw).map_err(|err| {
                format!(
                    "无法解码已跟踪路径 '{disp}' 以检查物理节点碰撞（已拒绝操作）: {err}"
                )
            })?;
            let tracked_full = canonical_worktree_root.join(tracked_rel);
            match query_identity(&tracked_full) {
                Ok(tracked_id) => {
                    file_identities
                        .entry(tracked_id)
                        .or_insert_with(|| candidate_raw.clone());
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(err) => {
                    return Err(format!(
                        "读取已跟踪文件 '{disp}' 的底层物理节点身份失败（无法排除未跟踪目录或文件内存在指向该已跟踪文件的硬链接，已安全阻断操作）: {err}"
                    ));
                }
            }
        }

        let mut dir_identities = HashMap::with_capacity(self.dir_prefixes.len());
        for tracked_dir in &self.dir_prefixes {
            let disp = String::from_utf8_lossy(tracked_dir);
            let tracked_rel = platform::path_buf_from_raw_bytes(tracked_dir).map_err(|err| {
                format!(
                    "无法解码已跟踪目录 '{disp}' 以检查物理节点碰撞（已拒绝操作）: {err}"
                )
            })?;
            let tracked_full = canonical_worktree_root.join(tracked_rel);
            match query_identity(&tracked_full) {
                Ok(tracked_id) => {
                    dir_identities
                        .entry(tracked_id)
                        .or_insert_with(|| tracked_dir.clone());
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(err) => {
                    return Err(format!(
                        "读取已跟踪目录 '{disp}' 的底层物理节点身份失败（无法排除目录别名/物理节点碰撞，已安全阻断操作）: {err}"
                    ));
                }
            }
        }

        Ok(TrackedPhysicalIdentityIndex {
            file_identities,
            dir_identities,
        })
    }

    /// 获取（并在首次调用时全量构建）本视图内全部已跟踪/冲突/ITA 文件与目录的底层物理节点身份集合（无 16,384 截断，P1-R4-05 / P1-R5-04）：
    /// - 严格区分“确定不存在（`NotFound` / `NotADirectory`）”与“无法读取（如 `PermissionDenied` 或其他 I/O 错误）”；
    /// - 一旦存在任何无法读取的已跟踪节点，立即 fail-closed 返回错误阻断，绝不把不完整身份集合当作无碰撞放行。
    pub(super) fn tracked_physical_identities(
        &self,
        canonical_worktree_root: &Path,
    ) -> Result<&TrackedPhysicalIdentityIndex, AppError> {
        let cached = self.physical_identity_index.get_or_init(|| {
            self.build_tracked_physical_identities_with(
                canonical_worktree_root,
                platform::symlink_file_identity,
            )
        });
        cached.as_ref().map_err(|msg| AppError::io_error(msg.clone()))
    }
    /// 检查指定目录前缀下是否存在任意被忽略文件（严格按路径段前缀匹配，并兼容目标平台分隔符与大小写不敏感卷）
    pub(super) fn has_ignored_under_dir(&self, dir_raw: &[u8], case_sensitive: bool) -> bool {
        let target = platform::current_platform();
        let dir_norm = normalize_repo_path_separators_for_target(target, dir_raw);
        let dir_folded = if case_sensitive {
            Vec::new()
        } else {
            fold_path_case_key_for_target(target, dir_raw)
        };
        for ign in &self.ignored_paths {
            let ign_norm = normalize_repo_path_separators_for_target(target, ign);
            if is_same_or_descendant(&dir_norm, &ign_norm, false) {
                return true;
            }
            if !case_sensitive {
                let ign_folded = fold_path_case_key_for_target(target, ign);
                if is_same_or_descendant(&dir_folded, &ign_folded, false) {
                    return true;
                }
            }
        }
        false
    }

    /// 检查给定路径本身是否被 Git 忽略
    pub(super) fn is_path_ignored(&self, raw: &[u8], case_sensitive: bool) -> bool {
        let target = platform::current_platform();
        let norm = normalize_repo_path_separators_for_target(target, raw);
        if self.ignored_paths.contains(raw) || self.ignored_paths.contains(&norm) {
            return true;
        }
        if !case_sensitive {
            let folded = fold_path_case_key_for_target(target, raw);
            return self
                .ignored_paths
                .iter()
                .any(|p| fold_path_case_key_for_target(target, p) == folded);
        }
        false
    }
}

pub(super) fn is_same_or_descendant(prefix: &[u8], candidate: &[u8], strict: bool) -> bool {
    if candidate == prefix {
        return !strict;
    }
    candidate.len() > prefix.len()
        && candidate.get(prefix.len()) == Some(&b'/')
        && &candidate[..prefix.len()] == prefix
}

/// 计算 Index 语义摘要：仅覆盖条目路径、stage、mode、blob OID 与语义标志位（忽略 stat 缓存等非语义变化，P1-R3-02）
fn compute_index_semantic_digest(entries: &[IndexDebugEntry]) -> String {
    let mut ordered: Vec<&IndexDebugEntry> = entries.iter().collect();
    ordered.sort_by(|a, b| {
        a.raw_path
            .cmp(&b.raw_path)
            .then_with(|| a.stage.cmp(&b.stage))
            .then_with(|| a.mode.cmp(&b.mode))
            .then_with(|| a.blob_oid.cmp(&b.blob_oid))
            .then_with(|| {
                (a.flags & CE_SEMANTIC_FLAGS_MASK).cmp(&(b.flags & CE_SEMANTIC_FLAGS_MASK))
            })
    });
    let mut hasher = Sha256::new();
    hasher.update(b"turret-index-semantic-v1\0");
    hasher.update(&(ordered.len() as u64).to_be_bytes());
    for entry in ordered {
        hasher.update(&(entry.raw_path.len() as u64).to_be_bytes());
        hasher.update(&entry.raw_path);
        hasher.update(&[entry.stage]);
        hasher.update(&entry.mode.to_be_bytes());
        hasher.update(&(entry.flags & CE_SEMANTIC_FLAGS_MASK).to_be_bytes());
        hasher.update(entry.blob_oid.as_bytes());
        hasher.update(b"\0");
    }
    hasher.finalize_hex()
}

fn populate_index_debug_entries(
    stdout: &[u8],
    view: &mut DiscardAuthoritativeView,
) -> Result<(), AppError> {
    let entries = parse_ls_files_stage_debug_z(stdout)?;
    view.index_semantic_digest = compute_index_semantic_digest(&entries);

    for entry in entries {
        let mut prefixes = HashSet::new();
        insert_parent_dir_prefixes(&entry.raw_path, &mut prefixes);
        for p in prefixes {
            let folded = fold_path_case_key(&p);
            view.folded_dir_prefixes
                .entry(folded)
                .or_insert_with(|| p.clone());
            view.dir_prefixes.insert(p);
        }

        if entry.is_intent_to_add() {
            view.intent_to_add_paths.insert(entry.raw_path.clone());
        }
        if entry.has_assume_unchanged_or_skip_worktree() {
            view.assume_unchanged_or_skip_worktree_paths
                .insert(entry.raw_path.clone());
        }

        if entry.stage == 0 {
            let folded = fold_path_case_key(&entry.raw_path);
            view.folded_stage0
                .entry(folded)
                .or_insert_with(|| entry.raw_path.clone());
            view.stage0_entries
                .insert(entry.raw_path, (entry.mode, entry.blob_oid));
        } else {
            let folded = fold_path_case_key(&entry.raw_path);
            view.folded_unmerged
                .entry(folded)
                .or_insert_with(|| entry.raw_path.clone());
            view.unmerged_paths.insert(entry.raw_path);
        }
    }
    Ok(())
}

fn parse_status_porcelain_for_discard(
    stdout: &[u8],
    view: &mut DiscardAuthoritativeView,
) -> Result<(), AppError> {
    let mut records = stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.is_empty() {
            continue;
        }
        if rec.len() < 4 || rec[2] != b' ' {
            return Err(AppError::git_error(
                "解析 git status --porcelain=v1 -z -uall 输出失败",
                None,
                None,
                None,
                None,
                None,
            ));
        }
        let x = rec[0];
        let y = rec[1];
        let raw_path = &rec[3..];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = records.next();
        }
        if x == b'!' && y == b'!' {
            continue;
        }
        if x == b'?' && y == b'?' {
            view.visible_untracked_files.insert(raw_path.to_vec());
            continue;
        }
        if y == b'A' {
            // `git add -N`（intent-to-add）：porcelain 工作区列为 'A'
            view.intent_to_add_paths.insert(raw_path.to_vec());
        }
        if y != b' ' {
            view.worktree_changed_tracked.insert(raw_path.to_vec());
        }
    }
    Ok(())
}

fn parse_diff_files_ita_raw(
    stdout: &[u8],
    view: &mut DiscardAuthoritativeView,
) -> Result<(), AppError> {
    let mut records = stdout.split(|&b| b == 0);
    while let Some(meta) = records.next() {
        if meta.is_empty() {
            continue;
        }
        let Some(rest) = meta.strip_prefix(b":") else {
            return Err(AppError::git_error(
                "解析 git diff-files --raw -z 输出失败（缺少前导冒号）",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_str = std::str::from_utf8(rest).map_err(|_| {
            AppError::git_error(
                "git diff-files --raw -z 元数据包含非 UTF-8 字节",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let mut fields = meta_str.split_ascii_whitespace();
        let (Some(src_mode), Some(_dst_mode), Some(_src_oid), Some(_dst_oid), Some(status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(AppError::git_error(
                "git diff-files --raw -z 元数据列数不足",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let Some(path1) = records.next() else {
            break;
        };
        let is_rename_or_copy = status.starts_with('R') || status.starts_with('C');
        let target_path = if is_rename_or_copy {
            records.next().unwrap_or(path1)
        } else {
            path1
        };
        if target_path.is_empty() {
            continue;
        }
        // `git add -N`（intent-to-add）在 diff-files --raw --no-renames 中表现为 src_mode=000000 且 status=A
        if src_mode == "000000" && status.starts_with('A') {
            view.intent_to_add_paths.insert(target_path.to_vec());
        }
    }
    Ok(())
}

fn parse_ignored_z_list(stdout: &[u8], view: &mut DiscardAuthoritativeView) {
    for rec in stdout.split(|&b| b == 0) {
        if !rec.is_empty() {
            view.ignored_paths.insert(rec.to_vec());
        }
    }
}

/// 纯只读采集权威 Index（含 `ce_flags` 精确 ITA 与语义摘要）、实时工作区可见状态及被忽略文件集合（P0-02 / P1-04 / P1-R3-02）
#[allow(clippy::too_many_arguments)]
pub(super) async fn read_discard_authoritative_view_readonly(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    operation_id: &str,
) -> Result<DiscardAuthoritativeView, AppError> {
    let mut view = DiscardAuthoritativeView::default();

    // 1. 权威 Index 条目 + 完整 `ce_flags`（直接检出 CE_INTENT_TO_ADD / CE_VALID / CE_SKIP_WORKTREE 并计算语义摘要）
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("--debug"),
        OsString::from("-z"),
    ];
    let ls_cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &ls_args,
        extra_envs,
    )?;
    let ls_out = runner
        .run_command(ls_cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if ls_out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "查询仓库索引状态已取消",
            None,
            None,
        ));
    }
    if !ls_out.success {
        return Err(classify_git_write_error(
            &ls_out,
            git_dir,
            operation_id,
            "git ls-files --stage --debug -z",
        ));
    }
    populate_index_debug_entries(&ls_out.stdout, &mut view)?;

    // 2. 实时工作区可见状态（显式禁用 rename 检测，防止重命名后 git add -N 被折叠为 Y=R，P0-02）
    let st_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("status.renames=false"),
        OsString::from("-c"),
        OsString::from("diff.renames=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uall"),
        OsString::from("--no-renames"),
    ];
    let st_cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &st_args,
        extra_envs,
    )?;
    let st_out = runner
        .run_command(st_cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if st_out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "查询仓库工作区状态已取消",
            None,
            None,
        ));
    }
    if !st_out.success {
        return Err(classify_git_write_error(
            &st_out,
            git_dir,
            operation_id,
            "git status --porcelain=v1 -z -uall --no-renames",
        ));
    }
    parse_status_porcelain_for_discard(&st_out.stdout, &mut view)?;

    // 2b. 辅助交叉校验 diff-files --raw -z --no-renames（与 CE_INTENT_TO_ADD 标志取并集）
    let df_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("diff.renames=false"),
        OsString::from("diff-files"),
        OsString::from("--raw"),
        OsString::from("-z"),
        OsString::from("--no-renames"),
    ];
    let df_cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &df_args,
        extra_envs,
    )?;
    let df_out = runner
        .run_command(df_cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if df_out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "检测仓库意图新增状态已取消",
            None,
            None,
        ));
    }
    if !df_out.success {
        return Err(classify_git_write_error(
            &df_out,
            git_dir,
            operation_id,
            "git diff-files --raw -z --no-renames",
        ));
    }
    parse_diff_files_ita_raw(&df_out.stdout, &mut view)?;

    // 3. 实时被忽略的未跟踪文件清单（用于阻止整目录移动夹带被忽略文件及回收 .gitignore 后复核）
    let ign_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--others"),
        OsString::from("--ignored"),
        OsString::from("--exclude-standard"),
        OsString::from("-z"),
    ];
    let ign_cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &ign_args,
        extra_envs,
    )?;
    let ign_out = runner
        .run_command(ign_cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if ign_out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "查询仓库忽略文件清单已取消",
            None,
            None,
        ));
    }
    if !ign_out.success {
        return Err(classify_git_write_error(
            &ign_out,
            git_dir,
            operation_id,
            "git ls-files --others --ignored",
        ));
    }
    parse_ignored_z_list(&ign_out.stdout, &mut view);

    Ok(view)
}

/// 在写队列内采集权威 Index、实时工作区可见状态（含 ITA 与可见未跟踪清单）及被忽略文件集合
pub(super) async fn read_discard_authoritative_view(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<DiscardAuthoritativeView, AppError> {
    read_discard_authoritative_view_readonly(
        runner,
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
        extra_envs,
        ctx.cancel.as_ref(),
        &ctx.operation_id,
    )
    .await
}

/// 纯只读核验已跟踪条目对应的 Index blob 对象真实存在且可恢复（供预览与写队列共用，P0-02）
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_index_blob_recoverable_readonly(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    extra_envs: &[(OsString, OsString)],
    blob_oid: &str,
    display_label: &str,
    cancel: Option<&CancellationToken>,
    operation_id: &str,
) -> Result<(), AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("cat-file"),
        OsString::from("-e"),
        OsString::from(format!("{blob_oid}^{{blob}}")),
    ];
    let cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &args,
        extra_envs,
    )?;
    let output = runner
        .run_command(cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "核验索引对象可恢复性已取消",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::invalid_input(format!(
            "文件 '{display_label}' 对应的 Index blob 对象（{blob_oid}）在本地不可用或尚未物化（已禁止隐式懒加载下载），恢复来源不可用，已拒绝执行 Discard"
        )));
    }
    Ok(())
}

/// 校验已跟踪条目对应的 Index blob 对象真实存在且可恢复，绝不执行不可恢复的覆盖（P0-02）
pub(super) async fn verify_index_blob_recoverable(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
    blob_oid: &str,
    display_label: &str,
) -> Result<(), AppError> {
    verify_index_blob_recoverable_readonly(
        runner,
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
        extra_envs,
        blob_oid,
        display_label,
        ctx.cancel.as_ref(),
        &ctx.operation_id,
    )
    .await
}

/// 实时只读 HEAD 签名（供 P0-N02 恢复前复核 HEAD 未发生外部切换或推进）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HeadSignature {
    pub(super) symbolic_ref: Option<String>,
    pub(super) oid: Option<String>,
}

/// 通过只读 Git 子进程探测当前 HEAD 符号引用与解析 OID（兼容 files / reftable / unborn / detached HEAD）
pub(super) async fn probe_head_signature_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<HeadSignature, AppError> {
    let sym_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("symbolic-ref"),
        OsString::from("--quiet"),
        OsString::from("HEAD"),
    ];
    let sym_cmd = build_readonly_aux_git_command(runner, ctx, &sym_args, extra_envs)?;
    let sym_out = runner
        .run_command(sym_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if sym_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "核验仓库 HEAD 状态已取消",
            None,
            None,
        ));
    }
    let symbolic_ref = if sym_out.success {
        let s = String::from_utf8_lossy(&sym_out.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else if sym_out.status_code == Some(1) {
        None
    } else {
        return Err(classify_git_write_error(
            &sym_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git symbolic-ref --quiet HEAD",
        ));
    };

    let oid_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("--quiet"),
        OsString::from("HEAD^{commit}"),
    ];
    let oid_cmd = build_readonly_aux_git_command(runner, ctx, &oid_args, extra_envs)?;
    let oid_out = runner
        .run_command(oid_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if oid_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "核验仓库 HEAD 提交哈希已取消",
            None,
            None,
        ));
    }
    let oid = if oid_out.success {
        let s = String::from_utf8_lossy(&oid_out.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else if oid_out.status_code == Some(1) {
        // unborn HEAD 尚无提交
        None
    } else {
        return Err(classify_git_write_error(
            &oid_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git rev-parse --verify --quiet HEAD^{commit}",
        ));
    };

    Ok(HeadSignature { symbolic_ref, oid })
}
