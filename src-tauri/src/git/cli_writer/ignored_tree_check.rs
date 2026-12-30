//! 忽略保护路径的隔离 ODB 合并树校验，确保写操作不会覆盖被忽略的工作区内容。

use super::branch_ref_check::{is_commit_ancestor, resolve_commit_oid_cancellable};
use super::ignored_worktree::IgnoredWorktreePaths;
use super::stage_state::insert_parent_dir_prefixes;
use super::write_errors::classify_git_write_error;
use super::write_support::{build_readonly_aux_git_command, path_for_git_env};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

/// 忽略文件保护的整合模式：携带 Fetch/操作前最新核验过的 `HEAD` 与实际合并/变基策略选项（RES-R2-P0-02）
#[derive(Debug, Clone)]
pub(super) enum IgnoredProtectionMode {
    Merge {
        head_oid: Option<String>,
        allow_fast_forward: bool,
    },
    Rebase {
        head_oid: Option<String>,
        rebase_merges: bool,
    },
}

/// 判定字符串是否为合法 Git 对象十六进制 OID（40 位 SHA-1 或 64 位 SHA-256）
pub(super) fn is_valid_git_oid_hex(text: &str) -> bool {
    (text.len() == 40 || text.len() == 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 构造在隔离临时对象库（`GIT_OBJECT_DIRECTORY`）下执行的辅助只读 Git 命令：
/// 将真实仓库 `common_dir/objects`（及 `info/alternates` 中已有备选库）挂载为 `GIT_ALTERNATE_OBJECT_DIRECTORIES`，
/// 确保 `git merge-tree --write-tree` 产出的临时树对象绝不写入真实仓库的 `.git/objects`、`.git/index` 或工作树。
fn build_isolated_odb_aux_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    let mut alternates: Vec<PathBuf> = vec![ctx.common_dir.join("objects")];
    let alternates_file = ctx
        .common_dir
        .join("objects")
        .join("info")
        .join("alternates");
    if let Ok(raw) = fs::read_to_string(&alternates_file) {
        let base_obj_dir = ctx.common_dir.join("objects");
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let alt_path = Path::new(trimmed);
            let resolved = if alt_path.is_absolute() {
                alt_path.to_path_buf()
            } else {
                base_obj_dir.join(alt_path)
            };
            alternates.push(resolved);
        }
    }
    let joined_alternates = std::env::join_paths(&alternates).map_err(|err| {
        AppError::io_error(format!(
            "Failed joining GIT_ALTERNATE_OBJECT_DIRECTORIES for isolated merge-tree check: {err}"
        ))
    })?;
    let mut cmd = build_readonly_aux_git_command(runner, ctx, args, extra_envs)?;
    cmd.env("GIT_OBJECT_DIRECTORY", path_for_git_env(temp_odb_dir));
    cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", joined_alternates);
    Ok(cmd)
}

/// 构造“合并/变基实际输出路径无法可靠判定”时的保守拒绝错误（RES-R2-P0-02）
fn make_ignored_protection_unverifiable_error(
    ctx: &WriteContext,
    op_label: &str,
    detail: &str,
) -> AppError {
    AppError::repo_conflict(
        format!(
            "当前工作区存在被忽略的本地文件或目录，且无法可靠判定 {op_label} 最终写入工作树的全部输出路径（{detail}），已保守中止以保护本地改动"
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "ignored_protection_output_paths_unverifiable",
        "operation": op_label,
    }))
    .sanitize()
}

/// 扫描指定树或提交 OID 的全部文件、链接与目录条目，并将与工作区被忽略文件/目录碰撞的路径写入 `conflicts`
#[allow(clippy::too_many_arguments)]
async fn scan_tree_oid_against_ignored(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    isolated_odb_dir: Option<&Path>,
    tree_or_commit_oid: &str,
    ignored: &IgnoredWorktreePaths,
    conflicts: &mut BTreeSet<String>,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let tree_args = [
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
    let tree_cmd = match isolated_odb_dir {
        Some(odb) => build_isolated_odb_aux_git_command(runner, ctx, odb, &tree_args, extra_envs)?,
        None => build_readonly_aux_git_command(runner, ctx, &tree_args, extra_envs)?,
    };
    let tree_out = runner
        .run_command(tree_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if tree_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git ls-tree ignored conflict probe cancelled",
            None,
            None,
        ));
    }
    if !tree_out.success {
        if isolated_odb_dir.is_some() {
            return Err(make_ignored_protection_unverifiable_error(
                ctx,
                op_label,
                &format!(
                    "git ls-tree failed on simulated merge tree ({})",
                    sanitize_diagnostic(tree_out.stderr_lossy().trim())
                ),
            ));
        }
        return Err(classify_git_write_error(
            &tree_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-tree -r -t",
        ));
    }
    for record in tree_out.stdout.split(|&b| b == 0) {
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
            if ignored.conflicts_with_target_dir(&ctx.worktree_root, path) {
                conflicts.insert(String::from_utf8_lossy(path).into_owned());
            }
        } else if ignored.conflicts_with_target_file(&ctx.worktree_root, path) {
            conflicts.insert(String::from_utf8_lossy(path).into_owned());
        }
    }
    Ok(())
}

