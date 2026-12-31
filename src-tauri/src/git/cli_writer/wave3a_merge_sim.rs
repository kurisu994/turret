//! Wave 3A 隔离对象库合并预演共享支撑（W3A-R5-P0-01 / W3A-R5-P0-02 / W3A-R5-P1-01）：
//! - **最低 Git 版本声明（正式产品基线，闭合 W3A-R5-P1-01）**：Turret 正式要求系统 Git 版本 **>= 2.40**
//!   （见 `MIN_SUPPORTED_GIT_VERSION` / `MIN_SUPPORTED_GIT_VERSION_MAJOR_MINOR`），依据为
//!   `git merge-tree --write-tree --merge-base=<commit>` 自 Git 2.40 起可用，且在 Git 2.40–2.44 上要求
//!   `--merge-base` 与两侧参数均解析为提交对象；
//! - `create_isolated_sim_commit_from_tree_readonly`：在隔离 ODB 内为任意树 OID 构造临时提交对象，
//!   使 `git merge-tree --write-tree --merge-base=...` 在 Git 2.40–2.44 及 2.45+ 全版本上两侧与基准均为合法提交；
//! - `project_conflict_derived_paths_readonly`：将隔离 `merge-tree` 产出的 `unique_path` 冲突派生路径
//!   （`~<sim_side>[_<N>]`）按真实 Git 合并侧名称（Stash 的 `Updated upstream` / `Stashed changes`，
//!   Revert / Revert Continue 的 `HEAD` / `parent of <short> (<subject>)`）及实际占位递增后缀
//!   （`~<label>`、`~<label>_0`、`~<label>_1`...）精准投影并构建派生路径族匹配规则；
//! - 任何侧标签重建、树枚举、歧义归属或槽位探测失败一律 fail-closed 报错拒绝写入。

use super::stage_state::insert_parent_dir_prefixes;
use super::wave3a_support::{build_isolated_odb_aux_git_command, is_valid_hex_oid};
use super::wave3a_worktree_guard::ProtectedWorktreePaths;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::sanitize_diagnostic;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::path::Path;

/// Turret 正式最低支持的系统 Git 版本（依据 `git merge-tree --write-tree --merge-base=<commit>`
/// 隔离预演依赖，闭合 W3A-R5-P1-01）
#[allow(dead_code)]
pub(crate) const MIN_SUPPORTED_GIT_VERSION: &str = "2.40.0";

/// Turret 正式最低支持的系统 Git 主次版本号 `(major, minor)`（Git >= 2.40）
#[allow(dead_code)]
pub(crate) const MIN_SUPPORTED_GIT_VERSION_MAJOR_MINOR: (u32, u32) = (2, 40);

/// 冲突派生路径递增后缀探测上限（超过上限保守拒写）
const MAX_UNIQUE_PATH_PROBE: usize = 4_096;

/// 隔离合并辅助只读步骤的内部失败分类（由各调用方映射为对应域错误）
#[derive(Debug)]
pub(super) enum SimAuxFailure {
    Cancelled,
    Failed(String),
}

/// 冲突派生路径所属的合并侧
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum MergeConflictSide {
    Side1,
    Side2,
}

/// 真实 Git 合并侧名称规格（用于将模拟 `unique_path` 投影为真实写入落点）
#[derive(Debug, Clone)]
pub(super) struct RealMergeSideLabel {
    /// 按 Git `merge-ort.c:unique_path` 规则（`/` -> `_`）清洗后的侧标签字节
    pub(super) sanitized_bytes: Vec<u8>,
    /// Revert 第二侧专用：记录 `(完整提交 OID 小写, 清洗后的首行主题字节)`，
    /// 用于在多提交 Continue 期间 `core.abbrev` 自动变长时覆盖任意合法短哈希前缀变体
    pub(super) revert_parent_match: Option<(String, Vec<u8>)>,
}

impl RealMergeSideLabel {
    /// 构造固定字面量合并侧标签（如 `Updated upstream`、`Stashed changes`、`HEAD`）
    pub(super) fn literal(label: &str) -> Self {
        Self {
            sanitized_bytes: sanitize_merge_ort_branch_label(label.as_bytes()),
            revert_parent_match: None,
        }
    }
}

