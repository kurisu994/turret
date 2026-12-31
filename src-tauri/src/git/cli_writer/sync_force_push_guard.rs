//! 独立安全 Force-Push 前置校验、Porcelain 全量裁定、远端拒绝细分类与在途取消只读对账
//! （覆盖 W3A-P0-07 / P0-08 / P1-11..14 及 W3A-R2-P0-05 / P0-11 / P1-09 / P1-10）

use super::commit_oid::assemble_sanitized_hook_failure_detail;
use super::identity_read::parse_git_config_null_values;
use super::sync_command::{build_sync_git_command, SyncGitExecOutcome};
use super::sync_error::{assemble_sync_diagnostic_output, classify_sync_error};
use super::sync_force_push_target::parse_unique_lossless_push_url;
use super::sync_remote::list_configured_remotes_for_sync;
use super::wave3a_support::{is_valid_hex_oid, merge_sanitized_error_details};
use super::write_errors::classify_git_write_error;
use super::{AUX_GIT_TIMEOUT, MAX_SYNC_UNBROKEN_LINE_BYTES};
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::{sanitize_diagnostic, AppError, SyncAuthMode};
use crate::repo_manager::WriteContext;
use std::ffi::OsString;
use std::time::Duration;

/// 最低支持 `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>` 的 Git 版本（2.31）
const MIN_GIT_VERSION_FOR_CONFIG_COUNT: (u32, u32) = (2, 31);

/// 在途取消/超时后只读核验远端引用真实状态的有界超时上限（3 秒）
const POST_CANCEL_REMOTE_RECONCILE_TIMEOUT: Duration = Duration::from_secs(3);

/// Porcelain 解析后的安全强推精确裁定结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForcePushPorcelainVerdict {
    /// 目标引用成功更新（唯一合法源/目标记录、标记为 `' '` 或 `'+'` 且进程退出码为 0）
    Updated,
    /// 目标引用汇报 `[up to date]`、源与目标均匹配、预期远端 OID 与源提交一致且进程退出码为 0
    UpToDateMatchingExpected,
    /// 过期租约拒推（包含 `[rejected] (stale info/non-fast-forward/fetch first)` 且进程非零退出，
    /// 以及 `expected_local_oid != expected_remote_oid` 时进程成功退出却收到 `[up to date]` 的隐式过期）
    StaleLeaseRejected { reason: String },
    /// 远端服务拒绝 `[remote rejected]`（须细分为 Hook 失败 / 认证权限 / 服务端策略拒绝，绝不一律谎称 Hook 失败）
    RemoteRejected { reason: String },
    /// 异常状态：源或目标不匹配、删除/新建标记、多条或冲突记录、未知记录或进程退出状态不匹配
    UnexpectedOutcome { reason: String, partial_write: bool },
}

/// 核验目标远端确为仓库已配置的远端别名，并无损解析其唯一有效推送地址（严格比对 `expected_push_url`，
/// 禁止 `stdout_lossy()` 与 `.trim()`，拒绝非 UTF-8、控制字符、多地址与地址漂移，W3A-P0-07 / W3A-R2-P0-05）
pub(super) async fn verify_configured_remote_and_unique_push_url(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote: &str,
    expected_push_url: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    let configured = list_configured_remotes_for_sync(runner, ctx, extra_envs).await?;
    if !configured.iter().any(|r| r == remote) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 不在当前仓库已配置的远端列表中，安全强推仅允许推送到已配置的远端别名"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unconfigured_remote_name",
            "remoteName": remote,
        })));
    }

    let url_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("remote"),
        OsString::from("get-url"),
        OsString::from("--push"),
        OsString::from("--all"),
        OsString::from("--"),
        OsString::from(remote),
    ];
    let mut url_cmd = build_sync_git_command(
        runner,
        ctx,
        &url_args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    url_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let url_out = runner
        .run_command(url_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if url_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "查询远端推送地址已取消",
            None,
            None,
        ));
    }
    if !url_out.success {
        return Err(classify_git_write_error(
            &url_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git remote get-url --push --all",
        ));
    }

    let actual_url = parse_unique_lossless_push_url(&url_out.stdout, remote)?;
    if actual_url != expected_push_url {
        return Err(AppError::stale_state(
            format!(
                "远端 '{remote}' 的实际推送地址已与确认时的预期地址不一致，已拒绝执行安全强推，请刷新后重新确认"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_drifted",
            "remoteName": remote,
            "expectedPushUrl": sanitize_diagnostic(expected_push_url),
            "actualPushUrl": sanitize_diagnostic(&actual_url),
        })));
    }
    Ok(actual_url)
}

