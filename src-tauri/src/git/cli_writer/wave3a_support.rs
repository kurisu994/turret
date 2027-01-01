//! M1.2 Wave 3A 共享写安全支撑：
//! - 不可变会话活跃校验与严格统一锁序 `session -> launch_gate` 的 `SessionLaunchPermit` 获取（W3A-R2-P1-13）；
//! - 复用 `RepoHandle` 冻结物理节点身份（`FileIdentity`）核验，防同路径替换物理仓库（W3A-R2-P0-10）；
//! - 区分“启动前取消”与“启动后取消结果未知”的结构化取消错误构造（W3A-R2-P1-14）；
//! - 临写前同步 HEAD 探测与原始字节 `packed-refs` 解析（W3A-R2-P0-08）；
//! - 写后刷新/探针失败时的结构化完成状态与已知主写结论保留（W3A-R2-P1-06）；
//! - 结构化逐行致命与次生错误分类，防普通文件名误触发致命错误（W3A-R2-P1-05）。

pub(super) use super::wave3a_gitlink_guard::{
    build_tree_entries_from_index_stage0, check_gitlink_and_nested_repo_transitions_sync,
    parse_ls_tree_with_types_z, read_index_gitlink_paths_readonly,
    read_tree_entries_with_types_readonly,
};
pub(super) use super::wave3a_worktree_guard::{
    capture_frozen_path_presences_sync, collect_protected_worktree_paths,
    find_index_conflicts_with_protected_paths, find_tree_conflicts_with_protected_paths,
    git_rel_bytes_to_worktree_path, is_nested_git_repo_dir_sync, probe_frozen_path_presence_sync,
    verify_frozen_path_presences_sync, DiskEntryKind, FrozenPathPresence,
};
use super::branch_ref_check::read_exact_ref_oid;
use super::write_support::{build_readonly_aux_git_command, path_for_git_env};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::git::state;
use crate::ipc::{AppError, HeadKind, RepoSnapshot, sanitize_json_value};
use crate::repo_manager::{
    derive_repo_id, resolve_canonical_repo_paths, RepoHandle, RepoSessionToken,
    SessionLaunchPermit, WriteContext,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 写操作主命令结束后的结构化完成语义（供写后重扫或探针失败包装精准区分，W3A-R2-P1-06 / W3A-R3-P1-04）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WriteCompletionStatus {
    /// 主写入已确认完全成功
    Succeeded,
    /// 主写入已部分落地但产生冲突，需用户处理
    PartialWithConflicts,
    /// 例如 Pop 应用成功但删除尚未完成或未确认
    PartialAppliedNotDropped,
    /// 主写入已启动或探针失败导致结果无法确认
    OutcomeUnknown,
}

impl WriteCompletionStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::PartialWithConflicts => "partial_with_conflicts",
            Self::PartialAppliedNotDropped => "partial_applied_not_dropped",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

/// 写后冲突探针三态结果（W3A-R3-P1-04：严格区分已确认无冲突、已确认冲突与探针失败未知，绝不将失败伪装为无冲突）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PostWriteConflictState {
    Clean,
    Conflicts,
    Unknown { probe_error: String },
}

impl PostWriteConflictState {
    /// 序列化为结构化状态标签
    pub(super) fn as_str(&self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Conflicts => "conflicts",
            Self::Unknown { .. } => "unknown",
        }
    }

    /// 已知布尔值（未知时返回 `None`，避免误写为 `false`）
    pub(super) fn known_bool(&self) -> Option<bool> {
        match self {
            Self::Clean => Some(false),
            Self::Conflicts => Some(true),
            Self::Unknown { .. } => None,
        }
    }

    /// 提取探针失败错误详情（已存在时）
    pub(super) fn probe_error(&self) -> Option<&str> {
        match self {
            Self::Unknown { probe_error } => Some(probe_error.as_str()),
            _ => None,
        }
    }
}

/// 校验不可变仓库会话令牌处于活跃态且仍为当前活跃会话
pub(super) fn ensure_active_wave3a_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    repo_id: &str,
    operation_id: &str,
    op_label: &str,
) -> Result<(), AppError> {
    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{repo_id}'（代次 {}）已关闭，已拒绝执行{op_label}",
                session_token.session_generation()
            ),
            Some(operation_id.to_string()),
            Some(cur_state),
            Some(cur_index),
        ));
    }
    Ok(())
}

