//! 身份写后字段归属事实采集与配置原始条目分区/核验支持。

use super::identity_core::IdentityGitTarget;
use super::identity_pinned::PinnedLocalConfigSession;
use super::identity_pinned_cmd::build_pinned_fd_identity_git_command;
use super::identity_read::build_identity_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{AppError, RepoIdentityGitConfigKey};
use crate::repo_manager::WriteContext;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;

/// 单字段身份配置写入的精确事实状态机（RES-R1-P1-01 / I-R2-P1-03）：
/// 按字段独立保留“尚未启动”“确认未改”“已启动但结果不确定”“Git/提交已生效但后验复核失败”“修改已验证”以及“已修改但最终回读不一致”，
/// 绝不允许从 `r.succeeded` 反推是否落盘，也绝不因其它字段已确认修改而掩盖本字段不确定态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IdentityFieldWriteFact {
    /// 子进程尚未启动（Keep、预检拒绝、会话失效、外部锁拦截、spawn 前取消或 spawn 本身失败）
    NotStarted,
    /// 子进程已结束且证实本地配置文件与内容完全未发生变化（如 `--unset-all` 退出码 5、或事务提交前被拦截干净回滚）
    VerifiedNoOp,
    /// 提交或执行过程已越过安全回滚点但结果无法确认（须推进 epoch 并中止后续字段，绝不报 `writeSucceeded=true`）
    StartedOutcomeUncertain,
    /// 写入已生效但写后归属/安全复核失败（写入已发生，须推进 epoch 并中止后续字段）
    GitExitedSuccessPostVerifyFailed,
    /// 写入已生效且写后归属与安全复核全部通过
    VerifiedMutated,
    /// 写入已生效但最终回读发现本地值与请求预期不一致（保留已修改与后验失败双重事实）
    MutatedThenReadbackMismatch,
}

impl IdentityFieldWriteFact {
    pub(super) fn is_definitely_mutated(self) -> bool {
        matches!(
            self,
            Self::GitExitedSuccessPostVerifyFailed
                | Self::VerifiedMutated
                | Self::MutatedThenReadbackMismatch
        )
    }

    pub(super) fn is_uncertain(self) -> bool {
        matches!(self, Self::StartedOutcomeUncertain)
    }

    pub(super) fn is_maybe_mutated(self) -> bool {
        self.is_definitely_mutated() || self.is_uncertain()
    }

    pub(super) fn is_post_verify_failed(self) -> bool {
        matches!(
            self,
            Self::GitExitedSuccessPostVerifyFailed | Self::MutatedThenReadbackMismatch
        )
    }
}

/// 构造仓库目录路径或祖先身份在写入期间发生漂移时的结构化错误
pub(super) fn make_identity_target_drifted_error(
    ctx: &WriteContext,
    key: RepoIdentityGitConfigKey,
    detail: &str,
) -> AppError {
    let mut err = AppError::io_error(format!(
        "仓库目录路径或底层节点身份在写入期间发生变更，已拒绝提交配置键 '{}': {detail}",
        key.as_str()
    ))
    .with_sanitized_details(serde_json::json!({
        "reason": "common_dir_canonical_mismatch",
        "commonGitDirPath": ctx.common_dir.to_string_lossy(),
        "gitConfigKey": key.as_str(),
    }));
    err.operation_id = Some(ctx.operation_id.clone());
    err.sanitize()
}

/// 解析 `git config --local --null --list` 的 NUL 分隔原始字节流（零 `from_utf8_lossy` 失真，
/// 完整保留无等号布尔键 `key` 与显式空值 `key\n` 之间的语义差异，NARROW-P0-02）
fn parse_git_config_null_raw_entries(stdout: &[u8]) -> Vec<Vec<u8>> {
    if stdout.is_empty() {
        return Vec::new();
    }
    let trimmed = stdout.strip_suffix(b"\0").unwrap_or(stdout);
    trimmed
        .split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| slice.to_vec())
        .collect()
}