/// 单条冲突派生路径族规则（用于核查受保护工作区中是否命中任意递增后缀落点）
#[derive(Debug, Clone)]
pub(super) struct DerivedConflictFamily {
    pub(super) base_path: Vec<u8>,
    pub(super) real_label: RealMergeSideLabel,
}

/// 隔离 `merge-tree` 冲突派生路径投影结果
#[derive(Debug, Default)]
pub(super) struct ProjectedDerivedPaths {
    /// 模拟 `unique_path` 原始字节 -> 真实预测落点原始字节（1 对 1 映射）
    pub(super) sim_to_real: HashMap<Vec<u8>, Vec<u8>>,
    /// 涉及的冲突派生路径族（供受保护未跟踪/忽略集合按递增后缀族检查）
    pub(super) derived_families: Vec<DerivedConflictFamily>,
}

/// 按 Git `merge-ort.c:unique_path` 规则清洗合并侧名称：仅将 `/` 替换为 `_`
pub(super) fn sanitize_merge_ort_branch_label(raw: &[u8]) -> Vec<u8> {
    raw.iter()
        .map(|&b| if b == b'/' { b'_' } else { b })
        .collect()
}

/// 按 Git `commit.c:find_commit_subject` 与 `ctype.c`（`GIT_SPACE` 仅包含 `' '`、`'\t'`、`'\r'`、`'\n'`，
/// 不含 `0x0b` `\v` 与 `0x0c` `\f`）语义从提交正文原始字节提取首行主题：
/// 跳过前导纯 Git 空白行，返回首个非空白行中 `\n` 之前的全部原始字节（保留尾部空格与 `\r`）
pub(super) fn extract_git_commit_subject_bytes(raw_message: &[u8]) -> &[u8] {
    let mut offset = 0usize;
    while offset < raw_message.len() {
        let rest = &raw_message[offset..];
        let line_end = rest
            .iter()
            .position(|&b| b == b'\n')
            .unwrap_or(rest.len());
        let line = &rest[..line_end];
        let is_blank = line.iter().all(|&b| matches!(b, b' ' | b'\t' | b'\r'));
        if !is_blank {
            return line;
        }
        offset += line_end;
        if offset < raw_message.len() && raw_message[offset] == b'\n' {
            offset += 1;
        }
    }
    b""
}

/// 在隔离临时对象库内为指定树对象构造临时提交对象（绝不写入真实 `.git/objects` 或引用），
/// 确保 `git merge-tree --write-tree --merge-base=...` 在 Git 2.44 及更早版本上可正常解析为提交（W3A-R5-P1-01）
pub(super) async fn create_isolated_sim_commit_from_tree_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    tree_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, SimAuxFailure> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("commit.gpgSign=false"),
        OsString::from("commit-tree"),
        OsString::from(tree_oid),
        OsString::from("-m"),
        OsString::from("turret-merge-sim"),
    ];
    let mut cmd = build_isolated_odb_aux_git_command(runner, ctx, temp_odb_dir, &args, extra_envs)
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    cmd.env("GIT_AUTHOR_NAME", "Turret Simulation");
    cmd.env("GIT_AUTHOR_EMAIL", "turret-sim@local");
    cmd.env("GIT_AUTHOR_DATE", "1700000000 +0000");
    cmd.env("GIT_COMMITTER_NAME", "Turret Simulation");
    cmd.env("GIT_COMMITTER_EMAIL", "turret-sim@local");
    cmd.env("GIT_COMMITTER_DATE", "1700000000 +0000");

    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    if out.cancelled {
        return Err(SimAuxFailure::Cancelled);
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Err(SimAuxFailure::Failed(format!(
            "git commit-tree 构造隔离模拟提交失败：{}",
            sanitize_diagnostic(out.stderr_lossy().trim())
        )));
    }
    let commit_oid = out.stdout_lossy().trim().to_ascii_lowercase();
    if !is_valid_hex_oid(&commit_oid) {
        return Err(SimAuxFailure::Failed(
            "git commit-tree 未输出合法的隔离模拟提交 OID".to_string(),
        ));
    }
    Ok(commit_oid)
}