/// 复用 `RepoHandle` 冻结的规范路径与物理目录节点身份（worktree / git_dir / common_dir `FileIdentity`）同步复核（W3A-R2-P0-10）
pub(super) fn verify_handle_live_identity_sync(
    handle: &RepoHandle,
    ctx: &WriteContext,
) -> Result<(), AppError> {
    handle.verify_live_worktree_identity_sync(Some(ctx.operation_id.clone()))
}

/// 复用 `RepoHandle` 冻结的规范路径与物理目录节点身份异步复核（W3A-R2-P0-10）
pub(super) async fn verify_handle_live_identity_async(
    handle: &RepoHandle,
    ctx: &WriteContext,
) -> Result<(), AppError> {
    handle
        .verify_live_worktree_identity_async(Some(ctx.operation_id.clone()))
        .await
}

/// 在子进程启动紧邻前同步核验物理仓库身份并按统一锁序 `session -> launch_gate` 获取 `SessionLaunchPermit`（W3A-R2-P1-13 / W3A-R2-P0-10）：
/// - 先在未持任何锁时复核冻结物理节点身份（防同路径目录替换）；
/// - 再经 `handle.try_acquire_current_session_launch_permit` 单一锁序原子核验会话并获取许可，
///   持有许可期间绝不再获取 `session` 或 `state` 锁，彻底消除锁序反转死锁。
pub(super) fn acquire_wave3a_spawn_permit<'a>(
    handle: &RepoHandle,
    session_token: &'a RepoSessionToken,
    ctx: &WriteContext,
    op_label: &str,
) -> Result<SessionLaunchPermit<'a>, AppError> {
    verify_handle_live_identity_sync(handle, ctx)?;
    handle
        .try_acquire_current_session_launch_permit(session_token)
        .ok_or_else(|| {
            let (cur_state, cur_index) = handle.current_versions();
            AppError::stale_state(
                format!(
                    "仓库会话 '{}'（代次 {}）已关闭或已被新会话替换，已中止{op_label}",
                    ctx.repo_id,
                    session_token.session_generation()
                ),
                Some(ctx.operation_id.clone()),
                Some(cur_state),
                Some(cur_index),
            )
        })
}

/// 在本地写操作最终交付响应前零 `.await` 复核不可变 `RepoSessionToken`（W3A-R3-P1-05）：
/// 若会话在写后重扫或异步摘要读取期间已关闭/换代，拒绝交付已失效会话的仓库快照，
/// 但在 `StaleState` 结构化 `details` 中完整保留确定写入结论与必要的恢复诊断。
#[allow(clippy::too_many_arguments)]
pub(super) fn ensure_wave3a_session_before_delivery(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    operation_id: &str,
    completed_action: &str,
    op_label: &str,
    completion_status: WriteCompletionStatus,
    known_outcome: serde_json::Value,
    rescan_err: Option<&AppError>,
    post_probe_error: Option<&str>,
) -> Result<(), AppError> {
    if !session_token.is_closed() && handle.is_session_token_current(session_token) {
        return Ok(());
    }
    let (cur_state, cur_index) = handle.current_versions();
    let write_succeeded = matches!(completion_status, WriteCompletionStatus::Succeeded);
    let partial_write = matches!(
        completion_status,
        WriteCompletionStatus::PartialWithConflicts
            | WriteCompletionStatus::PartialAppliedNotDropped
    );
    let outcome_unknown = matches!(completion_status, WriteCompletionStatus::OutcomeUnknown);

    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_string(),
        serde_json::Value::String("session_closed_after_write_completed".to_string()),
    );
    details.insert("sessionClosed".to_string(), serde_json::Value::Bool(true));
    details.insert(
        "staleSessionToken".to_string(),
        serde_json::Value::Bool(true),
    );
    details.insert(
        "sessionGeneration".to_string(),
        serde_json::json!(session_token.session_generation()),
    );
    details.insert("writeCompleted".to_string(), serde_json::Value::Bool(true));
    details.insert(
        "completedAction".to_string(),
        serde_json::Value::String(completed_action.to_string()),
    );
    details.insert(
        "writeOutcomeStatus".to_string(),
        serde_json::Value::String(completion_status.as_str().to_string()),
    );
    details.insert(
        "writeSucceeded".to_string(),
        serde_json::Value::Bool(write_succeeded),
    );
    details.insert(
        "partialWrite".to_string(),
        serde_json::Value::Bool(partial_write),
    );
    details.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(outcome_unknown),
    );
    details.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    details.insert("knownOutcome".to_string(), known_outcome);
    if let Some(re) = rescan_err {
        details.insert("refreshFailed".to_string(), serde_json::Value::Bool(true));
        details.insert("needsRecovery".to_string(), serde_json::Value::Bool(true));
        details.insert(
            "rescanError".to_string(),
            serde_json::Value::String(re.message.clone()),
        );
        details.insert(
            "rescanErrorCode".to_string(),
            serde_json::Value::String(format!("{:?}", re.code)),
        );
    }
    if let Some(probe_err) = post_probe_error {
        details.insert(
            "postProbeError".to_string(),
            serde_json::Value::String(probe_err.to_string()),
        );
    }

    let summary_msg = if rescan_err.is_some() {
        format!(
            "{op_label}已执行（且写后重扫失败），但仓库会话 '{}'（代次 {}）在交付前已关闭，已拒绝返回过期仓库快照；禁止自动重试",
            handle.repo_id(),
            session_token.session_generation()
        )
    } else {
        format!(
            "{op_label}已执行，但仓库会话 '{}'（代次 {}）在交付响应前已关闭，已拒绝返回过期仓库快照；禁止自动重试",
            handle.repo_id(),
            session_token.session_generation()
        )
    };
    Err(AppError::stale_state(
        summary_msg,
        Some(operation_id.to_string()),
        Some(cur_state),
        Some(cur_index),
    )
    .with_sanitized_details(serde_json::Value::Object(details)))
}

