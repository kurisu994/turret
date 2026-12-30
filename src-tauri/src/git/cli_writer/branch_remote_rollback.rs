//! F1 远端跟踪分支失败安全回滚与独立终态复核：
//! - 严格条件撤销仅归属本次操作的配置键（禁用无条件 `--unset-all`，R2-P0-01）；
//! - 未检出分支删除前核查全部主/linked worktree 占用与 OID 不变（R2-P1-05）；
//! - 全程使用独立未取消上下文与三态探针，杜绝取消/探测失败误报已回滚（R2-P1-06）。

use super::branch_ref_check::{
    find_worktree_using_branch_with_cancel, probe_local_branch_ref_state_with_cancel,
    read_branch_upstream_ref_with_cancel, read_exact_ref_oid_with_cancel, LocalBranchRefState,
};
use super::branch_remote_config::read_local_branch_config_all_values_with_cancel;
use super::branch_remote_track::ResolvedTrackableRemoteRef;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, compute_index_fingerprint_async, probe_state_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader::IndexFingerprint;
use crate::git::state::RepoStateProbe;
use crate::ipc::{sanitize_json_value, AppError};
use crate::platform::AuthMode;
use crate::repo_manager::WriteContext;
use std::ffi::OsString;

/// 独立终态探针三态结果：严格区分「确认存在」「确认不存在」「探测失败/状态未知」（R2-P1-06）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FinalProbeState<T> {
    ConfirmedPresent(T),
    ConfirmedAbsent,
    ProbeFailed(String),
}

/// 终态复核汇总分类结果（供生产与纯函数单测共用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FinalTrackingFailureVerdict {
    pub partial_write: bool,
    pub rolled_back: bool,
    pub state_unknown: bool,
    pub reason: &'static str,
}

/// 根据回滚结果与各项独立终态探针（无静默吞错）计算准确失败终态分类（R2-P1-06 / R3-P1-03 / R3-P1-05）：
/// - 只要任一必要终态探针（含分支引用、upstream、remote/merge 配置、HEAD、Index 及回滚前占用/引用探针）失败，
///   即不可宣称 `rolled_back`，必归类为 `state_unknown = true`、`partial_write = true`。
#[allow(clippy::too_many_arguments)]
pub(super) fn classify_final_tracking_failure(
    rollback_attempted: bool,
    rollback_succeeded: bool,
    branch_state: &FinalProbeState<String>,
    upstream_state: &FinalProbeState<Option<String>>,
    remote_cfg_state: &FinalProbeState<Vec<String>>,
    merge_cfg_state: &FinalProbeState<Vec<String>>,
    head_changed_state: &FinalProbeState<bool>,
    index_changed_state: &FinalProbeState<bool>,
    extra_probe_failed: bool,
) -> FinalTrackingFailureVerdict {
    let any_probe_failed = extra_probe_failed
        || matches!(branch_state, FinalProbeState::ProbeFailed(_))
        || matches!(upstream_state, FinalProbeState::ProbeFailed(_))
        || matches!(remote_cfg_state, FinalProbeState::ProbeFailed(_))
        || matches!(merge_cfg_state, FinalProbeState::ProbeFailed(_))
        || matches!(head_changed_state, FinalProbeState::ProbeFailed(_))
        || matches!(index_changed_state, FinalProbeState::ProbeFailed(_));

    let confirmed_branch_absent = matches!(branch_state, FinalProbeState::ConfirmedAbsent);
    let confirmed_remote_absent = matches!(remote_cfg_state, FinalProbeState::ConfirmedAbsent);
    let confirmed_merge_absent = matches!(merge_cfg_state, FinalProbeState::ConfirmedAbsent);
    let confirmed_head_unchanged =
        matches!(head_changed_state, FinalProbeState::ConfirmedPresent(false));
    let confirmed_index_unchanged = matches!(
        index_changed_state,
        FinalProbeState::ConfirmedPresent(false)
    );

    let confirmed_rolled_back = rollback_attempted
        && rollback_succeeded
        && !any_probe_failed
        && confirmed_branch_absent
        && confirmed_remote_absent
        && confirmed_merge_absent
        && confirmed_head_unchanged
        && confirmed_index_unchanged;

    if confirmed_rolled_back {
        FinalTrackingFailureVerdict {
            partial_write: false,
            rolled_back: true,
            state_unknown: false,
            reason: "upstream_config_failed_rolled_back",
        }
    } else if any_probe_failed {
        FinalTrackingFailureVerdict {
            partial_write: true,
            rolled_back: false,
            state_unknown: true,
            reason: "upstream_config_failed_state_unknown",
        }
    } else {
        FinalTrackingFailureVerdict {
            partial_write: true,
            rolled_back: false,
            state_unknown: false,
            reason: "upstream_config_failed_partial_write",
        }
    }
}

