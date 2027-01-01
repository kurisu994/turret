//! 稀疏检出（`SKIP_WORKTREE` / `core.sparseCheckout`）下 Stash Pop 写后工作区独有修改恢复完整性守卫（W3A-R7-P0-02）：
//! - 在全量检出创建的 Stash 中，若暂存修改位于稀疏检出范围内（如 `in/a`）而工作区独有修改位于稀疏检出范围外（如 `out/b`），
//!   Git 在 `stash apply --index` 中进入 `reset_tree(&index_tree, 0, 0)` 后会跳过将范围外修改物化到工作区的分支，
//!   导致 `git stash apply --index` 返回 0 且无冲突，却静默丢弃 `out/b` 的工作区独有修改；
//! - 本守卫在 Pop 自动 Drop 前纯只读核验所有受稀疏标志影响的目标路径是否已真实恢复到磁盘（或被正确删除），
//!   凡无法证明内容完整恢复者一律阻止 Drop 并保留原 Stash 备份。

use super::stash_apply_guard::{
    read_live_index_stage_entries_readonly, read_ls_tree_entries_map_readonly,
    StashApplyPreSpawnGuard,
};
use super::stash_save_evidence::{
    build_stash_hash_object_path_arg, compute_raw_blob_oid_hex,
    read_effective_core_filemode_readonly,
};
use super::wave3a_support::{
    expected_repo_oid_len, git_rel_bytes_to_worktree_path, is_valid_hex_oid,
};
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;

/// 核验单条常规文件在磁盘上的实际内容（兼容 CRLF / clean filter）与权限位是否匹配预期 `(mode, oid)`
#[allow(clippy::too_many_arguments)]
async fn verify_disk_regular_file_matches_expected_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_path: &[u8],
    expected_mode: &str,
    expected_oid: &str,
    core_filemode: bool,
    oid_hex_len: usize,
    extra_envs: &[(OsString, OsString)],
) -> Result<Result<(), String>, AppError> {
    let wt_root = ctx.worktree_root.clone();
    let raw_owned = raw_path.to_vec();
    let exp_mode_owned = expected_mode.to_string();
    let exp_oid_owned = expected_oid.to_string();
    let fast_check = tokio::task::spawn_blocking(move || -> Result<bool, String> {
        let full_path = git_rel_bytes_to_worktree_path(&wt_root, &raw_owned)
            .map_err(|reason| format!("无法解析工作区路径: {reason}"))?;
        let meta = match fs::symlink_metadata(&full_path) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Err("磁盘工作区未检出该文件".to_string());
            }
            Err(err) => {
                return Err(format!("读取磁盘元数据失败: {err}"));
            }
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err("磁盘条目不是常规文件".to_string());
        }
        if core_filemode {
            let expected_exec = exp_mode_owned == "100755";
            let actual_exec = platform::is_git_executable_mode(&meta);
            if actual_exec != expected_exec {
                return Err(format!(
                    "文件可执行位未匹配预期模式 {exp_mode_owned}"
                ));
            }
        }
        let bytes = fs::read(&full_path).map_err(|err| format!("读取磁盘文件内容失败: {err}"))?;
        let matched = compute_raw_blob_oid_hex(&bytes, oid_hex_len)
            .is_some_and(|oid| oid.eq_ignore_ascii_case(&exp_oid_owned));
        Ok(matched)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("核验稀疏工作区文件状态失败: {err}")))?;

    match fast_check {
        Ok(true) => return Ok(Ok(())),
        Err(reason) => return Ok(Err(reason)),
        Ok(false) => {}
    }

    // 原始字节不匹配时，再经只读 `git hash-object --path` 复核（兼容合法 CRLF / clean filter）
    let Ok(rel_buf) = platform::path_buf_from_raw_bytes(raw_path) else {
        return Ok(Err("无法转换原始路径字节进行 hash-object 核验".to_string()));
    };
    let rel_os = rel_buf.into_os_string();
    let path_flag = build_stash_hash_object_path_arg(raw_path, &rel_os);
    let ho_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("hash-object"),
        path_flag,
        OsString::from("--"),
        rel_os,
    ];
    let ho_cmd = build_readonly_aux_git_command(runner, ctx, &ho_args, extra_envs)?;
    let ho_out = runner
        .run_command(ho_cmd, None, Some(AUX_GIT_TIMEOUT))
        .await?;
    if ho_out.success && !ho_out.timed_out && !ho_out.stream_drain_timed_out {
        let actual_oid = ho_out.stdout_lossy().trim().to_ascii_lowercase();
        if is_valid_hex_oid(&actual_oid) && actual_oid.eq_ignore_ascii_case(expected_oid) {
            return Ok(Ok(()));
        }
    }
    Ok(Err(format!(
        "磁盘工作区内容与预期 blob {expected_oid} 不一致"
    )))
}