/// 当受监管写子进程执行器返回 `Err` 时，按实际 `process_spawned` 标志保留写入不确定性（W3A-R3-P1-08）：
/// - 若子进程尚未启动（`process_spawned == false`）：原样透传前置/启动错误，不误标为已启动；
/// - 若子进程已启动（`process_spawned == true`）：保留原错误码与诊断，补全 `writeStarted` / `processSpawned` /
///   `writeOutcomeUncertain` / `writeOutcomeStatus` / `autoRetryAllowed: false` 并置 `retryable = false`。
pub(super) fn enrich_spawned_process_failure_error(
    mut err: AppError,
    operation_id: &str,
    op_label: &str,
    completed_action: &str,
    process_spawned: bool,
    extra_fields: Option<serde_json::Map<String, serde_json::Value>>,
) -> AppError {
    if err.operation_id.is_none() {
        err.operation_id = Some(operation_id.to_string());
    }
    if !process_spawned {
        return err;
    }
    err.retryable = false;
    let mut extra = extra_fields.unwrap_or_default();
    extra.insert(
        "reason".to_string(),
        serde_json::Value::String("spawned_write_process_abnormal_failure".to_string()),
    );
    extra.insert(
        "completedAction".to_string(),
        serde_json::Value::String(completed_action.to_string()),
    );
    extra.insert("writeStarted".to_string(), serde_json::Value::Bool(true));
    extra.insert("processSpawned".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "writeOutcomeStatus".to_string(),
        serde_json::Value::String(WriteCompletionStatus::OutcomeUnknown.as_str().to_string()),
    );
    extra.insert("writeSucceeded".to_string(), serde_json::Value::Bool(false));
    extra.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
    if !err.message.contains("已启动") {
        err.message = crate::ipc::sanitize_diagnostic(&format!(
            "{op_label}子进程已启动后发生异常退出，实际写入结果不确定且禁止自动重试（请以刷新后的仓库状态为准）：{}",
            err.message
        ));
    }
    err
}

/// 判定已启动并结束（非取消）的 `CommandOutput` 是否属于超时、流排空超时或被信号终止（W3A-R4-P1-01）
pub(super) fn is_abnormal_spawned_write_output(output: &CommandOutput) -> bool {
    !output.cancelled
        && !output.success
        && (output.timed_out || output.stream_drain_timed_out || output.status_code.is_none())
}