/// 纯只读重建 Git Sequencer 执行 Revert 时的第二侧标签 `parent of <short_oid> (<subject>)`（W3A-R5-P0-02）
pub(super) async fn build_revert_parent_side_label_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    target_commit_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<RealMergeSideLabel, SimAuxFailure> {
    // 1. 按当前仓库有效 `core.abbrev` 与对象库唯一性读取真实短哈希（对齐 `repo_find_unique_abbrev(..., DEFAULT_ABBREV)`）
    let short_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--short"),
        OsString::from(target_commit_oid_lower),
    ];
    let short_cmd = build_readonly_aux_git_command(runner, ctx, &short_args, extra_envs)
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    let short_out = runner
        .run_command(short_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    if short_out.cancelled {
        return Err(SimAuxFailure::Cancelled);
    }
    if short_out.timed_out || short_out.stream_drain_timed_out || !short_out.success {
        return Err(SimAuxFailure::Failed(format!(
            "读取 Revert 目标提交短哈希失败：{}",
            sanitize_diagnostic(short_out.stderr_lossy().trim())
        )));
    }
    let short_oid = short_out.stdout_lossy().trim().to_ascii_lowercase();
    if short_oid.len() < 4
        || !short_oid.bytes().all(|b| b.is_ascii_hexdigit())
        || !target_commit_oid_lower.starts_with(&short_oid)
    {
        return Err(SimAuxFailure::Failed(format!(
            "无法可靠解析目标提交 {target_commit_oid_lower} 的有效短哈希前缀"
        )));
    }

    // 2. 读取仓库 `i18n.commitEncoding`（对齐 `get_commit_output_encoding()`，避免受 `i18n.logOutputEncoding` 干扰）
    let enc_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--get"),
        OsString::from("i18n.commitEncoding"),
    ];
    let enc_cmd = build_readonly_aux_git_command(runner, ctx, &enc_args, extra_envs)
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    let enc_out = runner
        .run_command(enc_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    if enc_out.cancelled {
        return Err(SimAuxFailure::Cancelled);
    }
    if enc_out.timed_out || enc_out.stream_drain_timed_out {
        return Err(SimAuxFailure::Failed(
            "读取 i18n.commitEncoding 配置超时".to_string(),
        ));
    }
    let commit_encoding = if enc_out.success {
        let raw_enc = enc_out.stdout_lossy().trim().to_string();
        if raw_enc.is_empty() {
            "UTF-8".to_string()
        } else if raw_enc.chars().any(char::is_control) {
            return Err(SimAuxFailure::Failed(
                "仓库 i18n.commitEncoding 配置包含非法控制字符".to_string(),
            ));
        } else {
            raw_enc
        }
    } else if enc_out.status_code == Some(1) {
        "UTF-8".to_string()
    } else {
        return Err(SimAuxFailure::Failed(format!(
            "读取 i18n.commitEncoding 配置异常：{}",
            sanitize_diagnostic(enc_out.stderr_lossy().trim())
        )));
    };

    // 3. 读取按 `commit_encoding` 转码后的完整原始提交消息（使用 `%B` 避免 `%s` 拼接多行首段导致偏差）
    let msg_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from(format!("--encoding={commit_encoding}")),
        OsString::from("--format=tformat:%B"),
        OsString::from(target_commit_oid_lower),
        OsString::from("--"),
    ];
    let msg_cmd = build_readonly_aux_git_command(runner, ctx, &msg_args, extra_envs)
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    let msg_out = runner
        .run_command(msg_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    if msg_out.cancelled {
        return Err(SimAuxFailure::Cancelled);
    }
    if msg_out.timed_out || msg_out.stream_drain_timed_out || !msg_out.success {
        return Err(SimAuxFailure::Failed(format!(
            "读取 Revert 目标提交原始消息失败：{}",
            sanitize_diagnostic(msg_out.stderr_lossy().trim())
        )));
    }
    if msg_out.stdout.contains(&0) {
        return Err(SimAuxFailure::Failed(
            "目标提交消息包含空字节，无法可靠重建冲突派生文件名".to_string(),
        ));
    }

    let subject_bytes = extract_git_commit_subject_bytes(&msg_out.stdout);
    let sanitized_subject = sanitize_merge_ort_branch_label(subject_bytes);
    let mut label = Vec::with_capacity(14 + short_oid.len() + sanitized_subject.len());
    label.extend_from_slice(b"parent of ");
    label.extend_from_slice(short_oid.as_bytes());
    label.extend_from_slice(b" (");
    label.extend_from_slice(&sanitized_subject);
    label.push(b')');

    Ok(RealMergeSideLabel {
        sanitized_bytes: label,
        revert_parent_match: Some((target_commit_oid_lower.to_string(), sanitized_subject)),
    })
}

