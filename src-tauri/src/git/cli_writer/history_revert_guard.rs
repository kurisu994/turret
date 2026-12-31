//! History Revert 写前干净工作区校验、未跟踪/忽略完整模拟保护与 Continue/Abort 原 Revert Sequencer 身份冻结（W3A-R2-P0-03 / W3A-R3-P0-11）

use super::branch_ref_check::resolve_commit_oid_cancellable;
use super::clone_crypto::Sha256Hasher;
use super::ignored_worktree::collect_active_git_operation_markers;
use super::stage_state::insert_parent_dir_prefixes;
use super::wave3a_merge_sim::{
    create_isolated_sim_commit_from_tree_readonly, find_protected_paths_matching_derived_family,
    project_conflict_derived_paths_readonly, RealMergeSideLabel, SimAuxFailure,
};
use super::wave3a_support::{
    build_isolated_odb_aux_git_command, capture_frozen_path_presences_sync,
    check_gitlink_and_nested_repo_transitions_sync, collect_protected_worktree_paths,
    expected_repo_oid_len, is_valid_hex_oid, parse_ls_tree_with_types_z,
    read_index_gitlink_paths_readonly, read_tree_entries_with_types_readonly, FrozenPathPresence,
};
use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader;
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 冻结的进行中 Revert 操作标记与 Sequencer 身份指纹（用于 Continue / Abort 临写前零 await 复核，W3A-R2-P0-03）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RevertSequencerIdentity {
    active_markers: Vec<&'static str>,
    revert_head_bytes: Option<Vec<u8>>,
    sequencer_head_sha256: Option<String>,
    sequencer_todo_sha256: Option<String>,
    sequencer_abort_safety_sha256: Option<String>,
    sequencer_opts_sha256: Option<String>,
}

fn read_optional_file_sha256_sync(path: &Path) -> Result<Option<String>, AppError> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut h = Sha256Hasher::new();
            h.update(&bytes);
            Ok(Some(h.finalize_hex()))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io_error(format!(
            "读取 Revert sequencer 状态文件 '{}' 失败: {err}",
            path.display()
        ))),
    }
}

/// 纯磁盘同步采集并校验当前仓库的 Revert 操作标记与 Sequencer 身份（绝不接受非 Reverting 或混杂其他操作标记的状态）
pub(super) fn capture_revert_sequencer_identity_sync(
    git_dir: &Path,
) -> Result<RevertSequencerIdentity, AppError> {
    let active_markers = collect_active_git_operation_markers(git_dir);

    let revert_head_path = git_dir.join("REVERT_HEAD");
    let revert_head_bytes = match fs::read(&revert_head_path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取 REVERT_HEAD 失败: {err}"
            )));
        }
    };

    let seq_dir = git_dir.join("sequencer");
    let sequencer_head_sha256 = read_optional_file_sha256_sync(&seq_dir.join("head"))?;
    let sequencer_todo_sha256 = read_optional_file_sha256_sync(&seq_dir.join("todo"))?;
    let sequencer_abort_safety_sha256 =
        read_optional_file_sha256_sync(&seq_dir.join("abort-safety"))?;
    let sequencer_opts_sha256 = read_optional_file_sha256_sync(&seq_dir.join("opts"))?;

    // 确认确实存在 Revert 进行中身份且不存在其他互斥操作标记
    let has_other_op = active_markers.iter().any(|&m| {
        matches!(
            m,
            "rebase-merge"
                | "rebase-apply"
                | "MERGE_HEAD"
                | "CHERRY_PICK_HEAD"
                | "BISECT_LOG"
                | "BISECT_START"
        )
    });
    let has_revert_identity = revert_head_bytes.is_some()
        || (sequencer_todo_sha256.is_some() && active_markers.contains(&"sequencer/todo"));
    if has_other_op || !has_revert_identity {
        return Err(AppError::stale_state(
            "当前仓库已不再处于原 Revert 进行中状态或检测到其他冲突操作标记，已拒绝执行，请刷新后重试",
            None,
            None,
            None,
        ));
    }

    Ok(RevertSequencerIdentity {
        active_markers,
        revert_head_bytes,
        sequencer_head_sha256,
        sequencer_todo_sha256,
        sequencer_abort_safety_sha256,
        sequencer_opts_sha256,
    })
}

