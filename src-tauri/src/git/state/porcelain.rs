//! 只读 git status 摘要解析。

use super::{
    build_isolated_readonly_git_command, run_std_command_with_timeout_cancellable,
    PorcelainStatusSummary, RepoGitPaths, GIT_READONLY_PROBE_TIMEOUT,
};
use crate::env_fix::{CancellationToken, EnvFixState};
use crate::ipc::AppError;
use crate::platform::GitRawPath;
use std::ffi::OsString;

/// 执行无锁只读 `git status --porcelain=v1 -z -uall` 获取工作区与暂存区摘要（支持可选取消令牌，P1-R5-07）
pub(super) fn run_readonly_porcelain_status(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<PorcelainStatusSummary, AppError> {
    let worktree_root = &paths.worktree_root;
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("git status in {} cancelled", worktree_root.display()),
            None,
            None,
        ));
    }
    let cmd = build_isolated_readonly_git_command(
        paths,
        env_state,
        extra_envs,
        &[
            "--no-optional-locks",
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
        ],
    )?;
    let output = run_std_command_with_timeout_cancellable(
        cmd,
        GIT_READONLY_PROBE_TIMEOUT,
        cancel,
        &format!("git status in {}", worktree_root.display()),
    )?;

    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("git status in {} cancelled", worktree_root.display()),
            None,
            None,
        ));
    }

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(AppError::git_error(
            format!("git status failed in {}", worktree_root.display()),
            output.status.code(),
            Some(stderr),
            None,
            None,
            None,
        ));
    }

    super::parse_porcelain_z(&output.stdout)
}

/// 解析 `git status --porcelain=v1 -z` 原始字节流（保留原始字节排序与去重，正确消费 `R`/`C` 双 NUL 原路径）
pub(super) fn parse_porcelain_z_impl(stdout: &[u8]) -> Result<PorcelainStatusSummary, AppError> {
    let mut summary = PorcelainStatusSummary::default();
    let mut raw_conflicted_paths: Vec<Vec<u8>> = Vec::new();
    let mut records = stdout.split(|&byte| byte == 0);

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(AppError::git_error(
                "Malformed git status --porcelain=v1 -z record",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let x = record[0] as char;
        let y = record[1] as char;
        let raw_path = &record[3..];

        // `R`（重命名）与 `C`（复制）在 `-z` 模式下会在当前路径后紧跟一个 `\0` 分隔的原路径记录
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            let _orig_path = records.next();
        }

        let is_unmerged = x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D');
        if is_unmerged {
            raw_conflicted_paths.push(raw_path.to_vec());
        } else {
            if x != ' ' && x != '?' && x != '!' {
                summary.has_staged_changes = true;
            }
            if y != ' ' && y != '!' {
                summary.has_unstaged_changes = true;
            }
        }
    }

    raw_conflicted_paths.sort();
    raw_conflicted_paths.dedup();
    summary.conflict_raw_paths = raw_conflicted_paths
        .iter()
        .map(|bytes| GitRawPath::from_bytes(bytes))
        .collect();
    summary.conflicted_paths = raw_conflicted_paths
        .into_iter()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .collect();
    Ok(summary)
}