/// 尝试从单条路径剥离 `~<side_sanitized>` 或 `~<side_sanitized>_<digits>` 后缀，返回非空原始基路径
fn strip_unique_path_suffix<'a>(path: &'a [u8], side_sanitized: &[u8]) -> Option<&'a [u8]> {
    if side_sanitized.is_empty() {
        return None;
    }
    let check_direct = |candidate: &'a [u8]| -> Option<&'a [u8]> {
        let before_side = candidate.strip_suffix(side_sanitized)?;
        let base = before_side.strip_suffix(b"~")?;
        if base.is_empty() {
            None
        } else {
            Some(base)
        }
    };

    if let Some(base) = check_direct(path) {
        return Some(base);
    }

    // 检查 `~<side_sanitized>_<digits>` 递增后缀
    let underscore_pos = path.iter().rposition(|&b| b == b'_')?;
    let suffix_digits = &path[underscore_pos + 1..];
    if suffix_digits.is_empty() || !suffix_digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    check_direct(&path[..underscore_pos])
}

/// 判定单条路径是否由隔离 `merge-tree` 的 `unique_path` 为 `Side1` 或 `Side2` 合成；歧义时返回错误
pub(super) fn parse_unique_path_origin(
    path: &[u8],
    sim_side1_sanitized: &[u8],
    sim_side2_sanitized: &[u8],
) -> Result<Option<(Vec<u8>, MergeConflictSide)>, String> {
    let m1 = strip_unique_path_suffix(path, sim_side1_sanitized);
    let m2 = strip_unique_path_suffix(path, sim_side2_sanitized);
    match (m1, m2) {
        (Some(_), Some(_)) => Err(format!(
            "无法唯一判定冲突派生路径 '{}' 所属合并侧",
            String::from_utf8_lossy(path)
        )),
        (Some(base), None) => Ok(Some((base.to_vec(), MergeConflictSide::Side1))),
        (None, Some(base)) => Ok(Some((base.to_vec(), MergeConflictSide::Side2))),
        (None, None) => Ok(None),
    }
}

/// 在隔离 ODB 中枚举指定树/提交的全部文件与目录条目并登记至 `occupied`（含父目录前缀）
async fn collect_tree_paths_into_occupied_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    tree_or_commit_oid: &str,
    skip_paths: Option<&HashSet<Vec<u8>>>,
    occupied: &mut HashSet<Vec<u8>>,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), SimAuxFailure> {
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
    let cmd = build_isolated_odb_aux_git_command(runner, ctx, temp_odb_dir, &args, extra_envs)
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| SimAuxFailure::Failed(err.message))?;
    if out.cancelled {
        return Err(SimAuxFailure::Cancelled);
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Err(SimAuxFailure::Failed(format!(
            "git ls-tree 读取合并树占位路径失败：{}",
            sanitize_diagnostic(out.stderr_lossy().trim())
        )));
    }
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let path = &rec[tab_idx + 1..];
        if path.is_empty() {
            continue;
        }
        if skip_paths.is_some_and(|s| s.contains(path)) {
            continue;
        }
        insert_parent_dir_prefixes(path, occupied);
        occupied.insert(path.to_vec());
    }
    Ok(())
}