/// 核验单条符号链接在磁盘上的目标是否匹配预期 blob OID
async fn verify_disk_symlink_matches_expected_readonly(
    ctx: &WriteContext,
    raw_path: &[u8],
    expected_oid: &str,
    oid_hex_len: usize,
) -> Result<Result<(), String>, AppError> {
    let wt_root = ctx.worktree_root.clone();
    let raw_owned = raw_path.to_vec();
    let exp_oid_owned = expected_oid.to_string();
    tokio::task::spawn_blocking(move || {
        let full_path = git_rel_bytes_to_worktree_path(&wt_root, &raw_owned)
            .map_err(|reason| format!("无法解析工作区路径: {reason}"))?;
        let meta = match fs::symlink_metadata(&full_path) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Err("磁盘工作区未检出该符号链接".to_string());
            }
            Err(err) => {
                return Err(format!("读取符号链接元数据失败: {err}"));
            }
        };
        if !meta.file_type().is_symlink() {
            return Err("磁盘条目不是符号链接".to_string());
        }
        let target = fs::read_link(&full_path).map_err(|err| format!("读取符号链接目标失败: {err}"))?;
        let matched = compute_raw_blob_oid_hex(target.as_os_str().as_encoded_bytes(), oid_hex_len)
            .is_some_and(|oid| oid.eq_ignore_ascii_case(&exp_oid_owned));
        if matched {
            Ok(())
        } else {
            Err("磁盘符号链接目标与预期内容不一致".to_string())
        }
    })
    .await
    .map_err(|err| AppError::internal_error(format!("核验稀疏工作区符号链接失败: {err}")))
}

/// 核验单条路径在磁盘工作区是否存在
async fn disk_entry_exists_readonly(ctx: &WriteContext, raw_path: &[u8]) -> Result<Result<bool, String>, AppError> {
    let wt_root = ctx.worktree_root.clone();
    let raw_owned = raw_path.to_vec();
    tokio::task::spawn_blocking(move || {
        let full_path = git_rel_bytes_to_worktree_path(&wt_root, &raw_owned)
            .map_err(|reason| format!("无法解析工作区路径: {reason}"))?;
        match fs::symlink_metadata(&full_path) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(err) => Err(format!("探测磁盘路径存在性失败: {err}")),
        }
    })
    .await
    .map_err(|err| AppError::internal_error(format!("检查稀疏工作区路径存在性失败: {err}")))
}