/// 在隔离临时对象库内运行 `git merge-tree --write-tree --no-messages --name-only -z`，
/// 精准覆盖 `merge-ort` 目录改名（directory renames）等算法生成的最终输出路径与冲突输出路径；
/// 若命令失败或无法解析合法合并树 OID 则保守拒绝，返回 `(result_tree_oid, had_conflict)`。
#[allow(clippy::too_many_arguments)]
async fn run_isolated_merge_tree_check(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    merge_base_oid: Option<&str>,
    branch1_oid: &str,
    branch2_oid: &str,
    ignored: &IgnoredWorktreePaths,
    conflicts: &mut BTreeSet<String>,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(String, bool), AppError> {
    let mut args = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("merge-tree"),
        OsString::from("--write-tree"),
        OsString::from("--no-messages"),
        OsString::from("--name-only"),
        OsString::from("-z"),
    ];
    if let Some(base) = merge_base_oid {
        args.push(OsString::from(format!("--merge-base={base}")));
    }
    args.push(OsString::from(branch1_oid));
    args.push(OsString::from(branch2_oid));

    let cmd = build_isolated_odb_aux_git_command(runner, ctx, temp_odb_dir, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git merge-tree ignored conflict probe cancelled",
            None,
            None,
        ));
    }
    if output.timed_out {
        return Err(make_ignored_protection_unverifiable_error(
            ctx,
            op_label,
            "git merge-tree timed out",
        ));
    }
    let had_conflict = match output.status_code {
        Some(0) => false,
        Some(1) => true,
        other => {
            return Err(make_ignored_protection_unverifiable_error(
                ctx,
                op_label,
                &format!(
                    "git merge-tree exited with {:?}: {}",
                    other,
                    sanitize_diagnostic(output.stderr_lossy().trim())
                ),
            ));
        }
    };

    let mut segments = output.stdout.split(|&b| b == 0);
    let raw_tree_oid = segments.next().unwrap_or_default();
    let tree_oid_str = std::str::from_utf8(raw_tree_oid)
        .ok()
        .map(str::trim)
        .unwrap_or_default();
    if !is_valid_git_oid_hex(tree_oid_str) {
        return Err(make_ignored_protection_unverifiable_error(
            ctx,
            op_label,
            "git merge-tree did not emit a valid result tree OID",
        ));
    }

    // 检查所有冲突输出路径及其父目录前缀
    let mut conflict_parents: HashSet<Vec<u8>> = HashSet::new();
    for path in segments {
        if path.is_empty() {
            continue;
        }
        if ignored.conflicts_with_target_file(&ctx.worktree_root, path) {
            conflicts.insert(String::from_utf8_lossy(path).into_owned());
        }
        insert_parent_dir_prefixes(path, &mut conflict_parents);
    }
    for parent_dir in conflict_parents {
        if ignored.conflicts_with_target_dir(&ctx.worktree_root, &parent_dir) {
            conflicts.insert(String::from_utf8_lossy(&parent_dir).into_owned());
        }
    }

    // 检查 `merge-ort` 产出的完整合并树（精准捕获 directory renames 落地的新路径，如 old/ -> new/ 且对端新增 old/x -> new/x）
    scan_tree_oid_against_ignored(
        runner,
        ctx,
        Some(temp_odb_dir),
        tree_oid_str,
        ignored,
        conflicts,
        op_label,
        extra_envs,
    )
    .await?;

    Ok((tree_oid_str.to_string(), had_conflict))
}