/// 核验本地源分支当前指向精确等于用户确认的 `expected_local_oid`（W3A-P0-07 场景 C）
pub(super) async fn verify_local_branch_oid_matches_expected(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    local_branch: &str,
    expected_local_oid_lower: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let full_ref = state::full_local_branch_ref(local_branch)?;
    let spec = format!("{full_ref}^{{commit}}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from(&spec),
    ];
    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "复核本地源分支提交 OID 已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::invalid_input(format!(
            "本地源分支 '{local_branch}'（{full_ref}）不存在或无有效提交，已拒绝安全强推"
        )));
    }
    let actual_oid = out.stdout_lossy().trim().to_ascii_lowercase();
    if actual_oid != expected_local_oid_lower {
        return Err(AppError::stale_state(
            format!(
                "本地源分支 '{local_branch}' 的提交在确认后已发生变化（预期 {expected_local_oid_lower}，实际 {actual_oid}），已拒绝推送未经确认的提交"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "local_source_branch_drifted",
            "localBranch": local_branch,
            "expectedLocalOid": expected_local_oid_lower,
            "actualLocalOid": actual_oid,
        })));
    }
    Ok(())
}

/// 严格按 Git 原生布尔语义核验 `remote.<remote>.mirror` 未启用（用于含 `=` 无法 `-c` 覆盖的远端名，W3A-P1-12）
pub(super) async fn ensure_remote_mirror_disabled_with_git_bool(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let key = format!("remote.{remote}.mirror");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--type=bool"),
        OsString::from("--null"),
        OsString::from("--get-all"),
        OsString::from("--"),
        OsString::from(&key),
    ];
    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查远端 mirror 配置已取消",
            None,
            None,
        ));
    }
    if out.success {
        let vals = parse_git_config_null_values(&out.stdout);
        if vals
            .last()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 启用了 mirror=true，安全强推路径禁止镜像覆盖推送"
            )));
        }
        return Ok(());
    }
    if out.status_code == Some(1) && out.stderr_lossy().trim().is_empty() {
        return Ok(());
    }
    Err(AppError::invalid_input(format!(
        "无法按布尔类型安全确认远端 '{remote}' 的 mirror 配置（可能存在非法值或损坏配置），已保守拒绝安全强推"
    )))
}

/// 从 `git --version` 输出中严格解析 `(major, minor)` 版本号（用于校验 `GIT_CONFIG_COUNT` 所需最低版本 Git 2.31，W3A-R3-P1-15）
pub(crate) fn parse_git_version_major_minor(version_stdout: &str) -> Option<(u32, u32)> {
    let first_line = version_stdout.lines().next()?.trim();
    let ver_token = first_line
        .split_whitespace()
        .find(|tok| tok.as_bytes().first().is_some_and(u8::is_ascii_digit))?;
    let mut parts = ver_token.split('.');
    let major_str: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let minor_str: String = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if major_str.is_empty() || minor_str.is_empty() {
        return None;
    }
    let major = major_str.parse::<u32>().ok()?;
    let minor = minor_str.parse::<u32>().ok()?;
    Some((major, minor))
}

/// 核验当前生效 Git 版本至少为 2.31（含 `=` 远端名必须走 `GIT_CONFIG_COUNT` 环境变量锁定推送地址，低于 2.31 或无法解析时 fail-closed 拒绝，W3A-R3-P1-15）
pub(super) async fn ensure_git_version_supports_config_count(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--version"),
    ];
    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Git 版本是否支持 GIT_CONFIG_COUNT 已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::invalid_input(format!(
            "无法探测当前 Git 版本以支持含 '=' 远端 '{remote}' 的 GIT_CONFIG_COUNT 配置锁定，已按 fail-closed 拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "git_version_unsupported_for_equals_remote",
            "remoteName": remote,
            "minRequiredGitVersion": "2.31",
        })));
    }
    let version_stdout = out.stdout_lossy();
    match parse_git_version_major_minor(&version_stdout) {
        Some(ver) if ver >= MIN_GIT_VERSION_FOR_CONFIG_COUNT => Ok(()),
        Some((major, minor)) => Err(AppError::invalid_input(format!(
            "当前 Git 版本（{major}.{minor}）低于 2.31，不支持通过 GIT_CONFIG_COUNT 锁定含 '=' 远端 '{remote}' 的唯一推送地址，已按 fail-closed 拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "git_version_unsupported_for_equals_remote",
            "remoteName": remote,
            "detectedGitVersion": format!("{major}.{minor}"),
            "minRequiredGitVersion": "2.31",
        }))),
        None => Err(AppError::invalid_input(format!(
            "无法可靠解析当前 Git 版本输出（'{}'），已按 fail-closed 拒绝为含 '=' 远端 '{remote}' 启用 GIT_CONFIG_COUNT 配置锁定",
            sanitize_diagnostic(version_stdout.trim())
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "git_version_unsupported_for_equals_remote",
            "remoteName": remote,
            "minRequiredGitVersion": "2.31",
        }))),
    }
}