/// Pop 在稀疏检出（`core.sparseCheckout=true` 或存在 `CE_SKIP_WORKTREE` 条目）且 Apply 干净无冲突后、
/// 执行自动 Drop 前，纯只读验证所有受稀疏影响的工作区修改（尤其是工作区独有修改 `stash^2 -> stash`）均已完整恢复（W3A-R7-P0-02）：
/// - 返回 `Ok(Ok(()))` 表示已实证完整恢复，允许安全 Drop；
/// - 返回 `Ok(Err(mismatches))` 表示一条或多条稀疏路径未完整恢复，必须跳过 Drop 并保留原 Stash；
/// - 返回 `Err(err)` 表示只读核验失败（fail-closed，同样必须跳过 Drop 并保留原 Stash）。
pub(super) async fn verify_sparse_stash_worktree_restore_after_apply(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    expected_stash_oid_lower: &str,
    restore_index: bool,
    apply_guard: &StashApplyPreSpawnGuard,
    extra_envs: &[(OsString, OsString)],
) -> Result<Result<(), Vec<String>>, AppError> {
    let post_index = read_live_index_stage_entries_readonly(runner, ctx, false, extra_envs).await?;
    let sparse_relevant = apply_guard.sparse_checkout_active
        || !apply_guard.pre_apply_skip_worktree_paths.is_empty()
        || !post_index.skip_worktree_paths.is_empty();
    if !sparse_relevant {
        return Ok(Ok(()));
    }

    let core_filemode =
        read_effective_core_filemode_readonly(runner, ctx, false, extra_envs).await?;
    let oid_hex_len = expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir);

    let stash_wt_tree =
        read_ls_tree_entries_map_readonly(runner, ctx, expected_stash_oid_lower, extra_envs)
            .await?;
    let p1_tree =
        read_ls_tree_entries_map_readonly(runner, ctx, &apply_guard.stash_p1_oid, extra_envs)
            .await?;
    let p2_tree: HashMap<Vec<u8>, (String, String)> = match apply_guard.stash_p2_oid.as_deref() {
        Some(p2_oid) => read_ls_tree_entries_map_readonly(runner, ctx, p2_oid, extra_envs).await?,
        None => p1_tree.clone(),
    };
    let p3_tree: HashMap<Vec<u8>, (String, String)> = match apply_guard.stash_p3_oid.as_deref() {
        Some(p3_oid) => read_ls_tree_entries_map_readonly(runner, ctx, p3_oid, extra_envs).await?,
        None => HashMap::new(),
    };

    // 1. 收集所有工作区独有变更路径（`p2 -> stash` 差异）与受稀疏标志影响的全部 `p1 -> stash` 变更路径
    let mut wt_only_paths: BTreeSet<Vec<u8>> = BTreeSet::new();
    for path in stash_wt_tree.keys().chain(p2_tree.keys()) {
        if stash_wt_tree.get(path) != p2_tree.get(path) {
            wt_only_paths.insert(path.clone());
        }
    }

    let mut tracked_paths_to_verify: BTreeSet<Vec<u8>> = BTreeSet::new();
    for path in &wt_only_paths {
        let touched_sparse = apply_guard.sparse_checkout_active
            || apply_guard.pre_apply_skip_worktree_paths.contains(path)
            || post_index.skip_worktree_paths.contains(path);
        if touched_sparse {
            tracked_paths_to_verify.insert(path.clone());
        }
    }
    for path in stash_wt_tree.keys().chain(p1_tree.keys()) {
        if stash_wt_tree.get(path) != p1_tree.get(path) {
            let touched_sparse = apply_guard.pre_apply_skip_worktree_paths.contains(path)
                || post_index.skip_worktree_paths.contains(path);
            if touched_sparse {
                tracked_paths_to_verify.insert(path.clone());
            }
        }
    }

    let mut mismatches: Vec<String> = Vec::new();

    // 2. 逐条核验受稀疏影响的已跟踪变更路径
    for raw_path in tracked_paths_to_verify {
        let display = String::from_utf8_lossy(&raw_path).into_owned();
        if post_index.unmerged.contains(&raw_path) {
            mismatches.push(format!("{display}（写后暂存区存在未合并冲突条目）"));
            continue;
        }

        let is_wt_only = wt_only_paths.contains(&raw_path);
        let pre_matches_p1 =
            apply_guard.pre_apply_index_entries.get(&raw_path) == p1_tree.get(&raw_path);

        let expected_wt: Option<&(String, String)> = if pre_matches_p1 {
            stash_wt_tree.get(&raw_path)
        } else {
            let Some(ref sim_tree) = apply_guard.simulated_merge_result_entries else {
                mismatches.push(format!(
                    "{display}（稀疏检出三方合并缺少隔离预期结果树，无法证明内容完整恢复）"
                ));
                continue;
            };
            sim_tree.get(&raw_path)
        };

        match expected_wt {
            Some((exp_mode, exp_oid)) => {
                if exp_mode == "160000" {
                    if post_index.stage0.get(&raw_path) != Some(&(exp_mode.clone(), exp_oid.clone()))
                    {
                        mismatches.push(format!(
                            "{display}（稀疏检出下子模块 gitlink 未恢复至预期提交 {exp_oid}）"
                        ));
                    }
                    continue;
                }

                let exists_res = disk_entry_exists_readonly(ctx, &raw_path).await?;
                match exists_res {
                    Ok(false) => {
                        // 磁盘未检出：
                        // - 若属于工作区独有修改（`p2 -> stash`），该内容必然丢失或未恢复到工作区！
                        // - 若非工作区独有修改，只有在 `restoreIndex=true` 且写后 Index 精确匹配预期 `(mode, oid)` 时才未丢失内容。
                        let preserved_in_index = restore_index
                            && !is_wt_only
                            && post_index.stage0.get(&raw_path)
                                == Some(&(exp_mode.clone(), exp_oid.clone()));
                        if !preserved_in_index {
                            mismatches.push(format!(
                                "{display}（稀疏检出下工作区未检出该文件且独有修改未完整恢复，已禁止自动删除 Stash）"
                            ));
                        }
                    }
                    Err(reason) => {
                        mismatches.push(format!("{display}（{reason}）"));
                    }
                    Ok(true) => {
                        let verify_res = if exp_mode == "120000" {
                            verify_disk_symlink_matches_expected_readonly(
                                ctx,
                                &raw_path,
                                exp_oid,
                                oid_hex_len,
                            )
                            .await?
                        } else {
                            verify_disk_regular_file_matches_expected_readonly(
                                runner,
                                ctx,
                                &raw_path,
                                exp_mode,
                                exp_oid,
                                core_filemode,
                                oid_hex_len,
                                extra_envs,
                            )
                            .await?
                        };
                        if let Err(reason) = verify_res {
                            mismatches.push(format!("{display}（{reason}）"));
                        }
                    }
                }
            }
            None => {
                // 预期该路径已被删除：磁盘不得仍存在；且若原本仅存在于 Index 且带 SKIP_WORKTREE，写后 Index 不得仍保留旧条目
                match disk_entry_exists_readonly(ctx, &raw_path).await? {
                    Ok(true) => {
                        mismatches.push(format!("{display}（稀疏检出下预期删除的文件仍残留在工作区）"));
                    }
                    Err(reason) => {
                        mismatches.push(format!("{display}（{reason}）"));
                    }
                    Ok(false) => {
                        if post_index.skip_worktree_paths.contains(&raw_path)
                            && post_index.stage0.contains_key(&raw_path)
                        {
                            mismatches.push(format!(
                                "{display}（稀疏检出下文件删除变更未生效，暂存区仍保留带 SKIP_WORKTREE 的旧条目）"
                            ));
                        }
                    }
                }
            }
        }
    }

    // 3. 若 Stash 含第三父未跟踪文件，确保每个未跟踪文件均已在工作区真实落盘
    for (raw_path, (exp_mode, exp_oid)) in p3_tree {
        let display = String::from_utf8_lossy(&raw_path).into_owned();
        let verify_res = if exp_mode == "120000" {
            verify_disk_symlink_matches_expected_readonly(ctx, &raw_path, &exp_oid, oid_hex_len)
                .await?
        } else {
            verify_disk_regular_file_matches_expected_readonly(
                runner,
                ctx,
                &raw_path,
                &exp_mode,
                &exp_oid,
                core_filemode,
                oid_hex_len,
                extra_envs,
            )
            .await?
        };
        if let Err(reason) = verify_res {
            mismatches.push(format!("{display}（未跟踪文件未完整恢复：{reason}）"));
        }
    }

    if mismatches.is_empty() {
        Ok(Ok(()))
    } else {
        Ok(Err(mismatches))
    }
}
