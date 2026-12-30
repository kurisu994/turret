//! 暂存路径校验结果、HEAD/Index 权威状态、冲突上下文与暂存重命名对的只读采集。

use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform::ExclusiveTempDir;
use crate::repo_manager::WriteContext;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(super) struct ValidatedWritePath {
    pub(super) raw_bytes: Vec<u8>,
    pub(super) rel_path: PathBuf,
}

#[derive(Debug, Default)]
pub(super) struct AuthoritativeIndexState {
    /// 精确 Index 路径 -> 是否存在非 gitlink（mode != 0o160000）的常规文件或符号链接条目
    pub(super) exact_entries: HashMap<Vec<u8>, bool>,
    /// Index 中全部祖先目录前缀（不含尾部 `/`） -> 该前缀下所有唯一已追踪子项的原始字节路径
    pub(super) dir_prefix_descendants: HashMap<Vec<u8>, Vec<Vec<u8>>>,
}

impl AuthoritativeIndexState {
    pub(super) fn has_dir_prefix(&self, path: &[u8]) -> bool {
        self.dir_prefix_descendants.contains_key(path)
    }
}

#[derive(Debug, Clone)]
pub(super) struct StageConflictContext {
    pub(super) operation_id: String,
    pub(super) base_state_version: u64,
    pub(super) base_index_version: u64,
}

#[derive(Debug, Default)]
pub(super) struct AuthoritativeHeadTreeState {
    pub(super) exact_entries: HashSet<Vec<u8>>,
    pub(super) dir_prefixes: HashSet<Vec<u8>>,
}

#[derive(Debug, Default)]
pub(super) struct StagePathPlan {
    pub(super) force_remove_paths: Vec<Vec<u8>>,
    pub(super) add_paths: Vec<Vec<u8>>,
}

pub(super) struct NulPathFileGuard {
    pub(super) _dir: ExclusiveTempDir,
    pub(super) file_path: PathBuf,
}

impl NulPathFileGuard {
    pub(super) fn file_path(&self) -> &Path {
        &self.file_path
    }
}

pub(super) fn insert_parent_dir_prefixes(raw_path: &[u8], prefixes: &mut HashSet<Vec<u8>>) {
    for (idx, &b) in raw_path.iter().enumerate() {
        if b == b'/' && idx > 0 {
            prefixes.insert(raw_path[..idx].to_vec());
        }
    }
}

fn insert_parent_dir_descendants(
    raw_path: &[u8],
    descendants: &mut HashMap<Vec<u8>, Vec<Vec<u8>>>,
) {
    for (idx, &b) in raw_path.iter().enumerate() {
        if b == b'/' && idx > 0 {
            descendants
                .entry(raw_path[..idx].to_vec())
                .or_default()
                .push(raw_path.to_vec());
        }
    }
}

fn parse_ls_files_stage_z(stdout: &[u8]) -> Result<AuthoritativeIndexState, AppError> {
    let mut state = AuthoritativeIndexState::default();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_idx) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-files -s -z record while verifying index paths",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta = &record[..tab_idx];
        let raw_path = &record[tab_idx + 1..];
        if raw_path.is_empty() {
            continue;
        }
        let mode_bytes = meta.split(|&b| b == b' ').next().unwrap_or_default();
        let mode_str = std::str::from_utf8(mode_bytes).map_err(|_| {
            AppError::git_error(
                "Non-UTF8 file mode in git ls-files -s -z output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
            AppError::git_error(
                format!("Invalid octal file mode '{mode_str}' in git ls-files -s -z output"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let is_non_gitlink = mode != 0o160000;
        let is_first_seen = !state.exact_entries.contains_key(raw_path);
        if is_first_seen {
            insert_parent_dir_descendants(raw_path, &mut state.dir_prefix_descendants);
        }
        state
            .exact_entries
            .entry(raw_path.to_vec())
            .and_modify(|v| *v |= is_non_gitlink)
            .or_insert(is_non_gitlink);
    }
    Ok(state)
}

pub(super) async fn read_authoritative_index_state(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<AuthoritativeIndexState, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-files"),
        OsString::from("-s"),
        OsString::from("-z"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git ls-files cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files",
        ));
    }
    parse_ls_files_stage_z(&output.stdout)
}

pub(super) async fn read_authoritative_head_tree_state(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    head_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<AuthoritativeHeadTreeState, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(head_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git ls-tree cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-tree",
        ));
    }
    let mut state = AuthoritativeHeadTreeState::default();
    for record in output.stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        insert_parent_dir_prefixes(record, &mut state.dir_prefixes);
        state.exact_entries.insert(record.to_vec());
    }
    Ok(state)
}

/// 解析 `git diff --cached --name-status -M --diff-filter=R -z` 输出为 `(old_path, new_path)` 原始字节对
fn parse_staged_rename_pairs_z(stdout: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    let mut pairs = Vec::new();
    let mut idx = 0usize;
    while idx < parts.len() {
        let status = parts[idx];
        idx += 1;
        if status.is_empty() {
            continue;
        }
        if status.starts_with(b"R") {
            if idx + 1 >= parts.len() {
                break;
            }
            let old_path = parts[idx];
            let new_path = parts[idx + 1];
            idx += 2;
            if !old_path.is_empty() && !new_path.is_empty() && old_path != new_path {
                pairs.push((old_path.to_vec(), new_path.to_vec()));
            }
        } else if status.starts_with(b"C") {
            if idx + 1 >= parts.len() {
                break;
            }
            idx += 2;
        } else {
            if idx >= parts.len() {
                break;
            }
            idx += 1;
        }
    }
    pairs
}

/// 纯只读探测当前权威 Index 相对 HEAD 已暂存的重命名路径对 `(old_path, new_path)`
pub(super) async fn read_authoritative_staged_rename_pairs(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    head_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<(Vec<u8>, Vec<u8>)>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("diff.renames=true"),
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("--name-status"),
        OsString::from("-M"),
        OsString::from("--diff-filter=R"),
        OsString::from("-z"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(head_oid),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git diff --cached rename detection cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git diff --cached --name-status",
        ));
    }
    Ok(parse_staged_rename_pairs_z(&output.stdout))
}