/// 单条已解析并保留原始无损 `src`/`dst` 字段的 `git push --porcelain` 状态行（禁止对 `src`/`dst` 调用 `.trim()`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedPorcelainRecord {
    pub(crate) flag: String,
    pub(crate) src: String,
    pub(crate) dst: String,
    pub(crate) summary: String,
}

/// 流式扫描完整未裁剪 stdout 后产出的 O(1) 有界 Porcelain 协议摘要（W3A-R3-P1-06）
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ForcePushPorcelainStreamSummary {
    pub(crate) total_record_count: u64,
    pub(crate) first_record: Option<OwnedPorcelainRecord>,
    pub(crate) malformed_tab_line_count: u64,
    pub(crate) saw_any_write_flag: bool,
    pub(crate) saw_any_rejection_flag: bool,
    pub(crate) to_header_count: u64,
    pub(crate) oversized_line_truncated: bool,
    pub(crate) non_utf8_detected: bool,
    pub(crate) nul_byte_detected: bool,
    pub(crate) unterminated_trailing_line: bool,
}

impl ForcePushPorcelainStreamSummary {
    /// 是否观测到任意 porcelain 记录、畸形制表符行或协议完整性异常（用于判断是否可降级常规同步错误分类）
    pub(crate) fn saw_any_porcelain_or_protocol_anomaly(&self) -> bool {
        self.total_record_count > 0
            || self.malformed_tab_line_count > 0
            || self.saw_any_write_flag
            || self.saw_any_rejection_flag
            || self.oversized_line_truncated
            || self.non_utf8_detected
            || self.nul_byte_detected
            || self.unterminated_trailing_line
    }

    /// 是否存在任意流式协议完整性缺陷（含管道未 EOF / 读取失败 / 排空超时）
    pub(crate) fn is_protocol_incomplete(&self, stdout_stream_incomplete: bool) -> bool {
        self.oversized_line_truncated
            || self.non_utf8_detected
            || self.nul_byte_detected
            || self.unterminated_trailing_line
            || stdout_stream_incomplete
    }
}

/// O(1) 有界内存的 `git push --porcelain` 流式解析器（在 stdout 64 KiB 尾部裁剪前逐块消费全部原始字节，W3A-R3-P1-06）
#[derive(Debug, Clone)]
pub(crate) struct ForcePushPorcelainStreamParser {
    line_buf: Vec<u8>,
    discarding_oversized_line: bool,
    finished: bool,
    summary: ForcePushPorcelainStreamSummary,
}

impl ForcePushPorcelainStreamParser {
    pub(crate) fn new() -> Self {
        Self {
            line_buf: Vec::with_capacity(256),
            discarding_oversized_line: false,
            finished: false,
            summary: ForcePushPorcelainStreamSummary::default(),
        }
    }

    /// 增量消费一个原始 stdout 字节块（按 `\n` 切行，单行缓冲严格受限 `MAX_SYNC_UNBROKEN_LINE_BYTES` = 16 KiB）
    pub(crate) fn push_bytes(&mut self, chunk: &[u8]) {
        if chunk.is_empty() || self.finished {
            return;
        }
        if chunk.contains(&0) {
            self.summary.nul_byte_detected = true;
        }

        let mut offset = 0usize;
        while offset < chunk.len() {
            let slice = &chunk[offset..];
            if let Some(rel_nl) = slice.iter().position(|&b| b == b'\n') {
                let segment = &slice[..rel_nl];
                offset += rel_nl + 1;
                if self.discarding_oversized_line {
                    self.discarding_oversized_line = false;
                    self.line_buf.clear();
                    continue;
                }
                if self.line_buf.len().saturating_add(segment.len()) > MAX_SYNC_UNBROKEN_LINE_BYTES
                {
                    self.summary.oversized_line_truncated = true;
                    self.line_buf.clear();
                    continue;
                }
                self.line_buf.extend_from_slice(segment);
                self.process_completed_line();
                self.line_buf.clear();
            } else {
                if !self.discarding_oversized_line {
                    if self.line_buf.len().saturating_add(slice.len())
                        > MAX_SYNC_UNBROKEN_LINE_BYTES
                    {
                        self.summary.oversized_line_truncated = true;
                        self.discarding_oversized_line = true;
                        self.line_buf.clear();
                    } else {
                        self.line_buf.extend_from_slice(slice);
                    }
                }
                break;
            }
        }
    }