/// 当已启动的本地写子进程以超时、流排空超时或信号退出返回 `Ok(CommandOutput)` 时，
/// 统一保留原始脱敏诊断并补全写入不确定性、禁止自动重试与原因标签（W3A-R4-P1-01）
#[allow(clippy::too_many_arguments)]
pub(super) fn enrich_spawned_abnormal_output_error(
    output: &CommandOutput,
    operation_id: &str,
    git_context: &str,
    op_label: &str,
    completed_action: &str,
    process_spawned: bool,
    diagnostic_output: Option<String>,
    extra_fields: Option<serde_json::Map<String, serde_json::Value>>,
) -> AppError {
    let mut err = output.to_git_error(git_context, Some(operation_id.to_string()));
    if err.operation_id.is_none() {
        err.operation_id = Some(operation_id.to_string());
    }
    if !process_spawned {
        if let Some(extra) = extra_fields {
            err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
        }
        return err;
    }

    let (reason, cause_label) = if output.stream_drain_timed_out {
        ("git_command_stream_drain_timed_out", "输出流排空超时")
    } else if output.timed_out {
        ("git_command_timed_out", "执行超时")
    } else {
        ("git_command_terminated_by_signal", "被外部信号终止")
    };
    let terminated_by_signal =
        !output.timed_out && !output.stream_drain_timed_out && output.status_code.is_none();

    err.retryable = false;
    let mut extra = extra_fields.unwrap_or_default();
    extra.insert(
        "reason".to_string(),
        serde_json::Value::String(reason.to_string()),
    );
    extra.insert(
        "completedAction".to_string(),
        serde_json::Value::String(completed_action.to_string()),
    );
    extra.insert("writeStarted".to_string(), serde_json::Value::Bool(true));
    extra.insert("processSpawned".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "writeOutcomeStatus".to_string(),
        serde_json::Value::String(WriteCompletionStatus::OutcomeUnknown.as_str().to_string()),
    );
    extra.insert("writeSucceeded".to_string(), serde_json::Value::Bool(false));
    extra.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert(
        "timedOut".to_string(),
        serde_json::Value::Bool(output.timed_out),
    );
    extra.insert(
        "streamDrainTimedOut".to_string(),
        serde_json::Value::Bool(output.stream_drain_timed_out),
    );
    extra.insert(
        "terminatedBySignal".to_string(),
        serde_json::Value::Bool(terminated_by_signal),
    );
    if let Some(diag) = diagnostic_output {
        if !diag.trim().is_empty() {
            extra.insert(
                "diagnostic".to_string(),
                serde_json::Value::String(diag),
            );
        }
    }
    err.details = Some(merge_sanitized_error_details(err.details.take(), extra));
    err.message = crate::ipc::sanitize_diagnostic(&format!(
        "{op_label}子进程已启动后{cause_label}，实际写入结果不确定且禁止自动重试（请以刷新后的仓库状态为准）：{}",
        err.message
    ));
    err
}

/// 构造隔离临时对象库（`GIT_OBJECT_DIRECTORY` + `GIT_ALTERNATE_OBJECT_DIRECTORIES`）的只读辅助 Git 命令，
/// 确保 `merge-tree --write-tree` / `write-tree` / `apply --cached` 推演产生的临时对象绝不污染真实 `.git/objects`（W3A-R4-P0-01 / P0-02 / P0-03）
pub(super) fn build_isolated_odb_aux_git_command(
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
            "拼接隔离对象库 GIT_ALTERNATE_OBJECT_DIRECTORIES 失败: {err}"
        ))
    })?;
    let mut cmd = build_readonly_aux_git_command(runner, ctx, args, extra_envs)?;
    cmd.env("GIT_OBJECT_DIRECTORY", path_for_git_env(temp_odb_dir));
    cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", joined_alternates);
    Ok(cmd)
}

/// 构造区分“启动前零写入取消”与“子进程已启动后取消（结果未知）”的取消错误（W3A-R2-P1-14）
pub(super) fn build_cancelled_write_error(
    operation_id: &str,
    op_label: &str,
    process_spawned: bool,
) -> AppError {
    if !process_spawned {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{op_label}在启动前已取消（未执行写入）"),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "cancelled_before_process_spawn",
            "writeStarted": false,
            "writeOutcomeUncertain": false,
        }));
    }
    AppError::cancelled(
        Some(operation_id.to_string()),
        format!(
            "{op_label}在执行中途已取消并终止进程树，但子进程已启动，磁盘或引用可能已发生部分改动，请以刷新后的最新状态为准"
        ),
        None,
        None,
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "cancelled_after_process_spawned",
        "writeStarted": true,
        "writeOutcomeUncertain": true,
        "autoRetryAllowed": false,
    }))
}