/// 发起 Revert 前严格核验暂存区与已跟踪工作区完全干净（无论 `noCommit` 是 `true` 还是 `false`）
pub(super) async fn ensure_clean_index_and_tracked_worktree_for_revert(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uno"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Revert 写前工作区状态已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git status (revert dirty check)",
        ));
    }

    let mut staged_paths = Vec::new();
    let mut unstaged_paths = Vec::new();
    let mut records = out.stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let path_str = String::from_utf8_lossy(&rec[3..]).into_owned();
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = records.next();
        }
        if x != b' ' && x != b'?' && x != b'!' {
            staged_paths.push(path_str.clone());
        }
        if y != b' ' && y != b'?' && y != b'!' {
            unstaged_paths.push(path_str);
        }
    }

    if !staged_paths.is_empty() {
        let preview = staged_paths
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "当前暂存区存在未提交改动（{preview}），为防止 Revert 中止时丢失原暂存内容或继续时混入无关改动，请先提交、撤暂存或贮藏后再执行 Revert"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dirty_index_blocks_revert",
            "stagedPaths": staged_paths,
        })));
    }

    if !unstaged_paths.is_empty() {
        let preview = unstaged_paths
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "当前工作区存在未暂存改动（{preview}），为防止 Revert 或中止操作覆盖本地修改，请先提交、丢弃或贮藏后再执行 Revert"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dirty_worktree_blocks_revert",
            "unstagedPaths": unstaged_paths,
        })));
    }

    Ok(())
}

/// 构造 Revert 输出路径模拟无法可靠验证时的 fail-closed 拒写错误（W3A-R3-P0-11）
fn make_revert_unverifiable_output_error(ctx: &WriteContext, detail: &str) -> AppError {
    AppError::repo_conflict(
        format!(
            "无法可靠推演 Revert 最终写入工作树的全部输出路径（{detail}），已保守中止执行以保护本地未跟踪与被忽略文件"
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "revert_protected_output_paths_unverifiable",
        "detail": detail,
    }))
    .sanitize()
}