/// 依据隔离 `merge-tree` 冲突输出与真实 Git 合并侧名称，精确投影所有 `unique_path` 冲突派生落点
/// （含 `opt->priv->paths` 占位递增后缀 `~<label>`、`~<label>_0`、`~<label>_1`...），
/// 并返回 `sim -> real` 映射表、预测落点集合与派生路径族列表（W3A-R5-P0-01 / W3A-R5-P0-02）。
#[allow(clippy::too_many_arguments)]
pub(super) async fn project_conflict_derived_paths_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    merge_had_conflict: bool,
    base_oid: &str,
    side1_oid: &str,
    side2_oid: &str,
    result_tree_oid: &str,
    sim_side1_arg: &str,
    sim_side2_arg: &str,
    conflict_paths: &[Vec<u8>],
    diff_paths: &[Vec<u8>],
    real_side1_label: RealMergeSideLabel,
    real_side2_label_override: Option<RealMergeSideLabel>,
    revert_side2_commit_oid: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<ProjectedDerivedPaths, SimAuxFailure> {
    if !merge_had_conflict {
        return Ok(ProjectedDerivedPaths::default());
    }

    let sim_side1_sanitized = sanitize_merge_ort_branch_label(sim_side1_arg.as_bytes());
    let sim_side2_sanitized = sanitize_merge_ort_branch_label(sim_side2_arg.as_bytes());

    let mut unique_seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    for p in conflict_paths.iter().chain(diff_paths.iter()) {
        if !p.is_empty() {
            unique_seen.insert(p.clone());
        }
    }

    // 按 `(base_path, side)` 归类模拟 `unique_path` 条目（保持确定性顺序）
    let mut grouped: BTreeMap<(Vec<u8>, MergeConflictSide), Vec<Vec<u8>>> = BTreeMap::new();
    let mut simulated_unique_paths: HashSet<Vec<u8>> = HashSet::new();
    let mut needs_side2_label = false;

    for p in &unique_seen {
        if let Some((base_path, side)) =
            parse_unique_path_origin(p, &sim_side1_sanitized, &sim_side2_sanitized)
                .map_err(SimAuxFailure::Failed)?
        {
            if side == MergeConflictSide::Side2 {
                needs_side2_label = true;
            }
            simulated_unique_paths.insert(p.clone());
            grouped
                .entry((base_path, side))
                .or_default()
                .push(p.clone());
        }
    }

    if grouped.is_empty() {
        return Ok(ProjectedDerivedPaths::default());
    }

    let real_side2_label = if needs_side2_label {
        if let Some(label) = real_side2_label_override {
            Some(label)
        } else if let Some(target_commit) = revert_side2_commit_oid {
            Some(
                build_revert_parent_side_label_readonly(runner, ctx, target_commit, extra_envs)
                    .await?,
            )
        } else {
            return Err(SimAuxFailure::Failed(
                "缺少第二合并侧真实名称，无法可靠确定冲突派生写入落点".to_string(),
            ));
        }
    } else {
        real_side2_label_override
    };

    // 仅在存在需重映射（`sim_label != real_label`）的派生项时才扫描三棵源树与结果树以复现 `opt->priv->paths` 占位表
    let needs_occupied_scan = grouped.keys().any(|(_, side)| match side {
        MergeConflictSide::Side1 => sim_side1_sanitized != real_side1_label.sanitized_bytes,
        MergeConflictSide::Side2 => real_side2_label
            .as_ref()
            .is_some_and(|lbl| sim_side2_sanitized != lbl.sanitized_bytes),
    });

    let mut occupied: HashSet<Vec<u8>> = HashSet::new();
    if needs_occupied_scan {
        collect_tree_paths_into_occupied_readonly(
            runner,
            ctx,
            temp_odb_dir,
            base_oid,
            None,
            &mut occupied,
            extra_envs,
        )
        .await?;
        collect_tree_paths_into_occupied_readonly(
            runner,
            ctx,
            temp_odb_dir,
            side1_oid,
            None,
            &mut occupied,
            extra_envs,
        )
        .await?;
        collect_tree_paths_into_occupied_readonly(
            runner,
            ctx,
            temp_odb_dir,
            side2_oid,
            None,
            &mut occupied,
            extra_envs,
        )
        .await?;
        collect_tree_paths_into_occupied_readonly(
            runner,
            ctx,
            temp_odb_dir,
            result_tree_oid,
            Some(&simulated_unique_paths),
            &mut occupied,
            extra_envs,
        )
        .await?;
        for cp in conflict_paths {
            if !cp.is_empty() && !simulated_unique_paths.contains(cp) {
                insert_parent_dir_prefixes(cp, &mut occupied);
                occupied.insert(cp.clone());
            }
        }
        for (base_path, _) in grouped.keys() {
            insert_parent_dir_prefixes(base_path, &mut occupied);
            occupied.insert(base_path.clone());
        }
    }

    let mut result = ProjectedDerivedPaths::default();
    for ((base_path, side), sim_paths) in grouped {
        let (sim_sanitized, real_label) = match side {
            MergeConflictSide::Side1 => (&sim_side1_sanitized, &real_side1_label),
            MergeConflictSide::Side2 => {
                let Some(ref lbl) = real_side2_label else {
                    return Err(SimAuxFailure::Failed(
                        "缺少第二合并侧真实标签".to_string(),
                    ));
                };
                (&sim_side2_sanitized, lbl)
            }
        };

        result.derived_families.push(DerivedConflictFamily {
            base_path: base_path.clone(),
            real_label: real_label.clone(),
        });

        if sim_sanitized == &real_label.sanitized_bytes {
            // 模拟侧名称已与真实侧名称完全一致（例如首次 Revert 的 `HEAD` 侧）：直接保留精确路径
            for sp in sim_paths {
                result.sim_to_real.insert(sp.clone(), sp);
            }
            continue;
        }

        let mut prefix = Vec::with_capacity(base_path.len() + 1 + real_label.sanitized_bytes.len());
        prefix.extend_from_slice(&base_path);
        prefix.push(b'~');
        prefix.extend_from_slice(&real_label.sanitized_bytes);

        let mut probe_idx: Option<usize> = None;
        for sp in sim_paths {
            let mut allocated: Option<Vec<u8>> = None;
            for _ in 0..=MAX_UNIQUE_PATH_PROBE {
                let candidate = match probe_idx {
                    None => {
                        probe_idx = Some(0);
                        prefix.clone()
                    }
                    Some(n) => {
                        probe_idx = Some(n + 1);
                        let mut c = Vec::with_capacity(prefix.len() + 1 + 12);
                        c.extend_from_slice(&prefix);
                        c.push(b'_');
                        c.extend_from_slice(n.to_string().as_bytes());
                        c
                    }
                };
                if !occupied.contains(&candidate) {
                    occupied.insert(candidate.clone());
                    allocated = Some(candidate);
                    break;
                }
            }
            let Some(real_path) = allocated else {
                return Err(SimAuxFailure::Failed(format!(
                    "冲突派生路径 '{}' 的递增后缀探测超出上限，无法可靠确定写入落点",
                    String::from_utf8_lossy(&prefix)
                )));
            };
            result.sim_to_real.insert(sp, real_path);
        }
    }

    Ok(result)
}