/// 同步复核仓库规范路径身份（保留供其他未修改写路径兼容调用；推荐优先调用 `verify_handle_live_identity_sync`）
#[allow(dead_code)]
pub(super) fn verify_write_context_identity_sync(ctx: &WriteContext) -> Result<(), AppError> {
    let actual = resolve_canonical_repo_paths(&ctx.worktree_root).map_err(|err| {
        AppError::stale_state(
            format!(
                "仓库规范路径在写入前失效或发生漂移（'{}'）：{}",
                ctx.worktree_root.display(),
                err.message
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
    })?;
    if actual.worktree_root == ctx.worktree_root
        && actual.git_dir == ctx.git_dir
        && actual.common_dir == ctx.common_dir
        && actual.is_linked_worktree == ctx.is_linked_worktree
        && derive_repo_id(&actual.git_dir) == ctx.repo_id
    {
        Ok(())
    } else {
        Err(AppError::stale_state(
            format!(
                "仓库规范身份在写入前发生漂移（预期 git_dir='{}'，实际 '{}'）",
                ctx.git_dir.display(),
                actual.git_dir.display(),
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ))
    }
}

/// 纯磁盘同步解析仓库实时 HEAD 状态（返回 `(head_kind, head_branch, head_oid)`），用于临写前零 await 复核
pub(super) fn probe_disk_head_exact_sync(
    git_dir: &Path,
    common_dir: &Path,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let head_path = git_dir.join("HEAD");
    let raw = fs::read_to_string(&head_path).map_err(|err| {
        AppError::io_error(format!(
            "读取仓库 HEAD 文件 '{}' 失败: {err}",
            head_path.display()
        ))
    })?;
    let trimmed = raw.trim();
    if let Some(ref_target) = trimmed.strip_prefix("ref:") {
        let ref_name = ref_target.trim();
        let branch = ref_name.strip_prefix("refs/heads/").map(ToString::to_string);
        let resolved_oid = resolve_ref_oid_from_files_sync(git_dir, common_dir, ref_name)?;
        match resolved_oid {
            Some(oid) => Ok((HeadKind::Normal, branch, Some(oid))),
            None => Ok((HeadKind::Unborn, branch, None)),
        }
    } else if matches!(trimmed.len(), 40 | 64) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok((HeadKind::Detached, None, Some(trimmed.to_ascii_lowercase())))
    } else {
        Err(AppError::io_error(format!(
            "无法解析仓库 HEAD 文件 '{}' 内容",
            head_path.display()
        )))
    }
}

/// 纯只读精准引用状态（兼容 `files` 与 `reftable` 双引用后端，严格保留禁止解引用语义，W4A-R4-P1-01）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DirectRefOidState {
    /// 引用不存在
    Missing,
    /// 引用本身是符号引用（携带直接单跳目标，绝不解引用视作直接对象 OID）
    Symbolic(String),
    /// 直接对象引用（40/64 位小写十六进制 OID）
    Direct(String),
}

/// 经标准只读 Git 命令读取单个完整引用的精确状态（先 `symbolic-ref -q --no-recurse` 拦截符号引用，再 `show-ref --verify` 读取 OID，
/// 均设 `GIT_OPTIONAL_LOCKS=0`、`LC_ALL=C`，天然兼容 `files` 与 `reftable` 并严格禁止解引用，W4A-R4-P1-01）
pub(super) async fn read_direct_ref_oid_no_deref_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<DirectRefOidState, AppError> {
    let sym_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("--no-recurse"),
        OsString::from("--"),
        OsString::from(full_ref),
    ];
    let mut sym_cmd = build_readonly_aux_git_command(runner, ctx, &sym_args, extra_envs)?;
    sym_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    sym_cmd.env("LC_ALL", "C");
    sym_cmd.env("LANG", "C");
    sym_cmd.env("LANGUAGE", "C");
    let sym_out = runner
        .run_command(sym_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if sym_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "复核引用状态已取消",
            None,
            None,
        ));
    }
    if sym_out.success {
        let raw_target = sym_out.stdout_lossy();
        let target = raw_target
            .strip_suffix('\n')
            .unwrap_or(&raw_target)
            .strip_suffix('\r')
            .unwrap_or(raw_target.strip_suffix('\n').unwrap_or(&raw_target))
            .to_string();
        return Ok(DirectRefOidState::Symbolic(target));
    }
    if !(sym_out.status_code == Some(1) && sym_out.stderr_lossy().trim().is_empty()) {
        return Err(AppError::git_error(
            format!("只读复核引用 '{full_ref}' 是否为符号引用失败"),
            sym_out.status_code,
            Some(sym_out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }

    match read_exact_ref_oid(runner, ctx, full_ref, extra_envs).await? {
        Some(oid) => Ok(DirectRefOidState::Direct(oid)),
        None => Ok(DirectRefOidState::Missing),
    }
}

/// 单次经标准只读 `git --no-optional-locks for-each-ref` 读取当前仓库全部 `refs/tags/*` 的非解引用精确状态映射
/// （天然兼容 `files` 与 `reftable`，以原始字节 `Vec<u8>` 为引用名键绝不经 `from_utf8_lossy` 混淆非 UTF-8 标签名，
/// 遇 `%(symref)` 非空记录为 `Symbolic` 而绝不解引用视作直接标签 OID，W4A-R4-P1-01 / W4A-R5-P1-02）
pub(super) async fn read_direct_tag_oids_no_deref_map_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeMap<Vec<u8>, DirectRefOidState>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("for-each-ref"),
        OsString::from("--format=%(refname)%00%(objectname)%00%(symref)"),
        OsString::from("refs/tags"),
    ];
    let mut cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("LANGUAGE", "C");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "复核本地标签引用快照已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            "只读复核本地标签引用快照失败",
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }

    let mut map: BTreeMap<Vec<u8>, DirectRefOidState> = BTreeMap::new();
    for raw_line in out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut cols = line.splitn(3, |&b| b == 0);
        let (Some(ref_b), Some(oid_b), Some(sym_b)) = (cols.next(), cols.next(), cols.next())
        else {
            continue;
        };
        if !ref_b.starts_with(b"refs/tags/") {
            continue;
        }
        let sym_raw = sym_b.strip_suffix(b"\r").unwrap_or(sym_b);
        if !sym_raw.is_empty() {
            let symref = String::from_utf8_lossy(sym_raw).into_owned();
            map.insert(ref_b.to_vec(), DirectRefOidState::Symbolic(symref));
            continue;
        }
        let oid = String::from_utf8_lossy(oid_b).trim().to_ascii_lowercase();
        if matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            map.insert(ref_b.to_vec(), DirectRefOidState::Direct(oid));
        }
    }
    Ok(map)
}