    /// 处理一条已以 `\n` 完结的行（仅剥离行尾单个 `\r`，绝不对 `src` 与 `dst` 调用 `.trim()`）
    fn process_completed_line(&mut self) {
        let raw_line = self
            .line_buf
            .strip_suffix(b"\r")
            .unwrap_or(&self.line_buf);
        if raw_line.contains(&0) {
            self.summary.nul_byte_detected = true;
            return;
        }
        let Ok(line) = std::str::from_utf8(raw_line) else {
            self.summary.non_utf8_detected = true;
            return;
        };
        if !line.contains('\t') {
            if line.starts_with("To ") {
                self.summary.to_header_count = self.summary.to_header_count.saturating_add(1);
            }
            return;
        }

        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 3 {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            if let Some(&first_col) = cols.first() {
                if matches!(first_col, " " | "+" | "-" | "*") {
                    self.summary.saw_any_write_flag = true;
                } else if first_col == "!" {
                    self.summary.saw_any_rejection_flag = true;
                }
            }
            return;
        }

        let flag = cols[0];
        if matches!(flag, " " | "+" | "-" | "*") {
            self.summary.saw_any_write_flag = true;
        } else if flag == "!" {
            self.summary.saw_any_rejection_flag = true;
        }

        let ref_pair = cols[1];
        if ref_pair.chars().any(char::is_control) {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        }
        let Some((src, dst)) = ref_pair.split_once(':') else {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        };
        if dst.contains(':') {
            self.summary.malformed_tab_line_count =
                self.summary.malformed_tab_line_count.saturating_add(1);
            return;
        }

        self.summary.total_record_count = self.summary.total_record_count.saturating_add(1);
        if self.summary.first_record.is_none() {
            self.summary.first_record = Some(OwnedPorcelainRecord {
                flag: flag.to_string(),
                src: src.to_string(),
                dst: dst.to_string(),
                summary: cols[2].trim().to_string(),
            });
        }
    }

    /// 结束流式消费并返回全量有界摘要；若末尾存在未以 `\n` 完结的残缺尾行则标记 `unterminated_trailing_line = true`
    pub(crate) fn finish(&mut self) -> ForcePushPorcelainStreamSummary {
        if !self.finished {
            if self.discarding_oversized_line {
                self.summary.unterminated_trailing_line = true;
                self.discarding_oversized_line = false;
            }
            if !self.line_buf.is_empty() {
                self.summary.unterminated_trailing_line = true;
                let raw_tail = self
                    .line_buf
                    .strip_suffix(b"\r")
                    .unwrap_or(&self.line_buf);
                if raw_tail.contains(&0) {
                    self.summary.nul_byte_detected = true;
                } else {
                    match std::str::from_utf8(raw_tail) {
                        Ok(tail_str) => {
                            if let Some((first_col, _)) = tail_str.split_once('\t') {
                                if matches!(first_col, " " | "+" | "-" | "*") {
                                    self.summary.saw_any_write_flag = true;
                                } else if first_col == "!" {
                                    self.summary.saw_any_rejection_flag = true;
                                }
                            }
                        }
                        Err(_) => {
                            self.summary.non_utf8_detected = true;
                        }
                    }
                }
                self.line_buf.clear();
            }
            self.finished = true;
        }
        self.summary.clone()
    }
}

/// 原样比对 porcelain `src` 字段是否严格等于 `<expected_local_oid>^{commit}`（仅对十六进制 OID 做 ASCII 大小写对齐，绝不剥离空白）
fn porcelain_src_matches_expected_commit_expr(src: &str, expected_local_oid_lower: &str) -> bool {
    let Some(oid_part) = src.strip_suffix("^{commit}") else {
        return false;
    };
    oid_part.len() == expected_local_oid_lower.len()
        && oid_part.bytes().all(|b| b.is_ascii_hexdigit())
        && oid_part.eq_ignore_ascii_case(expected_local_oid_lower)
}