/// 创建命令启动后收到取消信号的独立终态分类（R3-P1-04）：
/// - 全部探针成功且确认分支、配置、HEAD、Index 均无任何变化时才返回纯取消（`partial_write = false`）；
/// - 任一探针失败归类为 `state_unknown = true, partial_write = true`；
/// - 任意仓库状态已变更归类为 `partial_write = true, state_unknown = false`。
pub(super) fn classify_tracked_create_cancellation(
    branch_state: &FinalProbeState<String>,
    upstream_state: &FinalProbeState<Option<String>>,
    remote_cfg_state: &FinalProbeState<Vec<String>>,
    merge_cfg_state: &FinalProbeState<Vec<String>>,
    head_changed_state: &FinalProbeState<bool>,
    index_changed_state: &FinalProbeState<bool>,
) -> FinalTrackingFailureVerdict {
    let any_probe_failed = matches!(branch_state, FinalProbeState::ProbeFailed(_))
        || matches!(upstream_state, FinalProbeState::ProbeFailed(_))
        || matches!(remote_cfg_state, FinalProbeState::ProbeFailed(_))
        || matches!(merge_cfg_state, FinalProbeState::ProbeFailed(_))
        || matches!(head_changed_state, FinalProbeState::ProbeFailed(_))
        || matches!(index_changed_state, FinalProbeState::ProbeFailed(_));

    if any_probe_failed {
        return FinalTrackingFailureVerdict {
            partial_write: true,
            rolled_back: false,
            state_unknown: true,
            reason: "branch_create_cancelled_state_unknown",
        };
    }

    let any_repo_change = matches!(branch_state, FinalProbeState::ConfirmedPresent(_))
        || matches!(remote_cfg_state, FinalProbeState::ConfirmedPresent(_))
        || matches!(merge_cfg_state, FinalProbeState::ConfirmedPresent(_))
        || matches!(head_changed_state, FinalProbeState::ConfirmedPresent(true))
        || matches!(index_changed_state, FinalProbeState::ConfirmedPresent(true));

    if any_repo_change {
        FinalTrackingFailureVerdict {
            partial_write: true,
            rolled_back: false,
            state_unknown: false,
            reason: "branch_create_cancelled_partial_write",
        }
    } else {
        FinalTrackingFailureVerdict {
            partial_write: false,
            rolled_back: false,
            state_unknown: false,
            reason: "branch_create_cancelled_no_changes",
        }
    }
}