/// 检查字节切片 `rest` 是否为空或形如 `_<1+ ASCII 数字>`
fn is_empty_or_underscore_digits(rest: &[u8]) -> bool {
    if rest.is_empty() {
        return true;
    }
    let Some(digits) = rest.strip_prefix(b"_") else {
        return false;
    };
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

/// 检查原始字节路径是否命中 `DerivedConflictFamily`（精确匹配 `<base>~<label>[_<digits>]` 或 Revert 任意合法短哈希变体）
fn raw_bytes_matches_derived_family_exact(path: &[u8], family: &DerivedConflictFamily) -> bool {
    let Some(after_base) = path.strip_prefix(family.base_path.as_slice()) else {
        return false;
    };
    let Some(after_tilde) = after_base.strip_prefix(b"~") else {
        return false;
    };
    if let Some(rest) = after_tilde.strip_prefix(family.real_label.sanitized_bytes.as_slice()) {
        if is_empty_or_underscore_digits(rest) {
            return true;
        }
    }
    if let Some((ref full_oid_lower, ref sanitized_subject)) = family.real_label.revert_parent_match
    {
        if let Some(after_parent_of) = after_tilde.strip_prefix(b"parent of ") {
            if let Some(space_idx) = after_parent_of.iter().position(|&b| b == b' ') {
                let abbrev = &after_parent_of[..space_idx];
                if abbrev.len() >= 4
                    && abbrev.len() <= full_oid_lower.len()
                    && abbrev.iter().all(u8::is_ascii_hexdigit)
                    && full_oid_lower
                        .as_bytes()
                        .starts_with(&abbrev.to_ascii_lowercase())
                {
                    let tail = &after_parent_of[space_idx..];
                    if let Some(after_open) = tail.strip_prefix(b" (") {
                        if let Some(after_subj) =
                            after_open.strip_prefix(sanitized_subject.as_slice())
                        {
                            if let Some(rest) = after_subj.strip_prefix(b")") {
                                if is_empty_or_underscore_digits(rest) {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

/// 在大小写不敏感卷上按 UTF-8 小写折叠检查路径是否命中 `DerivedConflictFamily`
/// （任一侧非 UTF-8 无法可靠折叠时返回 `Err(())` 触发 fail-closed）
fn path_matches_derived_family_case_insensitive(
    path: &[u8],
    family: &DerivedConflictFamily,
) -> Result<bool, ()> {
    let path_str = std::str::from_utf8(path).map_err(|_| ())?;
    let base_str = std::str::from_utf8(&family.base_path).map_err(|_| ())?;
    let label_str = std::str::from_utf8(&family.real_label.sanitized_bytes).map_err(|_| ())?;

    let path_folded = path_str.to_lowercase();
    let base_folded = base_str.to_lowercase();
    let label_folded = label_str.to_lowercase();

    let Some(after_base) = path_folded.strip_prefix(base_folded.as_str()) else {
        return Ok(false);
    };
    let Some(after_tilde) = after_base.strip_prefix('~') else {
        return Ok(false);
    };
    if let Some(rest) = after_tilde.strip_prefix(label_folded.as_str()) {
        if is_empty_or_underscore_digits(rest.as_bytes()) {
            return Ok(true);
        }
    }
    if let Some((ref full_oid_lower, ref sanitized_subject)) = family.real_label.revert_parent_match
    {
        let subj_str = std::str::from_utf8(sanitized_subject).map_err(|_| ())?;
        let subj_folded = subj_str.to_lowercase();
        if let Some(after_parent_of) = after_tilde.strip_prefix("parent of ") {
            if let Some(space_idx) = after_parent_of.find(' ') {
                let abbrev = &after_parent_of[..space_idx];
                if abbrev.len() >= 4
                    && abbrev.len() <= full_oid_lower.len()
                    && abbrev.bytes().all(|b| b.is_ascii_hexdigit())
                    && full_oid_lower.starts_with(abbrev)
                {
                    let tail = &after_parent_of[space_idx..];
                    if let Some(after_open) = tail.strip_prefix(" (") {
                        if let Some(after_subj) = after_open.strip_prefix(subj_folded.as_str()) {
                            if let Some(rest) = after_subj.strip_prefix(')') {
                                if is_empty_or_underscore_digits(rest.as_bytes()) {
                                    return Ok(true);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(false)
}

/// 核查受保护工作区集合中是否包含任意命中冲突派生路径族的本地未跟踪或被忽略路径（含目录碰撞与大小写别名）
pub(super) fn find_protected_paths_matching_derived_family(
    protected: &ProtectedWorktreePaths,
    family: &DerivedConflictFamily,
) -> Vec<String> {
    if protected.is_empty() {
        return Vec::new();
    }
    let case_sensitive = protected.is_case_sensitive();
    let mut hits = BTreeSet::new();
    for raw in protected
        .files
        .iter()
        .chain(protected.dirs_and_file_parents.iter())
    {
        let matched = if case_sensitive {
            raw_bytes_matches_derived_family_exact(raw, family)
        } else {
            path_matches_derived_family_case_insensitive(raw, family).unwrap_or(true)
        };
        if matched {
            hits.insert(String::from_utf8_lossy(raw).into_owned());
        }
    }
    hits.into_iter().collect()
}