/// 基于流式解析完整未裁剪 stdout 产出的 O(1) 有界摘要裁定安全强推最终结论（W3A-R2-P0-11 / W3A-R2-P1-09 / W3A-R3-P1-06）：
/// - 凡出现超长行截断、非 UTF-8、NUL 字节、未以 `\n` 完结的残缺尾行或管道未确认 EOF/读取失败/排空超时，
///   一律 fail-closed 拒绝返回 `Updated`、`UpToDateMatchingExpected` 或 `StaleLeaseRejected`；
/// - 严格校验**恰好一条**目标记录，原样核对 `src`（绝不 trim，仅十六进制 ASCII 大小写对齐）与 `dst`（严格全等），
///   拒绝多目标头、畸形制表符行、删除/新建标记以及退出码与记录语义矛盾。
pub(crate) fn evaluate_force_push_porcelain_summary(
    summary: &ForcePushPorcelainStreamSummary,
    expected_dst_ref: &str,
    expected_local_oid_lower: &str,
    expected_remote_oid_lower: &str,
    exit_success: bool,
    stdout_stream_incomplete: bool,
) -> ForcePushPorcelainVerdict {
    if summary.is_protocol_incomplete(stdout_stream_incomplete) {
        let mut reasons = Vec::new();
        if summary.oversized_line_truncated {
            reasons.push("oversized_line_truncated");
        }
        if summary.non_utf8_detected {
            reasons.push("non_utf8_detected");
        }
        if summary.nul_byte_detected {
            reasons.push("nul_byte_detected");
        }
        if summary.unterminated_trailing_line {
            reasons.push("unterminated_trailing_line");
        }
        if stdout_stream_incomplete {
            reasons.push("stdout_stream_incomplete");
        }
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 输出流不完整或违反协议完整性约束（{}），已按 fail-closed 拒绝放行",
                reasons.join(", ")
            ),
            partial_write: summary.saw_any_write_flag
                || summary.oversized_line_truncated
                || exit_success,
        };
    }

    if summary.malformed_tab_line_count > 0 {
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 输出包含无法解析的异常状态行（共 {} 条）",
                summary.malformed_tab_line_count
            ),
            partial_write: summary.saw_any_write_flag,
        };
    }

    if summary.to_header_count > 1 && summary.total_record_count <= 1 {
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 观测到多个推送目标头（共 {} 个），存在多目标推送风险，已拒绝按单目标成功处理",
                summary.to_header_count
            ),
            partial_write: summary.saw_any_write_flag,
        };
    }

    if summary.total_record_count == 0 {
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: if exit_success {
                format!(
                    "安全强推返回退出码 0，但未在 porcelain 输出中观测到目标引用 '{expected_dst_ref}' 的状态记录（可能被配置跳过父仓推送）"
                )
            } else {
                "安全强推未返回可识别的目标引用 porcelain 结果".to_string()
            },
            partial_write: false,
        };
    }

    if summary.total_record_count != 1 {
        let reason = if summary.saw_any_write_flag && summary.saw_any_rejection_flag {
            "安全强推同时观测到成功写入与拒绝记录（存在部分写入风险），已拒绝按普通无写入拒推处理"
                .to_string()
        } else {
            format!(
                "安全强推期望恰好 1 条目标引用 porcelain 记录，实际收到 {} 条（存在重复、冲突或附带多引用写入风险）",
                summary.total_record_count
            )
        };
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason,
            partial_write: summary.saw_any_write_flag,
        };
    }

    let Some(rec) = summary.first_record.as_ref() else {
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: "安全强推 porcelain 摘要缺失首条记录，已保守拒绝放行".to_string(),
            partial_write: summary.saw_any_write_flag,
        };
    };

    if rec.dst != expected_dst_ref {
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 目标引用不匹配（预期 '{expected_dst_ref}'，实际 '{}'）",
                sanitize_diagnostic(&rec.dst)
            ),
            partial_write: summary.saw_any_write_flag,
        };
    }

    let expected_oid_lower = expected_local_oid_lower.to_ascii_lowercase();
    if !porcelain_src_matches_expected_commit_expr(&rec.src, &expected_oid_lower) {
        return ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 源提交表达式不匹配（预期 '{expected_oid_lower}^{{commit}}'，实际 '{}'）",
                sanitize_diagnostic(&rec.src)
            ),
            partial_write: summary.saw_any_write_flag,
        };
    }

    match rec.flag.as_str() {
        " " | "+" => {
            if !exit_success {
                return ForcePushPorcelainVerdict::UnexpectedOutcome {
                    reason: format!(
                        "安全强推 porcelain 汇报目标引用已更新（标记 '{}'），但 git push 进程非零退出，存在部分或不确定写入风险",
                        rec.flag
                    ),
                    partial_write: true,
                };
            }
            ForcePushPorcelainVerdict::Updated
        }
        "-" => ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 出现非法的远端引用删除记录（'-' -> '{expected_dst_ref}'），绝不按更新成功处理"
            ),
            partial_write: true,
        },
        "*" => ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 出现非预期的远端引用新建记录（'*' -> '{expected_dst_ref}'），与显式非空租约前提冲突"
            ),
            partial_write: true,
        },
        "=" => {
            if !exit_success {
                return ForcePushPorcelainVerdict::UnexpectedOutcome {
                    reason: "安全强推 porcelain 汇报 [up to date]，但 git push 进程整体未成功退出，已拒绝按成功处理"
                        .to_string(),
                    partial_write: false,
                };
            }
            if !rec.summary.eq_ignore_ascii_case("[up to date]") {
                return ForcePushPorcelainVerdict::UnexpectedOutcome {
                    reason: format!(
                        "安全强推 '=' 记录摘要异常（预期 '[up to date]'，实际 '{}'）",
                        sanitize_diagnostic(&rec.summary)
                    ),
                    partial_write: false,
                };
            }
            // W3A-P1-13 核心：若源提交 != 用户确认的远端预期提交，却收到 `[up to date]`，
            // 说明远端已从 `expected_remote_oid` 漂移到与源提交相同的新提交，租约已过期，必按过期拒推处理！
            if !expected_local_oid_lower.eq_ignore_ascii_case(expected_remote_oid_lower) {
                return ForcePushPorcelainVerdict::StaleLeaseRejected {
                    reason: "remote_already_moved_to_source_commit_up_to_date".to_string(),
                };
            }
            ForcePushPorcelainVerdict::UpToDateMatchingExpected
        }
        "!" => {
            if exit_success {
                return ForcePushPorcelainVerdict::UnexpectedOutcome {
                    reason: "安全强推 porcelain 汇报拒绝记录（'!'），但 git push 却返回退出码 0，进程状态与输出矛盾"
                        .to_string(),
                    partial_write: false,
                };
            }
            if let Some(after_tag) = rec.summary.strip_prefix("[rejected]") {
                let reason_lower = after_tag.trim().to_ascii_lowercase();
                let is_lease_or_nff = reason_lower == "(stale info)"
                    || reason_lower == "(non-fast-forward)"
                    || reason_lower == "(fetch first)"
                    || reason_lower.starts_with("(stale info,")
                    || reason_lower.starts_with("(non-fast-forward,")
                    || reason_lower.starts_with("(fetch first,");
                if is_lease_or_nff {
                    ForcePushPorcelainVerdict::StaleLeaseRejected {
                        reason: after_tag.trim().to_string(),
                    }
                } else {
                    ForcePushPorcelainVerdict::UnexpectedOutcome {
                        reason: format!(
                            "远端以未知拒绝原因拒绝推送：{}",
                            sanitize_diagnostic(&rec.summary)
                        ),
                        partial_write: false,
                    }
                }
            } else if let Some(after_remote) = rec.summary.strip_prefix("[remote rejected]") {
                ForcePushPorcelainVerdict::RemoteRejected {
                    reason: after_remote.trim().to_string(),
                }
            } else {
                ForcePushPorcelainVerdict::UnexpectedOutcome {
                    reason: format!(
                        "远端以未知拒绝原因拒绝推送：{}",
                        sanitize_diagnostic(&rec.summary)
                    ),
                    partial_write: false,
                }
            }
        }
        other => ForcePushPorcelainVerdict::UnexpectedOutcome {
            reason: format!(
                "安全强推 porcelain 返回未知状态标记 '{}'，已拒绝按成功处理",
                sanitize_diagnostic(other)
            ),
            partial_write: false,
        },
    }
}