/// 核验 Revert 实际影响的全部路径（含 diff-tree 旧/新路径、merge-tree 冲突与 directory rename 派生落点）
/// 不与工作区未跟踪或被忽略文件发生覆盖碰撞，并无论当前是否存在受保护文件均采集返回全部落点路径的冻结磁盘存在性（供 spawn 前零 await 复核，W3A-R3-P0-11）。
pub(super) async fn ensure_revert_does_not_overwrite_untracked_or_ignored(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    pre_head_oid: &str,
    target_oid_lower: &str,
    base_parent_oid: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<(Vec<u8>, FrozenPathPresence)>, AppError> {
    // W3A-R6-P0-01：采集当前 Index 中的 160000 gitlink，供后续共享嵌套仓库边界保护使用
    let existing_gitlinks = read_index_gitlink_paths_readonly(runner, ctx, extra_envs).await?;

    let mut protected =
        collect_protected_worktree_paths(runner, ctx, true, true, extra_envs).await?;
    if protected.has_unverifiable_paths() {
        let blocking: Vec<String> = protected.unverifiable_paths().iter().cloned().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "工作区存在无法可靠核验身份的未跟踪或被忽略路径（{preview}），已拒绝执行 Revert 以保护本地文件"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_would_overwrite_untracked_or_ignored",
            "conflictingPaths": blocking,
        })));
    }
    if !protected.is_empty() {
        protected
            .populate_replaceable_tracked_non_dirs_from_index(runner, ctx, extra_envs)
            .await?;
    }

    let empty_tree = if expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir) == 64 {
        "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
    } else {
        reader::EMPTY_TREE_OID
    };
    let compare_base = base_parent_oid.unwrap_or(empty_tree);

    let mut freeze_targets: HashSet<Vec<u8>> = HashSet::new();
    let mut conflicts: BTreeSet<String> = BTreeSet::new();

    // 1. 收集 diff-tree -r --no-renames 的全部旧/新路径
    let diff_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("--no-renames"),
        OsString::from("--no-commit-id"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(compare_base),
        OsString::from(target_oid_lower),
    ];
    let diff_cmd = build_readonly_aux_git_command(runner, ctx, &diff_args, extra_envs)?;
    let diff_out = runner
        .run_command(diff_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if diff_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Revert 目标路径碰撞已取消",
            None,
            None,
        ));
    }
    if !diff_out.success {
        return Err(classify_git_write_error(
            &diff_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git diff-tree (revert protected path check)",
        ));
    }

    let mut diff_parents: HashSet<Vec<u8>> = HashSet::new();
    for raw in diff_out.stdout.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        freeze_targets.insert(raw.to_vec());
        if !protected.is_empty() {
            if protected.conflicts_with_target_file(&ctx.worktree_root, raw) {
                conflicts.insert(String::from_utf8_lossy(raw).into_owned());
            }
            insert_parent_dir_prefixes(raw, &mut diff_parents);
        }
    }
    if !protected.is_empty() {
        for dir in diff_parents {
            if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
                conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
            }
        }
    }

    // 2. 在隔离临时 ODB 内使用 `git merge-tree --write-tree` 完整推演 Revert 实际落点与冲突路径（防 directory rename 绕过）
    let live_head = resolve_commit_oid_cancellable(runner, ctx, "HEAD", extra_envs).await?;
    if live_head.as_deref() != Some(pre_head_oid) {
        return Err(AppError::stale_state(
            "Revert 落点推演前检测到 HEAD 已发生外部漂移，已中止执行，请刷新后重试",
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_head_drifted_before_simulation",
        })));
    }

    let temp_odb = ExclusiveTempDir::new("turret-revert-merge-tree-odb").map_err(|err| {
        make_revert_unverifiable_output_error(ctx, &format!("创建隔离对象库临时目录失败: {err}"))
    })?;
    // W3A-R5-P1-01：撤销无父根提交时在隔离 ODB 内为空树构造临时提交对象，兼容 Git 2.44 及更早版本
    let sim_side2_commit_oid = if base_parent_oid.is_some() {
        compare_base.to_string()
    } else {
        match create_isolated_sim_commit_from_tree_readonly(
            runner,
            ctx,
            temp_odb.path(),
            empty_tree,
            extra_envs,
        )
        .await
        {
            Ok(oid) => oid,
            Err(SimAuxFailure::Cancelled) => {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id.clone()),
                    "构造 Revert 根提交隔离空提交已取消",
                    None,
                    None,
                ));
            }
            Err(SimAuxFailure::Failed(detail)) => {
                return Err(make_revert_unverifiable_output_error(ctx, &detail));
            }
        }
    };
    let merge_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("merge-tree"),
        OsString::from("--write-tree"),
        OsString::from("--no-messages"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(format!("--merge-base={target_oid_lower}")),
        OsString::from("HEAD"),
        OsString::from(&sim_side2_commit_oid),
    ];
    let merge_cmd =
        build_isolated_odb_aux_git_command(runner, ctx, temp_odb.path(), &merge_args, extra_envs)?;
    let merge_out = runner
        .run_command(merge_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if merge_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "推演 Revert 合并树落点已取消",
            None,
            None,
        ));
    }
    if merge_out.timed_out {
        return Err(make_revert_unverifiable_output_error(
            ctx,
            "git merge-tree 执行超时",
        ));
    }
    if !matches!(merge_out.status_code, Some(0 | 1)) {
        return Err(make_revert_unverifiable_output_error(
            ctx,
            &format!(
                "git merge-tree 异常退出（{:?}）：{}",
                merge_out.status_code,
                sanitize_diagnostic(merge_out.stderr_lossy().trim())
            ),
        ));
    }

    let mut segments = merge_out.stdout.split(|&b| b == 0);
    let raw_tree_oid = segments.next().unwrap_or_default();
    let result_tree_oid = std::str::from_utf8(raw_tree_oid)
        .ok()
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_hex_oid(result_tree_oid) {
        return Err(make_revert_unverifiable_output_error(
            ctx,
            "git merge-tree 未输出合法的结果树 OID",
        ));
    }

    let raw_conflict_paths: Vec<Vec<u8>> = segments
        .filter(|path| !path.is_empty())
        .map(|path| path.to_vec())
        .collect();

    // 2a. 在隔离 ODB 内通过 diff-tree <pre_head_oid> <result_tree_oid> 收集所有真实变更落点路径
    let sim_diff_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("--no-renames"),
        OsString::from("--no-commit-id"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(pre_head_oid),
        OsString::from(result_tree_oid),
    ];
    let sim_diff_cmd = build_isolated_odb_aux_git_command(
        runner,
        ctx,
        temp_odb.path(),
        &sim_diff_args,
        extra_envs,
    )?;
    let sim_diff_out = runner
        .run_command(sim_diff_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if sim_diff_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "收集 Revert 真实落点路径已取消",
            None,
            None,
        ));
    }
    if !sim_diff_out.success {
        return Err(make_revert_unverifiable_output_error(
            ctx,
            &format!(
                "git diff-tree 比对模拟结果树失败：{}",
                sanitize_diagnostic(sim_diff_out.stderr_lossy().trim())
            ),
        ));
    }
    let raw_sim_diff_paths: Vec<Vec<u8>> = sim_diff_out
        .stdout
        .split(|&b| b == 0)
        .filter(|raw| !raw.is_empty())
        .map(|raw| raw.to_vec())
        .collect();

    // 2b. W3A-R5-P0-02（关联检查）：将冲突时 `merge-ort` 产出的第二侧模拟 OID 派生路径精准投影为
    //     真实 Sequencer 父提交标签 `parent of <short_oid> (<subject>)` 及递增后缀，同时统一校验两侧派生路径族
    let projected = match project_conflict_derived_paths_readonly(
        runner,
        ctx,
        temp_odb.path(),
        merge_out.status_code == Some(1),
        target_oid_lower,
        pre_head_oid,
        &sim_side2_commit_oid,
        result_tree_oid,
        "HEAD",
        &sim_side2_commit_oid,
        &raw_conflict_paths,
        &raw_sim_diff_paths,
        RealMergeSideLabel::literal("HEAD"),
        None,
        Some(target_oid_lower),
        extra_envs,
    )
    .await
    {
        Ok(p) => p,
        Err(SimAuxFailure::Cancelled) => {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "投影 Revert 冲突派生路径已取消",
                None,
                None,
            ));
        }
        Err(SimAuxFailure::Failed(detail)) => {
            return Err(make_revert_unverifiable_output_error(ctx, &detail));
        }
    };

    // 2c. 收集全部冲突输出路径（经真实侧标签投影后纳入冻结与受保护冲突核对）
    let mut conflict_parents: HashSet<Vec<u8>> = HashSet::new();
    for raw in &raw_conflict_paths {
        let path = projected
            .sim_to_real
            .get(raw)
            .map(Vec::as_slice)
            .unwrap_or(raw.as_slice());
        freeze_targets.insert(path.to_vec());
        if !protected.is_empty() {
            if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
                conflicts.insert(String::from_utf8_lossy(path).into_owned());
            }
            insert_parent_dir_prefixes(path, &mut conflict_parents);
        }
    }
    if !protected.is_empty() {
        for dir in conflict_parents {
            if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
                conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
            }
        }
        for family in &projected.derived_families {
            conflicts.extend(find_protected_paths_matching_derived_family(
                &protected, family,
            ));
        }
    }

    // 2d. 无条件在隔离 ODB 内用 ls-tree 枚举结果树全部文件、gitlink 与目录条目：
    //     - 若存在受保护路径，精准捕获 directory rename 派生落点；
    //     - 无论是否存在普通未跟踪/被忽略文件，均经由共享 gitlink / 嵌套仓库边界守卫检查目标路径、祖先与后代关系（W3A-R6-P0-01）
    let raw_result_tree_entries = read_tree_entries_with_types_readonly(
        runner,
        ctx,
        result_tree_oid,
        Some(temp_odb.path()),
        extra_envs,
    )
    .await
    .map_err(|err| {
        if err.code == crate::ipc::AppErrorCode::Cancelled {
            err
        } else {
            make_revert_unverifiable_output_error(
                ctx,
                &format!("git ls-tree 扫描模拟合并树失败：{}", err.message),
            )
        }
    })?;
    let mut projected_tree_entries: Vec<(String, String, Vec<u8>)> =
        Vec::with_capacity(raw_result_tree_entries.len() + raw_conflict_paths.len());
    let mut projected_tree_paths: HashSet<Vec<u8>> =
        HashSet::with_capacity(raw_result_tree_entries.len());
    for (mode, obj_type, raw_path) in raw_result_tree_entries {
        if raw_path.is_empty() {
            continue;
        }
        let path = projected
            .sim_to_real
            .get(&raw_path)
            .cloned()
            .unwrap_or(raw_path);
        let is_tree = mode == "040000" || obj_type == "tree";
        if !protected.is_empty() {
            if is_tree {
                if protected.conflicts_with_target_dir(&ctx.worktree_root, &path) {
                    conflicts.insert(String::from_utf8_lossy(&path).into_owned());
                }
            } else if protected.conflicts_with_target_file(&ctx.worktree_root, &path) {
                conflicts.insert(String::from_utf8_lossy(&path).into_owned());
            }
        }
        projected_tree_paths.insert(path.clone());
        projected_tree_entries.push((mode, obj_type, path));
    }
    for raw in &raw_conflict_paths {
        let path = projected
            .sim_to_real
            .get(raw)
            .cloned()
            .unwrap_or_else(|| raw.clone());
        if !path.is_empty() && projected_tree_paths.insert(path.clone()) {
            projected_tree_entries.push(("100644".to_string(), "blob".to_string(), path));
        }
    }

    // 2e. 纳入 diff-tree 全部真实变更落点路径（经投影映射后冻结并核对受保护路径）
    let mut sim_parents: HashSet<Vec<u8>> = HashSet::new();
    for raw in &raw_sim_diff_paths {
        let path = projected
            .sim_to_real
            .get(raw)
            .map(Vec::as_slice)
            .unwrap_or(raw.as_slice());
        freeze_targets.insert(path.to_vec());
        if !protected.is_empty() {
            if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
                conflicts.insert(String::from_utf8_lossy(path).into_owned());
            }
            insert_parent_dir_prefixes(path, &mut sim_parents);
        }
    }
    if !protected.is_empty() {
        for dir in sim_parents {
            if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
                conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
            }
        }
    }

    if !conflicts.is_empty() {
        let blocking: Vec<String> = conflicts.into_iter().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "执行 Revert 将覆盖工作区中的未跟踪或被忽略本地路径（{preview}），已拒绝执行以保护本地文件"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_would_overwrite_untracked_or_ignored",
            "conflictingPaths": blocking,
        })));
    }

    // 2f. W3A-R6-P0-01：校验目标模拟树与现有 gitlink / 嵌套 Git 仓库边界（目标、祖先与后代全覆盖），并将保留边界纳入冻结
    let wt_for_gitlink = ctx.worktree_root.clone();
    let op_id_g = ctx.operation_id.clone();
    let base_s_g = ctx.base_state_version;
    let base_i_g = ctx.base_index_version;
    let (protected_nested_dirs, _gitlink_frozen) = tokio::task::spawn_blocking(move || {
        check_gitlink_and_nested_repo_transitions_sync(
            &wt_for_gitlink,
            &existing_gitlinks,
            &projected_tree_entries,
            &op_id_g,
            base_s_g,
            base_i_g,
            "提交 Revert",
            "revert_gitlink_or_nested_repo_blocked",
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("校验 Revert 嵌套仓库边界失败: {err}")))??;
    freeze_targets.extend(protected_nested_dirs);

    // 3. 无论当前工作区是否已有受保护路径，一律冻结全部落点及祖先磁盘存在性，供 spawn 前零 await 同步复核
    let wt_root = ctx.worktree_root.clone();
    tokio::task::spawn_blocking(move || capture_frozen_path_presences_sync(&wt_root, &freeze_targets))
        .await
        .map_err(|err| AppError::internal_error(format!("采集 Revert 落点冻结基线失败: {err}")))?
}

