//! 远端、上游跟踪关系与 ahead/behind 计算。

use super::{run_readonly_git, GitRepoBinding, READONLY_GIT_TIMEOUT};
use crate::env_fix::ProcessRunner;
use crate::git::cli_writer::{
    parse_remote_fetch_refspecs_from_config_null,
    resolve_unique_tracking_target_from_fetch_refspecs,
};
use crate::ipc::AppError;
use crate::ipc::RefAheadBehind;
use crate::ipc::MAX_JS_SAFE_INT;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

/// 读取 `FETCH_HEAD` 最后修改时间戳（毫秒，兼容 linked worktree 与主 `.git` 目录）
pub(super) fn read_fetch_head_timestamp_ms(git_dir: &Path, common_dir: &Path) -> Option<u64> {
    let mut best: Option<u64> = None;
    let candidates: Vec<PathBuf> = if common_dir != git_dir {
        vec![git_dir.join("FETCH_HEAD"), common_dir.join("FETCH_HEAD")]
    } else {
        vec![git_dir.join("FETCH_HEAD")]
    };

    for path in candidates {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(ms) = meta
            .modified()
            .ok()
            .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
            .map(|dur| {
                u64::try_from(dur.as_millis())
                    .unwrap_or(u64::MAX)
                    .min(MAX_JS_SAFE_INT)
            })
        else {
            continue;
        };
        best = Some(best.map_or(ms, |cur| cur.max(ms)));
    }
    best
}

/// 纯只读读取当前仓库已配置的全部远端名（按名称长度降序排列以支持含 `/` 远端名的最长前缀匹配）
pub(super) async fn read_configured_remotes_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<Vec<String>, AppError> {
    let args = [OsString::from("remote")];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Remote list lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git remote failed in {}", binding.worktree_root.display()),
            None,
        ));
    }
    let mut remotes: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect();
    remotes.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    remotes.dedup();
    Ok(remotes)
}

/// 纯只读读取当前仓库生效的全部 `remote.<name>.fetch` refspec 配置（与写端共用解析逻辑，R2-P2-02）
pub(super) async fn read_effective_remote_fetch_refspecs_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<HashMap<String, Vec<String>>, AppError> {
    let args = [
        OsString::from("config"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Remote fetch refspec lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!(
                "git config --list failed in {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    Ok(parse_remote_fetch_refspecs_from_config_null(&output.stdout))
}

/// 从 `refs/remotes/` 去除前缀后的短名提取所属远端名及唯一可跟踪远端源分支短名（R2-P2-02 / R3-P2-01）：
/// - 优先结合有效 `remote.<name>.fetch` refspec 推导唯一归属与源分支短名（例如自定义 refspec 下的 `release/HEAD`）；
/// - 若无唯一有效 refspec 映射，则 `trackable_branch_name` 为 `None`，远端名退回最长远端名前缀兜底。
pub(super) fn resolve_remote_tracking_metadata_for_ref(
    full_remote_ref: &str,
    short_name: &str,
    configured_remotes: &[String],
    fetch_refspecs_by_remote: &HashMap<String, Vec<String>>,
) -> (Option<String>, Option<String>) {
    if let Some((mapped_remote, trackable_branch)) =
        resolve_unique_tracking_target_from_fetch_refspecs(
            full_remote_ref,
            configured_remotes,
            fetch_refspecs_by_remote,
        )
    {
        return (Some(mapped_remote), Some(trackable_branch));
    }
    for remote in configured_remotes {
        if short_name
            .strip_prefix(remote.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
        {
            return (Some(remote.clone()), None);
        }
    }
    (
        short_name
            .split_once('/')
            .map(|(prefix, _)| prefix.to_string()),
        None,
    )
}

/// `git for-each-ref %(upstream:track)` 在 C locale 下的解析结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UpstreamTrackParse {
    Empty,
    Gone,
    Counts { ahead: u32, behind: u32 },
    Unrecognized,
}

/// 解析 C locale 下的 `%(upstream:track)` 文本（如 `[ahead 2, behind 1]`、`[ahead 1]`、`[behind 3]`、`[gone]`）
pub(super) fn parse_upstream_track_c_locale(raw: &str) -> UpstreamTrackParse {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return UpstreamTrackParse::Empty;
    }
    let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
    else {
        return UpstreamTrackParse::Unrecognized;
    };
    if inner.eq_ignore_ascii_case("gone") {
        return UpstreamTrackParse::Gone;
    }

    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut matched_any = false;

    for part in inner.split(',') {
        let seg = part.trim();
        if let Some(num_str) = seg.strip_prefix("ahead ") {
            let Ok(val) = num_str.trim().parse::<u32>() else {
                return UpstreamTrackParse::Unrecognized;
            };
            ahead = val;
            matched_any = true;
        } else if let Some(num_str) = seg.strip_prefix("behind ") {
            let Ok(val) = num_str.trim().parse::<u32>() else {
                return UpstreamTrackParse::Unrecognized;
            };
            behind = val;
            matched_any = true;
        } else {
            return UpstreamTrackParse::Unrecognized;
        }
    }

    if matched_any {
        UpstreamTrackParse::Counts { ahead, behind }
    } else {
        UpstreamTrackParse::Unrecognized
    }
}

/// 回退使用 `git rev-list --left-right --count <local>...<upstream>` 精确计算领先/落后计数
pub(super) async fn compute_rev_list_ahead_behind(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    local_oid: &str,
    upstream_ref: &str,
) -> Result<Option<RefAheadBehind>, AppError> {
    let range = format!("{local_oid}...{upstream_ref}");
    let args = [
        OsString::from("rev-list"),
        OsString::from("--left-right"),
        OsString::from("--count"),
        OsString::from(range),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Ahead/behind rev-list check cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut nums = text.split_ascii_whitespace();
    let (Some(ahead_str), Some(behind_str), None) = (nums.next(), nums.next(), nums.next()) else {
        return Ok(None);
    };
    let (Ok(ahead), Ok(behind)) = (ahead_str.parse::<u32>(), behind_str.parse::<u32>()) else {
        return Ok(None);
    };
    Ok(Some(RefAheadBehind {
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
    }))
}