/// 核验指定目标提交及合并/变基实际算法输出路径不会覆盖工作区任何被忽略本地文件或目录，
/// 完整覆盖根级文件、嵌套目录文件、末尾换行原始字节文件名、大小写/文件系统别名、文件/目录同名碰撞、
/// 非快进合并目录改名（directory renames）与 Rebase 逐提交重放输出路径；无法可靠判定时保守拒绝（RES-R1-P0-02 / RES-R2-P0-02）
pub(super) async fn verify_ignored_worktree_safe_for_operation(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    ignored: &IgnoredWorktreePaths,
    target_commit_oid: &str,
    mode: &IgnoredProtectionMode,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    if ignored.is_empty() {
        return Ok(());
    }

    let mut conflicts: BTreeSet<String> = BTreeSet::new();

    // 1. 扫描目标提交完整树（包含所有文件、符号链接与目录 tree 条目）
    scan_tree_oid_against_ignored(
        runner,
        ctx,
        None,
        target_commit_oid,
        ignored,
        &mut conflicts,
        op_label,
        extra_envs,
    )
    .await?;

    // 2. 按合并/变基模式检查实际输出树与中间路径，覆盖 directory renames 等合并算法派生输出路径
    match mode {
        IgnoredProtectionMode::Merge {
            head_oid,
            allow_fast_forward,
        } => {
            if let Some(head) = head_oid.as_deref() {
                if head != target_commit_oid {
                    let target_already_in_head =
                        is_commit_ancestor(runner, ctx, target_commit_oid, head, extra_envs)
                            .await?;
                    if !target_already_in_head {
                        let can_ff = if *allow_fast_forward {
                            is_commit_ancestor(runner, ctx, head, target_commit_oid, extra_envs)
                                .await?
                        } else {
                            false
                        };
                        if !can_ff {
                            // NARROW-P0-04：核验当前 `HEAD` 仍精确指向 `head` 后向 `merge-tree` 第一侧传字面量 `"HEAD"`，
                            // 确保文件/目录冲突重命名落点（如 `d~HEAD`）与真实 `git merge -- <target_commit_oid>` 完全一致
                            let live_head =
                                resolve_commit_oid_cancellable(runner, ctx, "HEAD", extra_envs)
                                    .await?;
                            if live_head.as_deref() != Some(head) {
                                return Err(AppError::stale_state(
                                    "合并推演前检测到 HEAD 已发生外部漂移，已中止合并保护推演",
                                    Some(ctx.operation_id.clone()),
                                    Some(ctx.base_state_version),
                                    Some(ctx.base_index_version),
                                )
                                .with_sanitized_details(serde_json::json!({
                                    "reason": "merge_head_drifted_before_simulation",
                                })));
                            }
                            let temp_odb =
                                ExclusiveTempDir::new("turret-merge-tree-odb").map_err(|err| {
                                    make_ignored_protection_unverifiable_error(
                                        ctx,
                                        op_label,
                                        &format!("failed creating isolated odb dir: {err}"),
                                    )
                                })?;
                            let _ = run_isolated_merge_tree_check(
                                runner,
                                ctx,
                                temp_odb.path(),
                                None,
                                "HEAD",
                                target_commit_oid,
                                ignored,
                                &mut conflicts,
                                op_label,
                                extra_envs,
                            )
                            .await?;
                        }
                    }
                }
            }
        }
        IgnoredProtectionMode::Rebase {
            head_oid,
            rebase_merges,
        } => {
            // 2a. 保留对 `<onto>..HEAD` 历史触及路径与父目录的完整扫描（拦截先增后删等中间历史路径）
            let range = format!("{target_commit_oid}..HEAD");
            let log_args = [
                OsString::from("--no-optional-locks"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("log"),
                OsString::from("-m"),
                OsString::from("--format="),
                OsString::from("--name-only"),
                OsString::from("-z"),
                OsString::from(&range),
            ];
            let log_cmd = build_readonly_aux_git_command(runner, ctx, &log_args, extra_envs)?;
            let log_out = runner
                .run_command(log_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
                .await?;
            if log_out.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id.clone()),
                    "git log ignored conflict probe cancelled",
                    None,
                    None,
                ));
            }
            if !log_out.success {
                return Err(classify_git_write_error(
                    &log_out,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    "git log (ignored replay protection)",
                ));
            }
            let mut replay_parents: HashSet<Vec<u8>> = HashSet::new();
            for path in log_out.stdout.split(|&b| b == 0) {
                if path.is_empty() {
                    continue;
                }
                if ignored.conflicts_with_target_file(&ctx.worktree_root, path) {
                    conflicts.insert(String::from_utf8_lossy(path).into_owned());
                }
                insert_parent_dir_prefixes(path, &mut replay_parents);
            }
            for parent_dir in replay_parents {
                if ignored.conflicts_with_target_dir(&ctx.worktree_root, &parent_dir) {
                    conflicts.insert(String::from_utf8_lossy(&parent_dir).into_owned());
                }
            }

            // 2b. 逐提交在隔离对象库内执行 `merge-tree --merge-base=<parent>` 覆盖 Rebase 重放期间的目录改名等派生输出路径；
            //     对 `rebase_merges` 多父提交、无父根提交或超长重放队列等无法可靠判定输出路径的场景保守拒绝
            if let Some(head) = head_oid.as_deref() {
                if head != target_commit_oid {
                    let head_in_target =
                        is_commit_ancestor(runner, ctx, head, target_commit_oid, extra_envs)
                            .await?;
                    let target_in_head =
                        is_commit_ancestor(runner, ctx, target_commit_oid, head, extra_envs)
                            .await?;
                    if !head_in_target && !target_in_head {
                        let mut rev_args = vec![
                            OsString::from("--no-optional-locks"),
                            OsString::from("rev-list"),
                            OsString::from("--reverse"),
                            OsString::from("--parents"),
                        ];
                        if !*rebase_merges {
                            rev_args.push(OsString::from("--no-merges"));
                        }
                        rev_args.push(OsString::from(format!("{target_commit_oid}..{head}")));
                        let rev_cmd =
                            build_readonly_aux_git_command(runner, ctx, &rev_args, extra_envs)?;
                        let rev_out = runner
                            .run_command(rev_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
                            .await?;
                        if rev_out.cancelled {
                            return Err(AppError::cancelled(
                                Some(ctx.operation_id.clone()),
                                "git rev-list ignored conflict probe cancelled",
                                None,
                                None,
                            ));
                        }
                        if !rev_out.success {
                            return Err(make_ignored_protection_unverifiable_error(
                                ctx,
                                op_label,
                                &format!(
                                    "git rev-list failed: {}",
                                    sanitize_diagnostic(rev_out.stderr_lossy().trim())
                                ),
                            ));
                        }

                        const MAX_REBASE_SIMULATION_STEPS: usize = 256;
                        let mut replay_steps: Vec<(String, String)> = Vec::new();
                        for line in rev_out.stdout_lossy().lines() {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let mut parts = trimmed.split_whitespace();
                            let Some(commit_oid) = parts.next() else {
                                continue;
                            };
                            let parents: Vec<&str> = parts.collect();
                            if !is_valid_git_oid_hex(commit_oid)
                                || parents.len() != 1
                                || !is_valid_git_oid_hex(parents[0])
                            {
                                return Err(make_ignored_protection_unverifiable_error(
                                    ctx,
                                    op_label,
                                    "rebase contains root or multi-parent merge commits whose replayed output paths cannot be reliably verified",
                                ));
                            }
                            replay_steps.push((commit_oid.to_string(), parents[0].to_string()));
                            if replay_steps.len() > MAX_REBASE_SIMULATION_STEPS {
                                return Err(make_ignored_protection_unverifiable_error(
                                    ctx,
                                    op_label,
                                    "rebase replay depth exceeds bounded verification limit",
                                ));
                            }
                        }

                        if !replay_steps.is_empty() {
                            let temp_odb = ExclusiveTempDir::new("turret-rebase-merge-tree-odb")
                                .map_err(|err| {
                                    make_ignored_protection_unverifiable_error(
                                        ctx,
                                        op_label,
                                        &format!("failed creating isolated odb dir: {err}"),
                                    )
                                })?;
                            let mut current_tree = target_commit_oid.to_string();
                            for (commit_oid, parent_oid) in &replay_steps {
                                let (next_tree, had_conflict) = run_isolated_merge_tree_check(
                                    runner,
                                    ctx,
                                    temp_odb.path(),
                                    Some(parent_oid),
                                    &current_tree,
                                    commit_oid,
                                    ignored,
                                    &mut conflicts,
                                    op_label,
                                    extra_envs,
                                )
                                .await?;
                                if had_conflict {
                                    // NARROW-P0-04：工作区存在被忽略文件且重放步骤发生合并冲突时，真实 rebase 冲突文件重命名侧名
                                    // 及后续重放结果无法完全确定；若尚未命中明确冲突路径则保守拒绝
                                    if conflicts.is_empty() {
                                        return Err(make_ignored_protection_unverifiable_error(
                                            ctx,
                                            op_label,
                                            "rebase replay encountered merge conflict while ignored files exist in worktree",
                                        ));
                                    }
                                    break;
                                }
                                current_tree = next_tree;
                            }
                        }
                    }
                }
            }
        }
    }

    if !conflicts.is_empty() {
        let conflicting_paths: Vec<String> = conflicts.into_iter().collect();
        let preview = conflicting_paths
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "执行 {op_label} 将覆盖本地被忽略的未跟踪文件或目录（{preview}），已中止写入以保护本地改动"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "local_changes_would_be_overwritten",
            "operation": op_label,
            "conflictingPaths": conflicting_paths,
        }))
        .sanitize());
    }

    Ok(())
}
