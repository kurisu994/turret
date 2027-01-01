//! Stash Apply / Pop 隔离对象库与隔离暂存区精确推演子模块（W3A-R4-P0-01 / W3A-R4-P0-02）：
//! - 写前在隔离 ODB + 隔离 Index 副本上运行 `write-tree` + `merge-tree --write-tree` + `diff-tree`，
//!   精准推演 `merge-ort`（含 `merge.directoryRenames` 目录迁移）实际写入落点与冲突路径，彻底保护本地 ignored / untracked 文件；
//! - Pop(`restoreIndex=true`) 三方合并场景下，在隔离 ODB + 隔离 Index 上用 `--whitespace=nowarn` 精确重演
//!   `stash^1 -> stash^2` 暂存补丁，得出三方合并后的预期 `(mode, oid)` 以确认独有暂存内容完整保留后再删备份。

use super::process_stdin::run_command_with_stdin_file;
use super::stash_apply_guard::{parse_diff_tree_raw_items, RawDiffTreeItem};
use super::wave3a_merge_sim::{
    create_isolated_sim_commit_from_tree_readonly, project_conflict_derived_paths_readonly,
    DerivedConflictFamily, RealMergeSideLabel, SimAuxFailure,
};
use super::wave3a_support::{build_isolated_odb_aux_git_command, is_valid_hex_oid};
use super::write_support::path_for_git_env;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, ExclusiveTempDir};
use crate::repo_manager::WriteContext;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;

/// 写前隔离 ODB `merge-tree` 推演得到的 Stash Apply 实际合并写入项、冲突路径、派生路径族与（稀疏检出时）合并结果树条目
pub(super) struct StashApplyMergeSimulation {
    pub(super) current_tree_oid: String,
    pub(super) diff_items: Vec<RawDiffTreeItem>,
    pub(super) conflict_paths: Vec<Vec<u8>>,
    pub(super) derived_families: Vec<DerivedConflictFamily>,
    pub(super) result_tree_entries: Option<HashMap<Vec<u8>, (String, String)>>,
}

/// 构造 Stash Apply 合并落点无法可靠预演时的 fail-closed 拒写错误（W3A-R4-P0-02）
fn make_stash_apply_unverifiable_output_error(
    ctx: &WriteContext,
    op_label: &str,
    detail: &str,
) -> AppError {
    AppError::repo_conflict(
        format!(
            "无法可靠推演{op_label}合并到当前工作树后的全部写入路径（{detail}），已保守拒绝执行以保护本地未跟踪与被忽略文件"
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "stash_apply_protected_output_paths_unverifiable",
        "stashPreserved": true,
        "detail": detail,
    }))
    .sanitize()
}

/// 将 `pre_apply_index_entries` 以 `git update-index -z --index-info` 写入隔离 Index 文件（绝不触碰真实 `.git/index`）
#[allow(clippy::too_many_arguments)]
async fn populate_isolated_index_from_entries(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    temp_index_path: &Path,
    temp_dir: &Path,
    entries: &HashMap<Vec<u8>, (String, String)>,
    extra_envs: &[(OsString, OsString)],
    cancellable: bool,
) -> Result<(), String> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut payload = Vec::with_capacity(entries.len() * 80);
    let mut sorted_keys: Vec<&Vec<u8>> = entries.keys().collect();
    sorted_keys.sort();
    for raw_path in sorted_keys {
        let Some((mode, oid)) = entries.get(raw_path) else {
            continue;
        };
        payload.extend_from_slice(mode.as_bytes());
        payload.push(b' ');
        payload.extend_from_slice(oid.as_bytes());
        payload.extend_from_slice(b" 0\t");
        payload.extend_from_slice(raw_path);
        payload.push(0);
    }

    let info_path = temp_dir.join("index-info.nul");
    let info_path_write = info_path.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let mut f = platform::create_private_file_new(&info_path_write)
            .map_err(|err| format!("创建隔离 index-info 临时文件失败: {err}"))?;
        f.write_all(&payload)
            .map_err(|err| format!("写入隔离 index-info 失败: {err}"))?;
        f.flush()
            .map_err(|err| format!("刷新隔离 index-info 失败: {err}"))?;
        Ok(())
    })
    .await
    .map_err(|err| format!("等待写入隔离 index-info 失败: {err}"))??;

    let info_path_open = info_path.clone();
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&info_path_open))
        .await
        .map_err(|err| format!("等待打开隔离 index-info 失败: {err}"))?
        .map_err(|err| format!("打开隔离 index-info 失败: {err}"))?;

    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("update-index"),
        OsString::from("-z"),
        OsString::from("--index-info"),
    ];
    let mut cmd = build_isolated_odb_aux_git_command(runner, ctx, temp_odb_dir, &args, extra_envs)
        .map_err(|err| err.message)?;
    cmd.env("GIT_INDEX_FILE", path_for_git_env(temp_index_path));
    let cancel_opt = if cancellable {
        ctx.cancel.as_ref()
    } else {
        None
    };
    let out = run_command_with_stdin_file(
        &ctx.env_state,
        cmd,
        stdin_file,
        cancel_opt,
        Some(AUX_GIT_TIMEOUT),
    )
    .await
    .map_err(|err| err.message)?;
    if out.cancelled {
        return Err("cancelled".to_string());
    }
    if out.timed_out || out.stream_drain_timed_out {
        return Err("构建隔离暂存区超时".to_string());
    }
    if !out.success {
        return Err(format!(
            "构建隔离暂存区失败：{}",
            sanitize_diagnostic(out.stderr_lossy().trim())
        ));
    }
    Ok(())
}