/// 将 `git config --null --list` 的单条原始词条拆为 `(key_bytes, Option<value_bytes>)`：
/// 当不存在 `\n` 分隔符时返回 `None`，表示 Git 无等号隐式布尔真写法（如 `[commit]\n\tgpgSign`）。
fn split_raw_config_list_entry(entry: &[u8]) -> (&[u8], Option<&[u8]>) {
    match entry.iter().position(|&b| b == b'\n') {
        Some(idx) => (&entry[..idx], Some(&entry[idx + 1..])),
        None => (entry, None),
    }
}

/// 将完整本地配置原始字节词条表按目标配置键拆分为 `(目标键原始值有序列表, 其余非目标键原始词条有序列表)`
pub(super) fn partition_raw_config_entries_for_key(
    entries: &[Vec<u8>],
    target_key: RepoIdentityGitConfigKey,
) -> (Vec<Option<Vec<u8>>>, Vec<Vec<u8>>) {
    let target_lower = target_key.as_str().as_bytes();
    let mut key_values = Vec::new();
    let mut other_entries = Vec::new();
    for entry in entries {
        let (k, v) = split_raw_config_list_entry(entry);
        if k.eq_ignore_ascii_case(target_lower) {
            key_values.push(v.map(|b| b.to_vec()));
        } else {
            other_entries.push(entry.clone());
        }
    }
    (key_values, other_entries)
}

/// 证明当前本地配置的变化严格归属于本次写入尝试（NARROW-P0-02）：
/// 1) 除本次目标 `key` 之外，其余全部配置词条的顺序与原始字节必须与写前快照 100% 完全一致；
/// 2) 本次目标 `key` 当前的值必须精确匹配本次请求尝试写入的目标状态（防止覆盖外部并发写入的新值）。
pub(super) fn verify_config_mutation_owned_by_this_write(
    prev_raw_entries: &[Vec<u8>],
    cur_raw_entries: &[Vec<u8>],
    key: RepoIdentityGitConfigKey,
    attempted_value: Option<&str>,
) -> bool {
    let (_, prev_others) = partition_raw_config_entries_for_key(prev_raw_entries, key);
    let (cur_key_vals, cur_others) = partition_raw_config_entries_for_key(cur_raw_entries, key);
    if cur_others != prev_others {
        return false;
    }
    match attempted_value {
        Some(expected_val) => cur_key_vals == vec![Some(expected_val.as_bytes().to_vec())],
        None => cur_key_vals.is_empty(),
    }
}

/// 纯只读采集仓库 `--local` 配置的完整无损原始字节词条表（`git config --local --null --list`）
pub(super) async fn capture_local_config_raw_entries_async(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let common_cfg = target.common_dir.join("config");
    if fs::symlink_metadata(&common_cfg).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return Ok(Vec::new());
    }
    let args = [
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--null"),
        OsString::from("--list"),
    ];
    let cmd = build_identity_git_command(runner, target, &args, true);
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "git config --local --null --list cancelled",
            None,
            None,
        ));
    }
    if output.timed_out || !output.success {
        return Err(output.to_git_error("git config --local --null --list", None));
    }
    Ok(parse_git_config_null_raw_entries(&output.stdout))
}

/// 锚定在已持有的 `pinned.common_dir_handle` 上纯只读采集 `--local --null --list` 原始字节词条表
/// （用于 `.git` 目录被移走漂移后，严禁访问原路径上的外部诱饵）
pub(super) async fn capture_pinned_fd_local_config_raw_entries_async(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    pinned: &PinnedLocalConfigSession,
    operation_id: &str,
) -> Option<Vec<Vec<u8>>> {
    let args = [
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--null"),
        OsString::from("--list"),
    ];
    let cmd = build_pinned_fd_identity_git_command(
        runner,
        target,
        pinned,
        None,
        None,
        &args,
        true,
        operation_id,
    )
    .ok()?;
    let output = runner
        .run_command(cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
        .ok()?;
    if !output.success || output.timed_out || output.cancelled {
        return None;
    }
    Some(parse_git_config_null_raw_entries(&output.stdout))
}