/// 纯磁盘同步按 loose ref -> packed-refs（原始字节精确解析）顺序解析引用 OID（支持间接 symbolic ref 最多 8 层防环）
pub(super) fn resolve_ref_oid_from_files_sync(
    git_dir: &Path,
    common_dir: &Path,
    ref_name: &str,
) -> Result<Option<String>, AppError> {
    let mut current_ref = ref_name.to_string();
    for _depth in 0..8 {
        let mut loose_rel = PathBuf::new();
        for seg in current_ref.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return Err(AppError::invalid_input(format!(
                    "非法的引用路径 '{current_ref}'"
                )));
            }
            loose_rel.push(seg);
        }
        let loose_candidates = if git_dir != common_dir {
            vec![git_dir.join(&loose_rel), common_dir.join(&loose_rel)]
        } else {
            vec![common_dir.join(&loose_rel)]
        };
        let mut found_loose: Option<String> = None;
        for cand in loose_candidates {
            match fs::read_to_string(&cand) {
                Ok(content) => {
                    found_loose = Some(content);
                    break;
                }
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "读取松散引用文件 '{}' 失败: {err}",
                        cand.display()
                    )));
                }
            }
        }
        if let Some(content) = found_loose {
            let trimmed = content.trim();
            if let Some(next_sym) = trimmed.strip_prefix("ref:") {
                current_ref = next_sym.trim().to_string();
                continue;
            }
            if matches!(trimmed.len(), 40 | 64) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(Some(trimmed.to_ascii_lowercase()));
            }
            return Ok(None);
        }

        // 回退按原始字节精确查询 packed-refs（不因其他非 UTF-8 引用失败，也不对引用名宽松 trim）
        let packed_path = common_dir.join("packed-refs");
        match fs::read(&packed_path) {
            Ok(packed_bytes) => {
                let target_bytes = current_ref.as_bytes();
                for raw_line in packed_bytes.split(|&b| b == b'\n') {
                    let clean = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
                    if clean.is_empty() || clean[0] == b'#' || clean[0] == b'^' {
                        continue;
                    }
                    if let Some(sp) = clean.iter().position(|&b| b == b' ') {
                        let oid_bytes = &clean[..sp];
                        let name_bytes = &clean[sp + 1..];
                        if name_bytes == target_bytes
                            && matches!(oid_bytes.len(), 40 | 64)
                            && oid_bytes.iter().all(u8::is_ascii_hexdigit)
                        {
                            if let Ok(oid_str) = std::str::from_utf8(oid_bytes) {
                                return Ok(Some(oid_str.to_ascii_lowercase()));
                            }
                        }
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取 packed-refs 文件 '{}' 失败: {err}",
                    packed_path.display()
                )));
            }
        }
        return Ok(None);
    }
    Err(AppError::io_error(format!(
        "解析符号引用 '{ref_name}' 时超过最大递归深度"
    )))
}