/// 构造 Revert Abort 无法可靠确认恢复目标或受保护路径时的 fail-closed 拒写错误（W3A-R6-P0-01）
fn make_revert_abort_unverifiable_error(ctx: &WriteContext, detail: &str) -> AppError {
    AppError::repo_conflict(
        format!(
            "无法可靠解析 Revert 中止恢复目标及受影响路径（{detail}），已保守拒绝执行 Abort 以保护本地未跟踪与被忽略文件"
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "revert_abort_protected_output_paths_unverifiable",
        "detail": detail,
    }))
    .sanitize()
}

/// 按 Git `sequencer.c:sequencer_rollback` 语义解析 `git revert --abort` 的真实恢复目标提交 OID，
/// 返回 `(abort_target_oid, has_sequencer_head)`（W3A-R6-P0-01 / W3A-R7-P1-01）：
/// - 多提交 Revert（存在 `sequencer/head`）：校验非常规/符号链接并解析 `sequencer/head` 指向的原始起始提交；
/// - 单提交 Revert（无 `sequencer/head`）：`rollback_single_pick()` 执行 `git reset --merge HEAD`，恢复目标为当前 `HEAD`。
async fn resolve_revert_abort_target_commit_oid(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    confirmed_head_oid: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<(String, bool), AppError> {
    let seq_head_path = ctx.git_dir.join("sequencer").join("head");
    let seq_head_raw = match fs::symlink_metadata(&seq_head_path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(make_revert_abort_unverifiable_error(
                    ctx,
                    "sequencer/head 不是常规文件",
                ));
            }
            let raw = fs::read_to_string(&seq_head_path).map_err(|err| {
                make_revert_abort_unverifiable_error(
                    ctx,
                    &format!("读取 sequencer/head 失败: {err}"),
                )
            })?;
            Some(raw)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(make_revert_abort_unverifiable_error(
                ctx,
                &format!("检查 sequencer/head 元数据失败: {err}"),
            ));
        }
    };

    if let Some(raw_spec) = seq_head_raw {
        let trimmed = raw_spec.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err(make_revert_abort_unverifiable_error(
                ctx,
                "sequencer/head 内容为空或包含控制字符",
            ));
        }
        let resolved = resolve_commit_oid_cancellable(runner, ctx, trimmed, extra_envs)
            .await?
            .ok_or_else(|| {
                make_revert_abort_unverifiable_error(
                    ctx,
                    &format!("sequencer/head 指向的提交 '{trimmed}' 无法解析"),
                )
            })?;
        return Ok((resolved, true));
    }

    // 单提交 Revert：Git `rollback_single_pick` 执行 `reset --merge HEAD`
    let Some(head_oid) = confirmed_head_oid else {
        return Err(make_revert_abort_unverifiable_error(
            ctx,
            "单提交 Revert 中止缺少有效的当前 HEAD 提交 OID",
        ));
    };
    let resolved = resolve_commit_oid_cancellable(runner, ctx, head_oid, extra_envs)
        .await?
        .ok_or_else(|| {
            make_revert_abort_unverifiable_error(
                ctx,
                &format!("无法解析当前 HEAD 提交 '{head_oid}'"),
            )
        })?;
    Ok((resolved, false))
}