/// 统一严格解析完整 `git push --porcelain --force-with-lease=<ref>:<oid>` 文本输出的薄包装（直接复用 `ForcePushPorcelainStreamParser`，自动具备无 `trim()` 与协议完整性语义）
#[allow(dead_code)]
pub(crate) fn evaluate_force_push_porcelain(
    raw_stdout: &str,
    expected_dst_ref: &str,
    expected_local_oid_lower: &str,
    expected_remote_oid_lower: &str,
    exit_success: bool,
) -> ForcePushPorcelainVerdict {
    let mut parser = ForcePushPorcelainStreamParser::new();
    parser.push_bytes(raw_stdout.as_bytes());
    let summary = parser.finish();
    evaluate_force_push_porcelain_summary(
        &summary,
        expected_dst_ref,
        expected_local_oid_lower,
        expected_remote_oid_lower,
        exit_success,
        false,
    )
}

/// 精准分类 `[remote rejected]` 远端拒绝原因（区分 Hook 失败、认证权限与服务端非快进/分支保护策略，绝不把所有 `[remote rejected]` 误判为 Hook 失败，W3A-P1-13）
pub(super) fn classify_remote_rejected_error(
    exec: &SyncGitExecOutcome,
    remote_reason: &str,
    operation_id: &str,
) -> AppError {
    let raw_stderr = exec.output.stderr_lossy();
    let raw_stdout = exec.output.stdout_lossy();
    let clean_diag = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);
    let combined_lower = format!(
        "{}\n{}\n{}",
        remote_reason.to_ascii_lowercase(),
        raw_stderr.to_ascii_lowercase(),
        raw_stdout.to_ascii_lowercase()
    );

    const AUTH_PATTERNS: &[&str] = &[
        "authentication failed",
        "authorization failed",
        "permission denied",
        "unauthorized",
        "forbidden",
        "returned error: 401",
        "returned error: 403",
        "access denied",
    ];
    if AUTH_PATTERNS.iter().any(|p| combined_lower.contains(p)) {
        let mut err = AppError::auth_failed(
            format!("远端认证或权限检查拒绝了安全强推：{clean_diag}"),
            if clean_diag.is_empty() {
                None
            } else {
                Some(clean_diag)
            },
        );
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    const HOOK_EVIDENCE_PATTERNS: &[&str] = &[
        "hook declined",
        "pre-receive hook",
        "update hook",
        "post-receive hook",
        "pre-push hook",
    ];
    if HOOK_EVIDENCE_PATTERNS
        .iter()
        .any(|p| combined_lower.contains(p))
    {
        let detail = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
        let msg = match &detail {
            Some(d) => format!("远端 Git Hook 拒绝了安全强推：{d}"),
            None => "远端 Git Hook 拒绝了安全强推".to_string(),
        };
        return AppError::hook_failed(
            msg,
            exec.output.status_code,
            detail,
            Some(operation_id.to_string()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_hook_rejected",
            "remoteReason": sanitize_diagnostic(remote_reason),
        }));
    }

    let policy_reason = if combined_lower.contains("non-fast-forward")
        || combined_lower.contains("denynonfastforwards")
        || combined_lower.contains("protected branch")
        || combined_lower.contains("deny updating")
        || combined_lower.contains("branch is currently checked out")
        || combined_lower.contains("refusing to update checked out branch")
    {
        "remote_policy_rejected"
    } else {
        "remote_rejected"
    };

    let clean_reason = sanitize_diagnostic(remote_reason);
    let msg = if clean_diag.is_empty() {
        format!("远端策略或服务端配置拒绝了安全强推：{clean_reason}")
    } else {
        format!("远端策略或服务端配置拒绝了安全强推（{clean_reason}）：{clean_diag}")
    };
    AppError::git_error(
        msg,
        exec.output.status_code,
        if clean_diag.is_empty() {
            None
        } else {
            Some(clean_diag)
        },
        Some(operation_id.to_string()),
        None,
        None,
    )
    .with_sanitized_details(serde_json::json!({
        "reason": policy_reason,
        "remoteReason": clean_reason,
    }))
}