/// 将附加键值安全合并进 `AppError.details` 并执行统一脱敏
fn attach_details_to_error(
    mut err: AppError,
    extra: serde_json::Map<String, serde_json::Value>,
) -> AppError {
    let mut map = match err.details.take() {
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
    err.details = Some(sanitize_json_value(serde_json::Value::Object(map)));
    err
}

/// 安全条件撤销归属于本次操作的单个配置键（R2-P0-01 / R2-P1-06）：
/// - 严禁使用无条件 `--unset-all`；
/// - 仅在写前确凿证明该键不存在、本次确实写入过该值，且独立未取消探针证实当前仅存在唯一一条等于 `expected_value` 的值时，
///   使用 `--unset --fixed-value` 精确撤销并再次探测确认已清空；否则保留现场返回 `false`。
async fn rollback_owned_local_branch_config_value(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    key_suffix: &str,
    expected_value: &str,
    extra_envs: &[(OsString, OsString)],
) -> bool {
    let Ok(current_values) = read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        key_suffix,
        None,
        extra_envs,
    )
    .await
    else {
        return false;
    };

    if current_values.is_empty() {
        return true;
    }
    if current_values.len() != 1 || current_values[0] != expected_value {
        return false;
    }

    let config_key = format!("branch.{branch_name}.{key_suffix}");
    let args = [
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--unset"),
        OsString::from("--fixed-value"),
        OsString::from("--"),
        OsString::from(&config_key),
        OsString::from(expected_value),
    ];
    let Ok(cmd) = build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &args,
        false,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    ) else {
        return false;
    };
    let Ok(output) = runner.run_command(cmd, None, Some(WRITE_GIT_TIMEOUT)).await else {
        return false;
    };
    if !output.success || output.cancelled {
        return false;
    }

    matches!(
        read_local_branch_config_all_values_with_cancel(
            runner,
            ctx,
            branch_name,
            key_suffix,
            None,
            extra_envs,
        )
        .await,
        Ok(after_values) if after_values.is_empty()
    )
}

/// 未检出分支安全回滚结果（保留阻断原因与底层探测错误，R3-P1-03）
struct UnpickedBranchRollbackResult {
    rolled_back: bool,
    block_reason: Option<String>,
    probe_error: Option<String>,
}

/// 在未检出分支且能证明未被主/linked worktree 占用、未被外部改写时，按预期 OID 原子删除刚刚创建的本地分支引用（R2-P1-05 / R2-P1-06 / R3-P1-03）：
/// - 全程使用独立未取消上下文（`cancel = None` + 超时保护）；
/// - 只要发现分支已被任何 worktree 检出/Rebase/Bisect 占用，或当前 OID 不等于 `expected_oid`，或探测失败，一律保守拒绝删除并保留现场。
async fn rollback_unpicked_local_branch_ref_if_safe(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_new_ref: &str,
    expected_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> UnpickedBranchRollbackResult {
    match find_worktree_using_branch_with_cancel(runner, ctx, full_new_ref, None, extra_envs).await
    {
        Ok(Some(owner_wt)) => {
            return UnpickedBranchRollbackResult {
                rolled_back: false,
                block_reason: Some(format!("branch_occupied_by_worktree:{owner_wt}")),
                probe_error: None,
            };
        }
        Err(err) => {
            return UnpickedBranchRollbackResult {
                rolled_back: false,
                block_reason: Some("worktree_probe_failed".to_string()),
                probe_error: Some(format!("worktree_occupation_probe: {}", err.message)),
            };
        }
        Ok(None) => {}
    }

    match probe_local_branch_ref_state_with_cancel(runner, ctx, full_new_ref, None, extra_envs)
        .await
    {
        Ok(LocalBranchRefState::Direct(cur_oid)) if cur_oid == expected_oid => {}
        Ok(LocalBranchRefState::Missing) => {
            return UnpickedBranchRollbackResult {
                rolled_back: true,
                block_reason: None,
                probe_error: None,
            };
        }
        Ok(_) => {
            return UnpickedBranchRollbackResult {
                rolled_back: false,
                block_reason: Some("branch_modified_externally".to_string()),
                probe_error: None,
            };
        }
        Err(err) => {
            return UnpickedBranchRollbackResult {
                rolled_back: false,
                block_reason: Some("branch_ref_probe_failed".to_string()),
                probe_error: Some(format!("branch_ref_probe: {}", err.message)),
            };
        }
    }

    let args = [
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("update-ref"),
        OsString::from("-d"),
        OsString::from("--no-deref"),
        OsString::from("--"),
        OsString::from(full_new_ref),
        OsString::from(expected_oid),
    ];
    let cmd = match build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &args,
        false,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    ) {
        Ok(cmd) => cmd,
        Err(err) => {
            return UnpickedBranchRollbackResult {
                rolled_back: false,
                block_reason: Some("rollback_command_build_failed".to_string()),
                probe_error: Some(err.message),
            };
        }
    };
    let ok = runner
        .run_command(cmd, None, Some(WRITE_GIT_TIMEOUT))
        .await
        .is_ok_and(|out| out.success && !out.cancelled);
    if ok {
        UnpickedBranchRollbackResult {
            rolled_back: true,
            block_reason: None,
            probe_error: None,
        }
    } else {
        UnpickedBranchRollbackResult {
            rolled_back: false,
            block_reason: Some("update_ref_delete_failed".to_string()),
            probe_error: None,
        }
    }
}