/// 校验多提交 Revert Sequencer 的 `sequencer/abort-safety` 语义与当前实际 HEAD 是否一致（W3A-R7-P1-01）：
/// - 对齐 Git `sequencer.c:3240-3260`：当 `abort-safety` 缺失、格式非法或记录的预期 HEAD 与当前实际 HEAD 不一致
///   （例如用户在冲突解决后通过外部工具手工执行了 `git commit`）时，Git 会输出警告、跳过回退、删除 `.git/sequencer` 并以退出码 0 返回；
/// - 写前直接拦截可阻止误判成功，同时完整保留当前提交与 sequencer 上下文。
fn verify_revert_abort_safety_matches_head_sync(
    ctx: &WriteContext,
    confirmed_head_oid: Option<&str>,
    abort_target_oid: &str,
) -> Result<(), AppError> {
    let safety_path = ctx.git_dir.join("sequencer").join("abort-safety");
    let raw_safety = match fs::symlink_metadata(&safety_path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(make_revert_abort_unverifiable_error(
                    ctx,
                    "sequencer/abort-safety 不是常规文件",
                ));
            }
            fs::read_to_string(&safety_path).map_err(|err| {
                make_revert_abort_unverifiable_error(
                    ctx,
                    &format!("读取 sequencer/abort-safety 失败: {err}"),
                )
            })?
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(AppError::repo_conflict(
                format!(
                    "Revert sequencer 缺少 abort-safety 保护记录，直接执行中止将被 Git 跳过 HEAD 回退（无法回到预期起始提交 {abort_target_oid}）并清除 sequencer 状态，已拒绝执行"
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "revert_abort_safety_head_mismatch",
                "abortSafetyMissing": true,
                "actualHeadOid": confirmed_head_oid,
                "abortTargetOid": abort_target_oid,
            })));
        }
        Err(err) => {
            return Err(make_revert_abort_unverifiable_error(
                ctx,
                &format!("检查 sequencer/abort-safety 元数据失败: {err}"),
            ));
        }
    };

    let safety_oid = raw_safety.trim().to_ascii_lowercase();
    if !is_valid_hex_oid(&safety_oid) {
        return Err(AppError::repo_conflict(
            format!(
                "Revert sequencer/abort-safety 记录无效，直接执行中止将被 Git 跳过 HEAD 回退（预期恢复目标 {abort_target_oid}）并清除 sequencer 状态，已拒绝执行"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_abort_safety_head_mismatch",
            "abortSafetyInvalid": true,
            "actualHeadOid": confirmed_head_oid,
            "abortTargetOid": abort_target_oid,
        })));
    }

    let actual_head_lower = confirmed_head_oid.map(str::to_ascii_lowercase);
    if actual_head_lower.as_deref() != Some(safety_oid.as_str()) {
        return Err(AppError::repo_conflict(
            format!(
                "当前 HEAD（{}）与 Revert sequencer/abort-safety 记录的预期提交（{safety_oid}）不一致（可能已手工提交或移动过 HEAD），继续执行中止将被 Git 跳过回退至 {abort_target_oid} 并直接清除 sequencer，已拒绝执行以保护当前提交状态",
                actual_head_lower.as_deref().unwrap_or("<none>")
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_abort_safety_head_mismatch",
            "expectedAbortSafetyOid": safety_oid,
            "actualHeadOid": actual_head_lower,
            "abortTargetOid": abort_target_oid,
        })));
    }

    Ok(())
}