/// 将增量恢复键合并到 `AppError.details` 并经统一脱敏（保留已有字段，绝不覆盖原始错误）
pub(super) fn merge_sanitized_error_details(
    existing: Option<serde_json::Value>,
    extra: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Value {
    let mut map = match existing {
        Some(serde_json::Value::Object(obj)) => obj,
        Some(other) => {
            let mut wrapper = serde_json::Map::new();
            wrapper.insert("previousDetails".to_string(), other);
            wrapper
        }
        None => serde_json::Map::new(),
    };
    for (k, v) in extra {
        map.insert(k, v);
    }
    sanitize_json_value(serde_json::Value::Object(map))
}

/// 当主写入已经执行（成功、冲突部分完成或结果未知）但写后重扫失败时，保留精确的完成状态、
/// 最后已知旧快照元信息（绝不把旧快照 HEAD 冒充当前 HEAD）与全部已知主写结果（W3A-R2-P1-06）
pub(super) fn enrich_post_write_rescan_failure_with_status(
    mut rescan_err: AppError,
    operation_id: &str,
    last_known_snapshot: &RepoSnapshot,
    completed_action: &str,
    completion_status: WriteCompletionStatus,
    known_outcome: serde_json::Value,
    post_probe_error: Option<&str>,
) -> AppError {
    if rescan_err.operation_id.is_none() {
        rescan_err.operation_id = Some(operation_id.to_string());
    }
    let write_succeeded = matches!(completion_status, WriteCompletionStatus::Succeeded);
    let partial_write = matches!(
        completion_status,
        WriteCompletionStatus::PartialWithConflicts
            | WriteCompletionStatus::PartialAppliedNotDropped
    );
    let outcome_unknown = matches!(completion_status, WriteCompletionStatus::OutcomeUnknown);

    let mut extra = serde_json::Map::new();
    extra.insert(
        "writeOutcomeStatus".to_string(),
        serde_json::Value::String(completion_status.as_str().to_string()),
    );
    extra.insert(
        "writeSucceeded".to_string(),
        serde_json::Value::Bool(write_succeeded),
    );
    extra.insert(
        "partialWrite".to_string(),
        serde_json::Value::Bool(partial_write),
    );
    extra.insert(
        "writeOutcomeUncertain".to_string(),
        serde_json::Value::Bool(outcome_unknown),
    );
    extra.insert("refreshFailed".to_string(), serde_json::Value::Bool(true));
    extra.insert("needsRecovery".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert(
        "reason".to_string(),
        serde_json::Value::String("post_write_rescan_failed".to_string()),
    );
    extra.insert(
        "completedAction".to_string(),
        serde_json::Value::String(completed_action.to_string()),
    );
    extra.insert("knownOutcome".to_string(), known_outcome);
    extra.insert(
        "snapshotStateVersion".to_string(),
        serde_json::json!(last_known_snapshot.state_version),
    );
    extra.insert(
        "lastKnownSnapshotStateVersion".to_string(),
        serde_json::json!(last_known_snapshot.state_version),
    );
    extra.insert(
        "lastKnownSnapshotIndexVersion".to_string(),
        serde_json::json!(last_known_snapshot.index_version),
    );
    extra.insert(
        "lastKnownSnapshotHeadOid".to_string(),
        serde_json::json!(last_known_snapshot.head_oid),
    );
    if let Some(probe_err) = post_probe_error {
        extra.insert(
            "postProbeError".to_string(),
            serde_json::Value::String(probe_err.to_string()),
        );
    }
    rescan_err.details = Some(merge_sanitized_error_details(
        rescan_err.details.take(),
        extra,
    ));
    rescan_err.with_latest_versions(
        Some(last_known_snapshot.state_version),
        Some(last_known_snapshot.index_version),
    )
}

/// 兼容默认完全成功状态的写后重扫失败包装入口（仅测试用）
#[cfg(test)]
pub(super) fn enrich_post_write_rescan_failure(
    rescan_err: AppError,
    operation_id: &str,
    fallback_snapshot: &RepoSnapshot,
    completed_action: &str,
    known_outcome: serde_json::Value,
) -> AppError {
    enrich_post_write_rescan_failure_with_status(
        rescan_err,
        operation_id,
        fallback_snapshot,
        completed_action,
        WriteCompletionStatus::Succeeded,
        known_outcome,
        None,
    )
}

/// 判断单行是否为 Git 标准冲突或合并过程信息行（这些行可能携带任意用户文件名，绝不能触发致命错误关键词匹配，W3A-R2-P1-05）
fn is_benign_conflict_progress_line(lower_trimmed: &str) -> bool {
    lower_trimmed.starts_with("auto-merging ")
        || lower_trimmed.starts_with("conflict (")
        || lower_trimmed.starts_with("merge conflict in ")
        || lower_trimmed.starts_with("removing ")
        || lower_trimmed.starts_with("hint:")
        || lower_trimmed.starts_with("error: could not apply ")
        || lower_trimmed.starts_with("error: failed to merge in the changes")
}

/// 判定非零退出是否包含真实致命错误或次生失败（结构化逐行校验，绝不被含 `corrupt` 等词的普通文件名误触发，W3A-R2-P1-05）
pub(super) fn detect_fatal_or_secondary_failure_reason(
    output: &CommandOutput,
    check_stash_untracked_restore: bool,
) -> Option<&'static str> {
    if output.timed_out || output.stream_drain_timed_out {
        return Some("git_command_timed_out");
    }
    match output.status_code {
        None => return Some("git_terminated_by_signal"),
        Some(1) => {}
        Some(_) => return Some("git_non_conflict_exit_code"),
    }

    let stderr_text = output.stderr_lossy();
    let stdout_text = output.stdout_lossy();

    // 1. 仅按 Git 标准诊断格式检查 Stash 第三父未跟踪恢复次生失败（逐行过滤，不受普通冲突文件名干扰）
    if check_stash_untracked_restore {
        for raw_line in stderr_text.lines().chain(stdout_text.lines()) {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if is_benign_conflict_progress_line(&lower) {
                continue;
            }
            if lower.ends_with(" already exists, no checkout")
                || lower.starts_with("error: could not restore untracked files from stash")
                || lower.starts_with(
                    "error: the following untracked working tree files would be overwritten",
                )
                || lower.starts_with("error: untracked working tree file ")
                || lower.starts_with("error: failed to restore untracked")
            {
                return Some("stash_untracked_restore_failed");
            }
        }
    }

    // 2. 按 Git 标准错误行头（`fatal:` 与限定 `error:` 系统故障格式）判定致命错误，绝不对普通冲突/文件路径行做全文子串扫描
    const ERROR_LINE_PREFIXES: &[&str] = &[
        "error: bad object",
        "error: corrupt ",
        "error: object file ",
        "error: unable to read ",
        "error: unable to write ",
        "error: unable to unlink ",
        "error: unable to create ",
        "error: could not write ",
        "error: could not read ",
        "error: cannot lock ref ",
        "error: cannot stat ",
        "error: permission denied",
        "error: insufficient permission",
        "error: gpg failed to sign the data",
        "error: failed to sign the data",
        "error: short read ",
        "error: inflate:",
    ];

    for raw_line in stderr_text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if is_benign_conflict_progress_line(&lower) {
            continue;
        }
        if lower.starts_with("fatal:") {
            return Some("git_fatal_or_secondary_error");
        }
        if ERROR_LINE_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        {
            return Some("git_fatal_or_secondary_error");
        }
    }

    None
}

/// 校验非空合法十六进制提交 OID（40 位 SHA-1 或 64 位 SHA-256）
pub(super) fn is_valid_hex_oid(raw: &str) -> bool {
    matches!(raw.len(), 40 | 64) && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 解析仓库当前期望的对象哈希长度（SHA-1 返回 40，SHA-256 返回 64）
pub(super) fn expected_repo_oid_len(git_dir: &Path, common_dir: &Path) -> usize {
    let config_path = common_dir.join("config");
    if let Ok(raw) = fs::read_to_string(&config_path) {
        let mut in_extensions = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_extensions = trimmed.eq_ignore_ascii_case("[extensions]");
                continue;
            }
            if in_extensions {
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("objectformat")
                        && v.trim().eq_ignore_ascii_case("sha256")
                    {
                        return 64;
                    }
                }
            }
        }
    }
    let _ = state::resolve_git_paths(git_dir);
    40
}