/// 独立未取消终态复核采集快照（复用于配置失败回滚与创建命令取消终态复核）
struct TrackedFinalProbeSnapshot {
    branch_state: FinalProbeState<String>,
    upstream_state: FinalProbeState<Option<String>>,
    remote_cfg_state: FinalProbeState<Vec<String>>,
    merge_cfg_state: FinalProbeState<Vec<String>>,
    post_probe_res: Result<RepoStateProbe, AppError>,
    head_changed_state: FinalProbeState<bool>,
    index_changed_state: FinalProbeState<bool>,
    probe_errors: Vec<String>,
}

/// 以独立未取消上下文统一采集分支、upstream、本地追踪配置、HEAD 与 Index 真实终态（R3-P1-04 / R3-P1-05）
#[allow(clippy::too_many_arguments)]
async fn collect_independent_tracking_final_probes(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    full_new_ref: &str,
    pre_probe: &RepoStateProbe,
    pre_index_fp: &IndexFingerprint,
    extra_envs: &[(OsString, OsString)],
    initial_probe_errors: Vec<String>,
) -> TrackedFinalProbeSnapshot {
    let mut probe_errors = initial_probe_errors;

    let branch_state =
        match read_exact_ref_oid_with_cancel(runner, ctx, full_new_ref, None, extra_envs).await {
            Ok(Some(oid)) => FinalProbeState::ConfirmedPresent(oid),
            Ok(None) => FinalProbeState::ConfirmedAbsent,
            Err(err) => {
                probe_errors.push(format!("branch_oid_probe: {}", err.message));
                FinalProbeState::ProbeFailed(err.message)
            }
        };

    let upstream_state = if matches!(branch_state, FinalProbeState::ConfirmedPresent(_)) {
        match read_branch_upstream_ref_with_cancel(runner, ctx, full_new_ref, None, extra_envs)
            .await
        {
            Ok(val) => FinalProbeState::ConfirmedPresent(val),
            Err(err) => {
                probe_errors.push(format!("upstream_probe: {}", err.message));
                FinalProbeState::ProbeFailed(err.message)
            }
        }
    } else {
        FinalProbeState::ConfirmedAbsent
    };

    let remote_cfg_state = match read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        "remote",
        None,
        extra_envs,
    )
    .await
    {
        Ok(vals) if vals.is_empty() => FinalProbeState::ConfirmedAbsent,
        Ok(vals) => FinalProbeState::ConfirmedPresent(vals),
        Err(err) => {
            probe_errors.push(format!("remote_config_probe: {}", err.message));
            FinalProbeState::ProbeFailed(err.message)
        }
    };

    let merge_cfg_state = match read_local_branch_config_all_values_with_cancel(
        runner,
        ctx,
        branch_name,
        "merge",
        None,
        extra_envs,
    )
    .await
    {
        Ok(vals) if vals.is_empty() => FinalProbeState::ConfirmedAbsent,
        Ok(vals) => FinalProbeState::ConfirmedPresent(vals),
        Err(err) => {
            probe_errors.push(format!("merge_config_probe: {}", err.message));
            FinalProbeState::ProbeFailed(err.message)
        }
    };

    let post_probe_res =
        probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides).await;
    let head_changed_state = match &post_probe_res {
        Ok(p) => FinalProbeState::ConfirmedPresent(
            p.head_kind != pre_probe.head_kind
                || p.head_branch != pre_probe.head_branch
                || p.head_oid != pre_probe.head_oid,
        ),
        Err(err) => {
            probe_errors.push(format!("head_probe: {}", err.message));
            FinalProbeState::ProbeFailed(err.message.clone())
        }
    };

    let index_changed_state = match compute_index_fingerprint_async(&ctx.git_dir).await {
        Ok(fp) => FinalProbeState::ConfirmedPresent(!pre_index_fp.content_equals(&fp)),
        Err(err) => {
            probe_errors.push(format!("index_probe: {}", err.message));
            FinalProbeState::ProbeFailed(err.message)
        }
    };

    TrackedFinalProbeSnapshot {
        branch_state,
        upstream_state,
        remote_cfg_state,
        merge_cfg_state,
        post_probe_res,
        head_changed_state,
        index_changed_state,
        probe_errors,
    }
}