/// 在隔离临时 ODB + 隔离 Index 上用 `git write-tree` + `git merge-tree --write-tree` 完整推演
/// `stash^1 -> stash` 合并到当前工作树后的真实落点与冲突路径（捕获 `merge.directoryRenames` 目录迁移落点，W3A-R4-P0-02）
#[allow(clippy::too_many_arguments)]
pub(super) async fn simulate_stash_apply_merge_targets_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    p1_oid: &str,
    expected_stash_oid_lower: &str,
    pre_apply_index_entries: &HashMap<Vec<u8>, (String, String)>,
    capture_result_tree: bool,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<StashApplyMergeSimulation, AppError> {
    let temp_root = ExclusiveTempDir::new("turret-stash-apply-sim").map_err(|err| {
        make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
            &format!("创建隔离模拟临时目录失败: {err}"),
        )
    })?;
    let temp_odb_dir = temp_root.path().join("odb");
    let temp_index_path = temp_root.path().join("sim.index");
    let odb_to_create = temp_odb_dir.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&odb_to_create))
        .await
        .map_err(|err| {
            make_stash_apply_unverifiable_output_error(
                ctx,
                op_label,
                &format!("等待创建隔离对象库目录失败: {err}"),
            )
        })?
        .map_err(|err| {
            make_stash_apply_unverifiable_output_error(
                ctx,
                op_label,
                &format!("创建隔离对象库目录失败: {err}"),
            )
        })?;

    // 1. 将写前实时 Index 精确装入隔离 Index 并在隔离 ODB 中算出写前 Index 树 OID（`c_tree`）
    if let Err(detail) = populate_isolated_index_from_entries(
        runner,
        ctx,
        &temp_odb_dir,
        &temp_index_path,
        temp_root.path(),
        pre_apply_index_entries,
        extra_envs,
        true,
    )
    .await
    {
        if detail == "cancelled" {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                format!("推演{op_label}合并落点已取消"),
                None,
                None,
            ));
        }
        return Err(make_stash_apply_unverifiable_output_error(
            ctx, op_label, &detail,
        ));
    }

    let write_tree_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("write-tree"),
    ];
    let mut write_tree_cmd = build_isolated_odb_aux_git_command(
        runner,
        ctx,
        &temp_odb_dir,
        &write_tree_args,
        extra_envs,
    )?;
    write_tree_cmd.env("GIT_INDEX_FILE", path_for_git_env(&temp_index_path));
    let write_tree_out = runner
        .run_command(write_tree_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if write_tree_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("推演{op_label}基准树已取消"),
            None,
            None,
        ));
    }
    if write_tree_out.timed_out || write_tree_out.stream_drain_timed_out || !write_tree_out.success {
        return Err(make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
            &format!(
                "git write-tree 构造当前暂存区基准树失败：{}",
                sanitize_diagnostic(write_tree_out.stderr_lossy().trim())
            ),
        ));
    }
    let current_tree_oid = write_tree_out.stdout_lossy().trim().to_ascii_lowercase();
    if !is_valid_hex_oid(&current_tree_oid) {
        return Err(make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
            "git write-tree 未输出合法的基准树 OID",
        ));
    }

    // 2. 在隔离 ODB 内将写前 Index 基准树包装为临时提交对象（兼容 Git 2.44 及更早版本，W3A-R5-P1-01），
    //    再运行 `git merge-tree --write-tree --no-messages --name-only -z --merge-base=<p1> <c_commit> <stash>`
    //    精准复现 `builtin/stash.c` 中 `merge-ort` 的目录重命名与三方合并结果
    let current_commit_oid = match create_isolated_sim_commit_from_tree_readonly(
        runner,
        ctx,
        &temp_odb_dir,
        &current_tree_oid,
        extra_envs,
    )
    .await
    {
        Ok(oid) => oid,
        Err(SimAuxFailure::Cancelled) => {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                format!("构造{op_label}隔离基准提交已取消"),
                None,
                None,
            ));
        }
        Err(SimAuxFailure::Failed(detail)) => {
            return Err(make_stash_apply_unverifiable_output_error(
                ctx, op_label, &detail,
            ));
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
        OsString::from(format!("--merge-base={p1_oid}")),
        OsString::from(&current_commit_oid),
        OsString::from(expected_stash_oid_lower),
    ];
    let merge_cmd =
        build_isolated_odb_aux_git_command(runner, ctx, &temp_odb_dir, &merge_args, extra_envs)?;
    let merge_out = runner
        .run_command(merge_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if merge_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("推演{op_label}合并落点已取消"),
            None,
            None,
        ));
    }
    if merge_out.timed_out || merge_out.stream_drain_timed_out {
        return Err(make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
            "git merge-tree 执行超时",
        ));
    }
    if !matches!(merge_out.status_code, Some(0 | 1)) {
        return Err(make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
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
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !is_valid_hex_oid(&result_tree_oid) {
        return Err(make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
            "git merge-tree 未输出合法的结果树 OID",
        ));
    }

    let mut conflict_paths: Vec<Vec<u8>> = segments
        .filter(|seg| !seg.is_empty())
        .map(|seg| seg.to_vec())
        .collect();

    // 3. 在隔离 ODB 中通过 `diff-tree <c_tree> <result_tree>` 精确提取所有合并后新增/改动/目录迁移落点路径与模式
    let diff_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("--no-renames"),
        OsString::from("-z"),
        OsString::from("--no-commit-id"),
        OsString::from("--raw"),
        OsString::from("--no-abbrev"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(&current_tree_oid),
        OsString::from(&result_tree_oid),
    ];
    let diff_cmd =
        build_isolated_odb_aux_git_command(runner, ctx, &temp_odb_dir, &diff_args, extra_envs)?;
    let diff_out = runner
        .run_command(diff_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if diff_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("扫描{op_label}模拟合并差异已取消"),
            None,
            None,
        ));
    }
    if diff_out.timed_out || diff_out.stream_drain_timed_out || !diff_out.success {
        return Err(make_stash_apply_unverifiable_output_error(
            ctx,
            op_label,
            &format!(
                "git diff-tree 比对模拟合并结果树失败：{}",
                sanitize_diagnostic(diff_out.stderr_lossy().trim())
            ),
        ));
    }

    let mut diff_items = parse_diff_tree_raw_items(&diff_out.stdout);
    let mut diff_paths: Vec<Vec<u8>> = Vec::with_capacity(diff_items.len());
    for item in &diff_items {
        if !item.new_path_bytes.is_empty() {
            diff_paths.push(item.new_path_bytes.clone());
        }
        if matches!(item.status_code, b'R' | b'C') && !item.old_path_bytes.is_empty() {
            diff_paths.push(item.old_path_bytes.clone());
        }
    }

    // 4. 将冲突时 `merge-ort` 按模拟侧 OID 合成的 `unique_path` 派生文件名精准投影为真实 Stash 合并侧名称
    //    （`Updated upstream` / `Stashed changes` 及占位递增后缀 `_0`/`_1`...，W3A-R5-P0-01）
    let projected = match project_conflict_derived_paths_readonly(
        runner,
        ctx,
        &temp_odb_dir,
        merge_out.status_code == Some(1),
        p1_oid,
        &current_commit_oid,
        expected_stash_oid_lower,
        &result_tree_oid,
        &current_commit_oid,
        expected_stash_oid_lower,
        &conflict_paths,
        &diff_paths,
        RealMergeSideLabel::literal("Updated upstream"),
        Some(RealMergeSideLabel::literal("Stashed changes")),
        None,
        extra_envs,
    )
    .await
    {
        Ok(p) => p,
        Err(SimAuxFailure::Cancelled) => {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                format!("投影{op_label}冲突派生路径已取消"),
                None,
                None,
            ));
        }
        Err(SimAuxFailure::Failed(detail)) => {
            return Err(make_stash_apply_unverifiable_output_error(
                ctx, op_label, &detail,
            ));
        }
    };

    if !projected.sim_to_real.is_empty() {
        for item in &mut diff_items {
            if let Some(real_new) = projected.sim_to_real.get(&item.new_path_bytes) {
                let same_old = item.old_path_bytes == item.new_path_bytes;
                item.new_path_bytes = real_new.clone();
                if same_old {
                    item.old_path_bytes = real_new.clone();
                }
            }
        }
        for cp in &mut conflict_paths {
            if let Some(real_cp) = projected.sim_to_real.get(cp) {
                *cp = real_cp.clone();
            }
        }
    }

    // 5. 若仓库处于稀疏检出场景，在释放隔离 ODB 前读取模拟合并结果树全量叶条目（供 Pop 写后核验三方合并恢复完整性，W3A-R7-P0-02）
    let result_tree_entries = if capture_result_tree {
        let ls_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("ls-tree"),
            OsString::from("-r"),
            OsString::from("-z"),
            OsString::from("--"),
            OsString::from(&result_tree_oid),
        ];
        let ls_cmd = build_isolated_odb_aux_git_command(
            runner,
            ctx,
            &temp_odb_dir,
            &ls_args,
            extra_envs,
        )?;
        let ls_out = runner
            .run_command(ls_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if ls_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                format!("采集{op_label}稀疏合并结果树已取消"),
                None,
                None,
            ));
        }
        if ls_out.timed_out || ls_out.stream_drain_timed_out || !ls_out.success {
            return Err(make_stash_apply_unverifiable_output_error(
                ctx,
                op_label,
                &format!(
                    "读取稀疏检出模拟合并结果树失败：{}",
                    sanitize_diagnostic(ls_out.stderr_lossy().trim())
                ),
            ));
        }
        let mut entries = HashMap::new();
        for rec in ls_out.stdout.split(|&b| b == 0) {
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
            let raw_path = rec[tab_idx + 1..].to_vec();
            if raw_path.is_empty() {
                continue;
            }
            let real_path = projected
                .sim_to_real
                .get(&raw_path)
                .cloned()
                .unwrap_or(raw_path);
            entries.insert(real_path, (mode.to_string(), oid.to_ascii_lowercase()));
        }
        Some(entries)
    } else {
        None
    };

    Ok(StashApplyMergeSimulation {
        current_tree_oid,
        diff_items,
        conflict_paths,
        derived_families: projected.derived_families,
        result_tree_entries,
    })
}