/// 在已启动的强推子进程被在途取消、超时或进程树退出未确认后，按已锁定唯一推送地址执行一次有界 3 秒非交互只读 `ls-remote` 观测对账，
/// 严格分离表达“客户端退出状态 / 远端当前观测值 / 本次写入归属”，无法证明最终状态时恒保持 `remoteWritePossible = true`，
/// 完整保留原有进程清理错误主提示，并始终禁止自动重试（W3A-P1-14 / W3A-R2-P1-10）
#[allow(clippy::too_many_arguments)]
pub(super) async fn reconcile_in_flight_cancelled_or_timed_out_force_push(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    exec: &SyncGitExecOutcome,
    locked_push_url: &str,
    canonical_remote_ref: &str,
    expected_local_oid: &str,
    expected_remote_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> AppError {
    let mut base_err = classify_sync_error(
        exec,
        &ctx.git_dir,
        &ctx.operation_id,
        "git push --force-with-lease",
    );

    if !exec.spawned {
        let mut extra = serde_json::Map::new();
        extra.insert(
            "clientProcessState".to_string(),
            serde_json::Value::String("not_started".to_string()),
        );
        extra.insert(
            "observedRemoteState".to_string(),
            serde_json::Value::String("not_probed".to_string()),
        );
        extra.insert(
            "writeAttribution".to_string(),
            serde_json::Value::String("none".to_string()),
        );
        extra.insert(
            "remoteOutcome".to_string(),
            serde_json::Value::String("not_started".to_string()),
        );
        extra.insert(
            "remoteWritePossible".to_string(),
            serde_json::Value::Bool(false),
        );
        extra.insert("autoRetryAllowed".to_string(), serde_json::Value::Bool(false));
        extra.insert(
            "observedRemoteOid".to_string(),
            serde_json::Value::Null,
        );
        base_err.details = Some(merge_sanitized_error_details(base_err.details.take(), extra));
        return base_err;
    }

    // 进程已启动：执行快速有界非交互只读 `ls-remote` 观测（绝不透传已取消令牌，也不弹出交互认证）
    let mut observed_oid: Option<String> = None;
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("ls-remote"),
        OsString::from("--heads"),
        OsString::from("--"),
        OsString::from(locked_push_url),
        OsString::from(canonical_remote_ref),
    ];
    if let Ok(mut ls_cmd) = build_sync_git_command(
        runner,
        ctx,
        &ls_args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    ) {
        ls_cmd.env("GIT_OPTIONAL_LOCKS", "0");
        if let Ok(ls_out) = runner
            .run_command(ls_cmd, None, Some(POST_CANCEL_REMOTE_RECONCILE_TIMEOUT))
            .await
        {
            if ls_out.success {
                for line in ls_out.stdout_lossy().lines() {
                    let clean = line.trim_end_matches('\r');
                    if let Some((oid, ref_name)) = clean.split_once('\t') {
                        let oid_l = oid.trim().to_ascii_lowercase();
                        if ref_name.trim() == canonical_remote_ref && is_valid_hex_oid(&oid_l) {
                            observed_oid = Some(oid_l);
                            break;
                        }
                    }
                }
            }
        }
    }

    let cleanup_unconfirmed = exec.cleanup_outcome.is_unconfirmed();
    let client_process_state = if cleanup_unconfirmed {
        "exit_unconfirmed"
    } else {
        "exited_confirmed"
    };
    let same_source_and_original = expected_local_oid.eq_ignore_ascii_case(expected_remote_oid);

    let (observed_remote_state, observed_note) = match observed_oid.as_deref() {
        Some(obs) if same_source_and_original && obs.eq_ignore_ascii_case(expected_local_oid) => (
            "matches_both_source_and_original",
            format!(
                "单次只读观测到远端 '{canonical_remote_ref}' 为 {}（与源提交及原预期提交相同，无法区分是否由本次操作产生）",
                &obs[..obs.len().min(12)]
            ),
        ),
        Some(obs) if obs.eq_ignore_ascii_case(expected_local_oid) => (
            "matches_target_commit",
            format!(
                "单次只读观测到远端 '{canonical_remote_ref}' 当前为目标提交 {}（无法单独证明归属本次操作）",
                &obs[..obs.len().min(12)]
            ),
        ),
        Some(obs) if obs.eq_ignore_ascii_case(expected_remote_oid) => (
            "matches_original_commit",
            format!(
                "单次只读观测到远端 '{canonical_remote_ref}' 暂为原提交 {}（服务端仍可能尚未完成写入，不能排除后续改写）",
                &obs[..obs.len().min(12)]
            ),
        ),
        Some(obs) => (
            "diverged_other_commit",
            format!(
                "单次只读观测到远端 '{canonical_remote_ref}' 当前指向其他提交 {}",
                &obs[..obs.len().min(12)]
            ),
        ),
        None => (
            "unavailable",
            format!("未能通过只读探测获取远端 '{canonical_remote_ref}' 的当前提交"),
        ),
    };

    // 只要客户端进程曾实际启动并在途中止，无论单次观测值如何都无法证明远端最终未写入，故 remoteWritePossible 恒为 true、归属恒为 unproven
    let remote_outcome = if cleanup_unconfirmed {
        "uncertain_process_exit_unconfirmed"
    } else {
        match observed_remote_state {
            "matches_both_source_and_original" => "uncertain_same_source_and_original",
            "matches_target_commit" => "uncertain_observed_target",
            "matches_original_commit" => "uncertain_observed_original",
            "diverged_other_commit" => "uncertain_observed_diverged",
            _ => "unknown",
        }
    };

    if cleanup_unconfirmed {
        // W3A-R2-P1-10：严禁覆盖先前进程树清理失败/未确认的主要错误提示，只追加观测结论与禁止重试声明
        let prev_msg = base_err.message.trim();
        base_err.message = format!(
            "{prev_msg}；远端结果不确定（{observed_note}），请手动刷新并核实远端状态，禁止自动重试"
        );
    } else {
        let stop_label = if exec.output.timed_out {
            "安全强推在途已超时终止"
        } else {
            "安全强推在途已取消并确认客户端进程树退出"
        };
        base_err.message = format!(
            "{stop_label}，但远端最终结果不确定：{observed_note}，请手动刷新并核实远端状态，禁止自动重试"
        );
    }

    let mut extra = serde_json::Map::new();
    extra.insert(
        "clientProcessState".to_string(),
        serde_json::Value::String(client_process_state.to_string()),
    );
    extra.insert(
        "observedRemoteState".to_string(),
        serde_json::Value::String(observed_remote_state.to_string()),
    );
    extra.insert(
        "writeAttribution".to_string(),
        serde_json::Value::String("unproven".to_string()),
    );
    extra.insert(
        "remoteOutcome".to_string(),
        serde_json::Value::String(remote_outcome.to_string()),
    );
    extra.insert("remoteWritePossible".to_string(), serde_json::Value::Bool(true));
    extra.insert("autoRetryAllowed".to_string(), serde_json::Value::Bool(false));
    extra.insert(
        "observedRemoteOid".to_string(),
        match observed_oid {
            Some(oid) => serde_json::Value::String(oid),
            None => serde_json::Value::Null,
        },
    );
    extra.insert(
        "expectedLocalOid".to_string(),
        serde_json::Value::String(expected_local_oid.to_string()),
    );
    extra.insert(
        "expectedRemoteOid".to_string(),
        serde_json::Value::String(expected_remote_oid.to_string()),
    );
    base_err.details = Some(merge_sanitized_error_details(base_err.details.take(), extra));
    base_err
}