/// 跟踪模式下 Git 创建命令（`git checkout -b` / `git branch`）返回取消后执行独立未取消终态复核（R3-P1-04）：
/// - 若确认分支、配置、HEAD 与 Index 均未改变，返回纯取消；
/// - 若分支已创建、HEAD/Index 已变、配置已写入或任一探针失败，返回带部分写入/状态未知标记的结构化取消错误。
#[allow(clippy::too_many_arguments)]
pub(super) async fn finalize_tracked_branch_create_cancellation(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    full_new_ref: &str,
    resolved: &ResolvedTrackableRemoteRef,
    checkout_after_create: bool,
    pre_probe: &RepoStateProbe,
    pre_index_fp: &IndexFingerprint,
    op_label: &str,
    extra_envs: &[(OsString, OsString)],
) -> AppError {
    let raw_cancel = AppError::cancelled(
        Some(ctx.operation_id.clone()),
        format!("{op_label} cancelled"),
        None,
        None,
    );
    let probes = collect_independent_tracking_final_probes(
        runner,
        ctx,
        branch_name,
        full_new_ref,
        pre_probe,
        pre_index_fp,
        extra_envs,
        Vec::new(),
    )
    .await;

    let verdict = classify_tracked_create_cancellation(
        &probes.branch_state,
        &probes.upstream_state,
        &probes.remote_cfg_state,
        &probes.merge_cfg_state,
        &probes.head_changed_state,
        &probes.index_changed_state,
    );

    if !verdict.partial_write && !verdict.state_unknown {
        return raw_cancel;
    }

    let actual_branch_oid = match &probes.branch_state {
        FinalProbeState::ConfirmedPresent(oid) => Some(oid.clone()),
        _ => None,
    };
    let branch_exists_opt: Option<bool> = match &probes.branch_state {
        FinalProbeState::ConfirmedPresent(_) => Some(true),
        FinalProbeState::ConfirmedAbsent => Some(false),
        FinalProbeState::ProbeFailed(_) => None,
    };
    let actual_upstream = match &probes.upstream_state {
        FinalProbeState::ConfirmedPresent(val) => val.clone(),
        _ => None,
    };
    let head_changed = matches!(
        probes.head_changed_state,
        FinalProbeState::ConfirmedPresent(true)
    );
    let index_changed = matches!(
        probes.index_changed_state,
        FinalProbeState::ConfirmedPresent(true)
    );
    let branch_exists = branch_exists_opt.unwrap_or(false);
    let upstream_configured = actual_upstream.as_deref() == Some(resolved.full_remote_ref.as_str())
        && matches!(
            &probes.remote_cfg_state,
            FinalProbeState::ConfirmedPresent(vals)
                if vals.len() == 1 && vals[0] == resolved.remote_name
        )
        && matches!(
            &probes.merge_cfg_state,
            FinalProbeState::ConfirmedPresent(vals)
                if vals.len() == 1 && vals[0] == resolved.merge_ref
        );

    let summary_msg = if verdict.state_unknown {
        format!(
            "创建本地跟踪分支 '{branch_name}' 的命令在取消后终态核查存在探测失败导致部分状态未知，请刷新仓库核对实际状态后再操作"
        )
    } else if checkout_after_create && branch_exists && head_changed {
        format!(
            "创建本地跟踪分支 '{branch_name}' 已在取消前创建并检出分支（HEAD 已切换），尚未完成上游（{}）配置，请勿重复创建分支并核对仓库状态",
            resolved.full_remote_ref
        )
    } else if branch_exists {
        format!(
            "创建本地跟踪分支 '{branch_name}' 已在取消前创建本地分支，尚未完成上游（{}）配置，请勿重复创建分支并核对仓库状态",
            resolved.full_remote_ref
        )
    } else {
        format!(
            "创建本地跟踪分支 '{branch_name}' 在取消前已产生部分仓库状态变化，请刷新仓库核对实际状态"
        )
    };

    let mut err = raw_cancel;
    err.message = summary_msg;
    let mut extra = serde_json::Map::new();
    extra.insert("writeSucceeded".to_string(), serde_json::Value::Bool(true));
    extra.insert("partialWrite".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "stateUnknown".to_string(),
        serde_json::Value::Bool(verdict.state_unknown),
    );
    extra.insert(
        "upstreamConfigFailed".to_string(),
        serde_json::Value::Bool(!upstream_configured),
    );
    extra.insert(
        "branchCreated".to_string(),
        serde_json::Value::Bool(branch_exists),
    );
    extra.insert(
        "branchExists".to_string(),
        match branch_exists_opt {
            Some(v) => serde_json::Value::Bool(v),
            None => serde_json::Value::Null,
        },
    );
    extra.insert(
        "branchOid".to_string(),
        serde_json::json!(actual_branch_oid),
    );
    extra.insert(
        "upstreamConfigured".to_string(),
        serde_json::Value::Bool(upstream_configured),
    );
    extra.insert(
        "actualUpstream".to_string(),
        serde_json::json!(actual_upstream),
    );
    extra.insert(
        "expectedUpstream".to_string(),
        serde_json::Value::String(resolved.full_remote_ref.clone()),
    );
    extra.insert(
        "headChanged".to_string(),
        serde_json::Value::Bool(head_changed),
    );
    extra.insert(
        "headBranch".to_string(),
        serde_json::json!(probes
            .post_probe_res
            .as_ref()
            .ok()
            .and_then(|p| p.head_branch.clone())),
    );
    extra.insert(
        "headOid".to_string(),
        serde_json::json!(probes
            .post_probe_res
            .as_ref()
            .ok()
            .and_then(|p| p.head_oid.clone())),
    );
    extra.insert(
        "indexChanged".to_string(),
        serde_json::Value::Bool(index_changed),
    );
    extra.insert(
        "rollbackAttempted".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert("rolledBack".to_string(), serde_json::Value::Bool(false));
    if !probes.probe_errors.is_empty() {
        extra.insert(
            "probeErrors".to_string(),
            serde_json::json!(probes.probe_errors),
        );
    }
    extra.insert(
        "reason".to_string(),
        serde_json::Value::String(verdict.reason.to_string()),
    );
    attach_details_to_error(err, extra)
}

/// 失败后使用独立未取消探针复核本地分支、upstream、配置、HEAD 与 Index 真实状态，生成如实反映终态的结构化错误（R2-P0-01 / R2-P1-05 / R2-P1-06 / R3-P1-03 / R3-P1-05）
#[allow(clippy::too_many_arguments)]
pub(super) async fn finalize_upstream_config_failure(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    full_new_ref: &str,
    resolved: &ResolvedTrackableRemoteRef,
    checkout_after_create: bool,
    remote_written_by_this_op: bool,
    pre_probe: &RepoStateProbe,
    pre_index_fp: &IndexFingerprint,
    raw_err: AppError,
    extra_envs: &[(OsString, OsString)],
) -> AppError {
    let mut rollback_attempted = false;
    let mut rollback_succeeded = false;
    let mut rollback_block_reason: Option<String> = None;
    let mut initial_probe_errors: Vec<String> = Vec::new();

    if !checkout_after_create {
        let mut config_clean = true;
        if remote_written_by_this_op {
            rollback_attempted = true;
            config_clean = rollback_owned_local_branch_config_value(
                runner,
                ctx,
                branch_name,
                "remote",
                &resolved.remote_name,
                extra_envs,
            )
            .await;
            if !config_clean {
                rollback_block_reason = Some("owned_remote_config_rollback_failed".to_string());
            }
        }
        if config_clean {
            rollback_attempted = true;
            let ref_rollback = rollback_unpicked_local_branch_ref_if_safe(
                runner,
                ctx,
                full_new_ref,
                &resolved.target_oid,
                extra_envs,
            )
            .await;
            rollback_succeeded = ref_rollback.rolled_back;
            if let Some(reason) = ref_rollback.block_reason {
                rollback_block_reason = Some(reason);
            }
            if let Some(probe_err) = ref_rollback.probe_error {
                initial_probe_errors.push(probe_err);
            }
        }
    }

    let rollback_probe_failed = !initial_probe_errors.is_empty();
    let probes = collect_independent_tracking_final_probes(
        runner,
        ctx,
        branch_name,
        full_new_ref,
        pre_probe,
        pre_index_fp,
        extra_envs,
        initial_probe_errors,
    )
    .await;

    let actual_branch_oid = match &probes.branch_state {
        FinalProbeState::ConfirmedPresent(oid) => Some(oid.clone()),
        _ => None,
    };
    let branch_exists_opt: Option<bool> = match &probes.branch_state {
        FinalProbeState::ConfirmedPresent(_) => Some(true),
        FinalProbeState::ConfirmedAbsent => Some(false),
        FinalProbeState::ProbeFailed(_) => None,
    };
    let actual_upstream = match &probes.upstream_state {
        FinalProbeState::ConfirmedPresent(val) => val.clone(),
        _ => None,
    };

    let verdict = classify_final_tracking_failure(
        rollback_attempted,
        rollback_succeeded,
        &probes.branch_state,
        &probes.upstream_state,
        &probes.remote_cfg_state,
        &probes.merge_cfg_state,
        &probes.head_changed_state,
        &probes.index_changed_state,
        rollback_probe_failed || !probes.probe_errors.is_empty(),
    );

    let head_changed = matches!(
        probes.head_changed_state,
        FinalProbeState::ConfirmedPresent(true)
    );
    let index_changed = matches!(
        probes.index_changed_state,
        FinalProbeState::ConfirmedPresent(true)
    );
    let branch_exists = branch_exists_opt.unwrap_or(false);
    let upstream_configured = actual_upstream.as_deref() == Some(resolved.full_remote_ref.as_str())
        && matches!(
            &probes.remote_cfg_state,
            FinalProbeState::ConfirmedPresent(vals)
                if vals.len() == 1 && vals[0] == resolved.remote_name
        )
        && matches!(
            &probes.merge_cfg_state,
            FinalProbeState::ConfirmedPresent(vals)
                if vals.len() == 1 && vals[0] == resolved.merge_ref
        );

    let cause_msg = raw_err.message.clone();
    let summary_msg = if verdict.rolled_back {
        format!(
            "为分支 '{branch_name}' 配置上游跟踪关系（{}）失败，已安全回滚未检出的本地分支，当前 HEAD 与工作区未变化：{cause_msg}",
            resolved.full_remote_ref
        )
    } else if verdict.state_unknown {
        format!(
            "为分支 '{branch_name}' 配置上游跟踪关系（{}）失败，且终态核查存在探测失败导致部分状态未知，请刷新仓库核对实际状态后再操作：{cause_msg}",
            resolved.full_remote_ref
        )
    } else if checkout_after_create && branch_exists && head_changed {
        format!(
            "本地分支 '{branch_name}' 已创建并检出（HEAD 已切换至该分支），但配置上游跟踪关系（{}）失败，请勿重复创建分支，待问题解除后可手动关联上游：{cause_msg}",
            resolved.full_remote_ref
        )
    } else if branch_exists {
        format!(
            "本地分支 '{branch_name}' 已创建（未检出），但配置上游跟踪关系（{}）失败且未能安全回滚（已保留现场，请勿重复创建分支）：{cause_msg}",
            resolved.full_remote_ref
        )
    } else {
        format!(
            "为分支 '{branch_name}' 配置上游跟踪关系（{}）失败（可能存在残留配置或状态变化，请刷新仓库核对）：{cause_msg}",
            resolved.full_remote_ref
        )
    };

    let mut err = raw_err;
    err.message = summary_msg;
    let mut extra = serde_json::Map::new();
    extra.insert(
        "writeSucceeded".to_string(),
        serde_json::Value::Bool(verdict.partial_write),
    );
    extra.insert(
        "partialWrite".to_string(),
        serde_json::Value::Bool(verdict.partial_write),
    );
    extra.insert(
        "stateUnknown".to_string(),
        serde_json::Value::Bool(verdict.state_unknown),
    );
    extra.insert(
        "upstreamConfigFailed".to_string(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "branchCreated".to_string(),
        serde_json::Value::Bool(branch_exists),
    );
    extra.insert(
        "branchExists".to_string(),
        match branch_exists_opt {
            Some(v) => serde_json::Value::Bool(v),
            None => serde_json::Value::Null,
        },
    );
    extra.insert(
        "branchOid".to_string(),
        serde_json::json!(actual_branch_oid),
    );
    extra.insert(
        "upstreamConfigured".to_string(),
        serde_json::Value::Bool(upstream_configured),
    );
    extra.insert(
        "actualUpstream".to_string(),
        serde_json::json!(actual_upstream),
    );
    extra.insert(
        "expectedUpstream".to_string(),
        serde_json::Value::String(resolved.full_remote_ref.clone()),
    );
    extra.insert(
        "headChanged".to_string(),
        serde_json::Value::Bool(head_changed),
    );
    extra.insert(
        "headBranch".to_string(),
        serde_json::json!(probes
            .post_probe_res
            .as_ref()
            .ok()
            .and_then(|p| p.head_branch.clone())),
    );
    extra.insert(
        "headOid".to_string(),
        serde_json::json!(probes
            .post_probe_res
            .as_ref()
            .ok()
            .and_then(|p| p.head_oid.clone())),
    );
    extra.insert(
        "indexChanged".to_string(),
        serde_json::Value::Bool(index_changed),
    );
    extra.insert(
        "rollbackAttempted".to_string(),
        serde_json::Value::Bool(rollback_attempted),
    );
    extra.insert(
        "rolledBack".to_string(),
        serde_json::Value::Bool(verdict.rolled_back),
    );
    if let Some(block_reason) = rollback_block_reason {
        extra.insert(
            "rollbackBlockedReason".to_string(),
            serde_json::Value::String(block_reason),
        );
    }
    if !probes.probe_errors.is_empty() {
        extra.insert(
            "probeErrors".to_string(),
            serde_json::json!(probes.probe_errors),
        );
    }
    extra.insert(
        "reason".to_string(),
        serde_json::Value::String(verdict.reason.to_string()),
    );
    attach_details_to_error(err, extra)
}