/// Pop(`restoreIndex=true`) 三方合并场景下，在隔离临时 ODB + 隔离 Index 上精确推演
/// `pre_apply_index` 应用 `stash^1 -> stash^2` 暂存补丁（显式禁用空白修正）后的预期 `(mode, oid)` 映射（W3A-R4-P0-01）
pub(super) async fn simulate_stash_index_restore_three_way_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    base_commit_oid: &str,
    index_parent_oid: &str,
    pre_apply_index_entries: &HashMap<Vec<u8>, (String, String)>,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashMap<Vec<u8>, (String, String)>, String> {
    let temp_root = ExclusiveTempDir::new("turret-stash-idx-verify")
        .map_err(|err| format!("创建隔离暂存区校验目录失败: {err}"))?;
    let temp_odb_dir = temp_root.path().join("odb");
    let temp_index_path = temp_root.path().join("sim.index");
    let odb_to_create = temp_odb_dir.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&odb_to_create))
        .await
        .map_err(|err| format!("等待创建隔离对象库目录失败: {err}"))?
        .map_err(|err| format!("创建隔离对象库目录失败: {err}"))?;

    // 1. 还原写前精确暂存区到隔离 `GIT_INDEX_FILE`
    populate_isolated_index_from_entries(
        runner,
        ctx,
        &temp_odb_dir,
        &temp_index_path,
        temp_root.path(),
        pre_apply_index_entries,
        extra_envs,
        false,
    )
    .await?;

    // 2. 提取 `stash^1 -> stash^2` 的标准完整补丁（不经外部 diff/textconv，禁用 noprefix/mnemonicPrefix）
    let diff_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("diff.noprefix=false"),
        OsString::from("-c"),
        OsString::from("diff.mnemonicPrefix=false"),
        OsString::from("diff-tree"),
        OsString::from("-p"),
        OsString::from("--binary"),
        OsString::from("--full-index"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(base_commit_oid),
        OsString::from(index_parent_oid),
    ];
    let diff_cmd =
        build_isolated_odb_aux_git_command(runner, ctx, &temp_odb_dir, &diff_args, extra_envs)
            .map_err(|err| err.message)?;
    let diff_out = runner
        .run_command(diff_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| err.message)?;
    if diff_out.timed_out || diff_out.stream_drain_timed_out || !diff_out.success {
        return Err(format!(
            "提取 stash^1 -> stash^2 暂存补丁失败：{}",
            sanitize_diagnostic(diff_out.stderr_lossy().trim())
        ));
    }

    // 3. 在隔离 Index 上以 `--whitespace=nowarn` 应用暂存补丁，确保绝不修正行尾空格等真实字节
    if !diff_out.stdout.is_empty() {
        let patch_path = temp_root.path().join("stash-index.patch");
        let patch_write_path = patch_path.clone();
        let patch_bytes = diff_out.stdout;
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut f = platform::create_private_file_new(&patch_write_path)
                .map_err(|err| format!("创建隔离暂存补丁临时文件失败: {err}"))?;
            f.write_all(&patch_bytes)
                .map_err(|err| format!("写入隔离暂存补丁失败: {err}"))?;
            f.flush()
                .map_err(|err| format!("刷新隔离暂存补丁失败: {err}"))?;
            Ok(())
        })
        .await
        .map_err(|err| format!("等待写入隔离暂存补丁失败: {err}"))??;

        let patch_open_path = patch_path.clone();
        let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&patch_open_path))
            .await
            .map_err(|err| format!("等待打开隔离暂存补丁失败: {err}"))?
            .map_err(|err| format!("打开隔离暂存补丁失败: {err}"))?;

        let apply_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("apply.whitespace=nowarn"),
            OsString::from("apply"),
            OsString::from("--cached"),
            OsString::from("--whitespace=nowarn"),
        ];
        let mut apply_cmd = build_isolated_odb_aux_git_command(
            runner,
            ctx,
            &temp_odb_dir,
            &apply_args,
            extra_envs,
        )
        .map_err(|err| err.message)?;
        apply_cmd.env("GIT_INDEX_FILE", path_for_git_env(&temp_index_path));
        let apply_out = run_command_with_stdin_file(
            &ctx.env_state,
            apply_cmd,
            stdin_file,
            None,
            Some(AUX_GIT_TIMEOUT),
        )
        .await
        .map_err(|err| err.message)?;
        if apply_out.timed_out || apply_out.stream_drain_timed_out || !apply_out.success {
            return Err(format!(
                "在隔离暂存区重演 stash^2 补丁失败：{}",
                sanitize_diagnostic(apply_out.stderr_lossy().trim())
            ));
        }
    }

    // 4. 从隔离 Index 读出三方应用后的精确预期 stage-0 `(mode, oid)` 映射
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let mut ls_cmd =
        build_isolated_odb_aux_git_command(runner, ctx, &temp_odb_dir, &ls_args, extra_envs)
            .map_err(|err| err.message)?;
    ls_cmd.env("GIT_INDEX_FILE", path_for_git_env(&temp_index_path));
    let ls_out = runner
        .run_command(ls_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
        .map_err(|err| err.message)?;
    if ls_out.timed_out || ls_out.stream_drain_timed_out || !ls_out.success {
        return Err(format!(
            "读取隔离暂存区模拟结果失败：{}",
            sanitize_diagnostic(ls_out.stderr_lossy().trim())
        ));
    }

    let mut stage0 = HashMap::new();
    let mut unmerged: HashSet<Vec<u8>> = HashSet::new();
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
        let path = rec[tab_idx + 1..].to_vec();
        if path.is_empty() {
            continue;
        }
        if stage == "0" {
            stage0.insert(path, (mode.to_string(), oid.to_ascii_lowercase()));
        } else {
            unmerged.insert(path);
        }
    }
    if !unmerged.is_empty() {
        return Err("隔离暂存区模拟结果包含未合并冲突条目".to_string());
    }
    Ok(stage0)
}