/// 核验 Revert Abort 恢复目标树（`sequencer/head` 或单提交时的 `HEAD`）不会覆盖工作区未跟踪、被忽略文件、
/// 目录、现有 gitlink 或嵌套 Git 仓库，校验 `sequencer/abort-safety` 语义，并返回 `(abort_target_oid, frozen_paths)`
/// 供临写前零 await 复核与写后权威 HEAD 回退核验（W3A-R6-P0-01 / W3A-R7-P1-01）。
/// 拒绝时保持当前冲突状态、HEAD、Index、`REVERT_HEAD` 与 `sequencer/*` 完全不变。
pub(super) async fn ensure_revert_abort_does_not_overwrite_untracked_or_ignored(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    confirmed_head_oid: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<(String, Vec<(Vec<u8>, FrozenPathPresence)>), AppError> {
    let (abort_target_oid, has_sequencer_head) =
        resolve_revert_abort_target_commit_oid(runner, ctx, confirmed_head_oid, extra_envs).await?;

    if has_sequencer_head {
        verify_revert_abort_safety_matches_head_sync(ctx, confirmed_head_oid, &abort_target_oid)?;
    }

    let mut protected =
        collect_protected_worktree_paths(runner, ctx, true, true, extra_envs).await?;
    if protected.has_unverifiable_paths() {
        let blocking: Vec<String> = protected.unverifiable_paths().iter().cloned().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "工作区存在无法可靠核验身份的未跟踪或被忽略路径（{preview}），已拒绝中止 Revert 以保护本地文件"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_abort_would_overwrite_untracked_or_ignored",
            "conflictingPaths": blocking,
        })));
    }

    // 采集当前 Index 全部条目（涵盖 stage 0..=3）：
    // - 非 gitlink 已跟踪路径在自身不受保护且磁盘为非目录时允许合法「已跟踪冲突文件 -> 目录」恢复；
    // - unmerged 条目路径一并纳入冻结集合，确保临写前复核全覆盖。
    let idx_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let idx_cmd = build_readonly_aux_git_command(runner, ctx, &idx_args, extra_envs)?;
    let idx_out = runner
        .run_command(idx_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if idx_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "扫描 Revert 中止当前索引状态已取消",
            None,
            None,
        ));
    }
    if !idx_out.success {
        return Err(make_revert_abort_unverifiable_error(
            ctx,
            &format!(
                "读取当前暂存区失败：{}",
                sanitize_diagnostic(idx_out.stderr_lossy().trim())
            ),
        ));
    }

    let mut tracked_non_gitlinks: HashSet<Vec<u8>> = HashSet::new();
    let mut existing_gitlinks: HashSet<Vec<u8>> = HashSet::new();
    let mut freeze_targets: HashSet<Vec<u8>> = HashSet::new();
    for rec in idx_out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_idx) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let meta = String::from_utf8_lossy(&rec[..tab_idx]);
        let mut cols = meta.split_ascii_whitespace();
        let (Some(mode), Some(_oid), Some(stage)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let path = &rec[tab_idx + 1..];
        if path.is_empty() {
            continue;
        }
        if mode == "160000" {
            existing_gitlinks.insert(path.to_vec());
        } else {
            tracked_non_gitlinks.insert(path.to_vec());
        }
        if stage != "0" {
            freeze_targets.insert(path.to_vec());
        }
    }
    if !protected.is_empty() && !tracked_non_gitlinks.is_empty() {
        protected.set_replaceable_tracked_non_dirs(&ctx.worktree_root, &tracked_non_gitlinks);
    }

    // 扫描恢复目标树全部文件与目录条目（`git reset --merge <target>` 设 `preserve_ignored = 0`，可能覆盖被忽略文件）
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-t"),
        OsString::from("-z"),
        OsString::from("--"),
        OsString::from(&abort_target_oid),
    ];
    let ls_cmd = build_readonly_aux_git_command(runner, ctx, &ls_args, extra_envs)?;
    let ls_out = runner
        .run_command(ls_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if ls_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "扫描 Revert 中止恢复目标树已取消",
            None,
            None,
        ));
    }
    if !ls_out.success {
        return Err(make_revert_abort_unverifiable_error(
            ctx,
            &format!(
                "扫描恢复目标树 {abort_target_oid} 失败：{}",
                sanitize_diagnostic(ls_out.stderr_lossy().trim())
            ),
        ));
    }

    let target_tree_entries = parse_ls_tree_with_types_z(&ls_out.stdout);
    let mut conflicts: BTreeSet<String> = BTreeSet::new();

    if !protected.is_empty() {
        for (mode, obj_type, path) in &target_tree_entries {
            let is_tree = mode == "040000" || obj_type == "tree";
            if is_tree {
                if protected.conflicts_with_target_dir(&ctx.worktree_root, path) {
                    conflicts.insert(String::from_utf8_lossy(path).into_owned());
                }
            } else if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
                conflicts.insert(String::from_utf8_lossy(path).into_owned());
            }
        }
    }

    if !conflicts.is_empty() {
        let blocking: Vec<String> = conflicts.into_iter().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "中止 Revert 恢复目标树时会覆盖工作区中的未跟踪、被忽略或嵌套仓库本地路径（{preview}），已拒绝执行 Abort 以保护本地文件"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_abort_would_overwrite_untracked_or_ignored",
            "conflictingPaths": blocking,
            "abortTargetOid": abort_target_oid,
        })));
    }

    // W3A-R6-P0-01：复用共享 gitlink 与嵌套仓库边界保护（全面检查目标路径、祖先被替换为非目录以及后代覆盖关系）
    let wt_for_gitlink = ctx.worktree_root.clone();
    let op_id_g = ctx.operation_id.clone();
    let base_s_g = ctx.base_state_version;
    let base_i_g = ctx.base_index_version;
    let (protected_nested_dirs, _gitlink_frozen) = tokio::task::spawn_blocking(move || {
        check_gitlink_and_nested_repo_transitions_sync(
            &wt_for_gitlink,
            &existing_gitlinks,
            &target_tree_entries,
            &op_id_g,
            base_s_g,
            base_i_g,
            "中止 Revert",
            "revert_abort_would_overwrite_untracked_or_ignored",
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("检查 Revert 中止嵌套仓库边界失败: {err}")))??;
    freeze_targets.extend(protected_nested_dirs);

    // 收集当前 Index 相对恢复目标树存在差异的全部路径并冻结磁盘存在性（供 spawn 前零 await 复核）
    let diff_idx_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("diff-index"),
        OsString::from("--cached"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(&abort_target_oid),
    ];
    let diff_idx_cmd = build_readonly_aux_git_command(runner, ctx, &diff_idx_args, extra_envs)?;
    let diff_idx_out = runner
        .run_command(diff_idx_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if diff_idx_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "收集 Revert 中止受影响路径已取消",
            None,
            None,
        ));
    }
    if !diff_idx_out.success {
        return Err(make_revert_abort_unverifiable_error(
            ctx,
            &format!(
                "比对当前暂存区与恢复目标树失败：{}",
                sanitize_diagnostic(diff_idx_out.stderr_lossy().trim())
            ),
        ));
    }
    for raw in diff_idx_out.stdout.split(|&b| b == 0) {
        if !raw.is_empty() {
            freeze_targets.insert(raw.to_vec());
        }
    }

    let wt_root = ctx.worktree_root.clone();
    let frozen = tokio::task::spawn_blocking(move || {
        capture_frozen_path_presences_sync(&wt_root, &freeze_targets)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("采集 Revert 中止受影响路径冻结基线失败: {err}"))
    })??;
    Ok((abort_target_oid, frozen))
}
