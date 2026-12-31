//! Stash Save 串行写引擎：
//! - 进行中操作拦截与冻结物理仓库节点身份复核（W3A-R2-P0-10）；
//! - 未跟踪/被忽略路径 fail-closed 覆盖保护 + 预检后冻结所有受影响路径与父目录身份并在 spawn 前零 await 复核（W3A-R2-P0-02）；
//! - 写前采集独立三树内容证据 + stdout 确认标签验证归属，杜绝外部删 A 存 B（净增 1）或删 A（净增 0）误判（W3A-R2-P1-01）；
//! - 区分启动前/启动后取消语义（W3A-R2-P1-14）与已启动子进程异常写入不确定性（W3A-R3-P1-08）；
//! - 写后单条摘要读取失败不静默吞错（W3A-R3-P1-04），交付响应前零 `.await` 复核不可变会话（W3A-R3-P1-05）。

use super::ignored_worktree::collect_active_git_operation_markers;
use super::stash_reflog::{
    acquire_common_dir_stash_mutex_cancellable, enumerate_stash_reflog_in_write_lock,
};
use super::stash_save_evidence::{
    collect_expected_stash_evidence_before_push, collect_stash_save_freeze_targets,
    ensure_no_hidden_tracked_changes_for_stash_save, parse_stash_push_stdout_evidence,
    read_live_index_stage0_entries_readonly, verify_candidate_stash_matches_evidence_readonly,
};
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error, build_tree_entries_from_index_stage0,
    capture_frozen_path_presences_sync, check_gitlink_and_nested_repo_transitions_sync,
    collect_protected_worktree_paths, enrich_post_write_rescan_failure_with_status,
    enrich_spawned_abnormal_output_error, enrich_spawned_process_failure_error,
    ensure_active_wave3a_session, ensure_wave3a_session_before_delivery,
    find_index_conflicts_with_protected_paths, find_tree_conflicts_with_protected_paths,
    is_abnormal_spawned_write_output, probe_disk_head_exact_sync,
    read_tree_entries_with_types_readonly, verify_frozen_path_presences_sync,
    verify_handle_live_identity_async, verify_handle_live_identity_sync, WriteCompletionStatus,
};
use super::write_errors::classify_git_write_error_with_common_dir;
use super::write_support::{
    build_readonly_aux_git_command, build_write_git_command_with_auth_and_envs, check_cancelled,
    compute_index_fingerprint_async, ensure_no_external_index_lock, probe_state_async_cancellable,
    verify_request_repo_id,
};
use super::{AUX_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader;
use crate::ipc::{
    validate_stash_save_request, AppError, HeadKind, RepoOperationKind, StashSaveRequest,
    StashSaveResponse,
};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext, WriteOpRequest};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};

/// Save 写队列内部执行结果（支持表达精确唯一归属、并发身份待确认与写后探针错误保留）
struct StashSaveExecOutcome {
    created_stash_oid: Option<String>,
    identity_uncertain: bool,
    diagnostic_output: Option<String>,
    post_probe_error: Option<String>,
}

/// 测试专用：覆盖受保护扫描后漂移窗口、写后并发替换与写后强制重扫失败注入
#[cfg(test)]
pub(super) type StashSaveAfterPushHook = Box<dyn FnOnce() + Send + 'static>;

fn append_save_diagnostic_line(existing: Option<String>, line: String) -> Option<String> {
    match existing {
        Some(prev) if !prev.trim().is_empty() => Some(format!("{prev}\n{line}")),
        _ => Some(line),
    }
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct StashSaveTestHooks {
    /// 在完成受保护路径扫描之后、启动 `git stash push` 之前触发（覆盖 W3A-R2-P0-02 漂移窗口）
    pub(super) before_spawn: Option<Box<dyn FnOnce() + Send + 'static>>,
    /// 在 `git stash push` 成功返回之后、枚举写后 reflog 之前触发（覆盖 W3A-R2-P1-01 删 A 存 B / 删 A / 探针失败）
    pub(super) after_push: Option<StashSaveAfterPushHook>,
    /// 在写后重扫完成后、发布前触发（覆盖 W3A-R2-P1-06 真实重扫失败）
    pub(super) post_rescan: Option<Box<dyn FnOnce() + Send + 'static>>,
    /// 在写后读取新建条目单条摘要之前触发（覆盖 W3A-R3-P1-04 摘要失败与 P1-05 读前关仓）
    pub(super) before_summary_read: Option<Box<dyn FnOnce() + Send + 'static>>,
    /// 在写后读取新建条目单条摘要之后、最终交付响应前触发（覆盖 W3A-R3-P1-05 读后关仓）
    pub(super) after_summary_read: Option<Box<dyn FnOnce() + Send + 'static>>,
}

/// 在写锁内纯只读检查当前工作区的可贮藏变更（严格区分已跟踪变更与未跟踪文件）
async fn inspect_stashable_changes_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<(bool, bool), AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uall"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查可贮藏变更状态已取消",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error_with_common_dir(
            &output,
            &ctx.git_dir,
            Some(&ctx.common_dir),
            &ctx.operation_id,
            "git status",
        ));
    }

    let mut has_tracked = false;
    let mut has_untracked = false;
    let mut records = output.stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.is_empty() || rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = records.next();
        }
        if x == b'?' && y == b'?' {
            has_untracked = true;
        } else if x != b'!' && y != b'!' {
            has_tracked = true;
        }
    }
    Ok((has_tracked, has_untracked))
}

/// 在不可变仓库会话令牌约束下于单仓串行写队列内创建 Stash
pub async fn stash_save_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashSaveRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashSaveResponse, AppError> {
    stash_save_internal(handle, session_token, request, cancel, None).await
}

#[cfg(test)]
pub(super) async fn stash_save_with_after_push_hook(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashSaveRequest,
    cancel: Option<&CancellationToken>,
    after_push_hook: Option<StashSaveAfterPushHook>,
) -> Result<StashSaveResponse, AppError> {
    let hooks = after_push_hook.map(|h| StashSaveTestHooks {
        after_push: Some(h),
        ..Default::default()
    });
    stash_save_internal(handle, session_token, request, cancel, hooks).await
}

#[cfg(test)]
pub(super) async fn stash_save_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashSaveRequest,
    cancel: Option<&CancellationToken>,
    hooks: StashSaveTestHooks,
) -> Result<StashSaveResponse, AppError> {
    stash_save_internal(handle, session_token, request, cancel, Some(hooks)).await
}

async fn stash_save_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: StashSaveRequest,
    cancel: Option<&CancellationToken>,
    #[cfg(test)] hooks: Option<StashSaveTestHooks>,
    #[cfg(not(test))] _hooks: Option<()>,
) -> Result<StashSaveResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_stash_save_request(&request)?;
    let operation_id = request.operation_id.clone();
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &operation_id,
        "创建 Stash",
    )?;

    #[cfg(test)]
    let (
        before_spawn_hook,
        after_push_hook,
        post_rescan_hook,
        before_summary_read_hook,
        after_summary_read_hook,
    ) = match hooks {
        Some(h) => (
            h.before_spawn,
            h.after_push,
            h.post_rescan,
            h.before_summary_read,
            h.after_summary_read,
        ),
        None => (None, None, None, None, None),
    };

    let include_untracked = request.include_untracked;
    let keep_index = request.keep_index;
    let custom_message = request
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let extra_envs = handle.git_env_overrides();
    let write_req = WriteOpRequest::new(operation_id.clone()).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let handle_ref = handle;
    let op_id_for_post = operation_id.clone();

    let write_closure = move |ctx: WriteContext| async move {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "创建 Stash 操作已取消",
        )?;
        ensure_active_wave3a_session(
            handle_ref,
            session_token,
            &ctx.repo_id,
            &ctx.operation_id,
            "创建 Stash",
        )?;
        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
        // W3A-R2-P0-10：复用冻结物理节点身份（FileIdentity）复核
        verify_handle_live_identity_async(handle_ref, &ctx).await?;

        // 入口第一时间冻结队列接受请求时的已发布 HEAD 与 Index 基线
        let confirmed_snapshot = handle_ref.latest_snapshot();
        let confirmed_index_fp = handle_ref.latest_index_fingerprint();

        let probe = probe_state_async_cancellable(
            &ctx.worktree_root,
            &ctx.env_state,
            &ctx.git_env_overrides,
            ctx.cancel.as_ref(),
            &ctx.operation_id,
        )
        .await?;
        if probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none() {
            return Err(AppError::invalid_input(
                "当前仓库处于未出生（Unborn）状态且尚无初始提交，无法创建 Stash",
            ));
        }
        let active_markers = collect_active_git_operation_markers(&ctx.git_dir);
        if probe.operation_kind != RepoOperationKind::None
            || probe.conflict_count > 0
            || !active_markers.is_empty()
        {
            return Err(AppError::repo_conflict(
                format!(
                    "当前仓库处于进行中操作（{:?}，{} 个未解决冲突），请先完成或中止当前操作后再创建 Stash",
                    probe.operation_kind, probe.conflict_count
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        if probe.head_kind != confirmed_snapshot.head_kind
            || probe.head_branch != confirmed_snapshot.head_branch
            || probe.head_oid != confirmed_snapshot.head_oid
        {
            return Err(AppError::stale_state(
                "创建 Stash 预检期间检测到 HEAD 发生外部漂移，已拒绝执行，请刷新后重试",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
        let pre_head_oid = confirmed_snapshot.head_oid.clone().expect("checked above");
        let pre_head_kind = confirmed_snapshot.head_kind;
        let pre_head_branch = confirmed_snapshot.head_branch.clone();
        let live_idx_check = compute_index_fingerprint_async(&ctx.git_dir).await?;
        if !live_idx_check.content_equals(&confirmed_index_fp) {
            return Err(AppError::stale_state(
                "创建 Stash 预检期间检测到暂存区发生外部变更，已拒绝执行，请刷新后重试",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }

        let runner = ProcessRunner::new(ctx.env_state.clone())
            .with_extra_envs(ctx.git_env_overrides.clone());
        // W3A-R6-P0-02：写前识别 `assume-unchanged` / `skip-worktree` / `core.ignorestat` 隐藏的已跟踪工作区修改，
        // 避免 Git 构造 Stash 工作树时跳过捕获随后又在内部 `reset --hard` 中覆盖丢失本地修改
        ensure_no_hidden_tracked_changes_for_stash_save(&runner, &ctx, &extra_envs).await?;

        let (has_tracked, has_untracked) =
            inspect_stashable_changes_in_write_lock(&runner, &ctx, &extra_envs).await?;
        if !include_untracked && !has_tracked {
            if has_untracked {
                return Err(AppError::invalid_input(
                    "当前没有可贮藏的已跟踪变更（工作区仅存在未跟踪文件，如需一并贮藏请启用包含未跟踪文件选项）",
                ));
            }
            return Err(AppError::invalid_input("当前工作区没有任何可贮藏的变更"));
        }
        if include_untracked && !has_tracked && !has_untracked {
            return Err(AppError::invalid_input("当前工作区没有任何可贮藏的变更"));
        }

        // W3A-R2-P0-02：收集不会被本次 Stash 捕获的未跟踪（includeUntracked=false 时）与被忽略路径，
        // 路径身份无法可靠判断时一律 fail-closed 拒绝覆盖
        let mut protected = collect_protected_worktree_paths(
            &runner,
            &ctx,
            !include_untracked,
            true,
            &extra_envs,
        )
        .await?;
        if !protected.is_empty() {
            protected
                .populate_replaceable_tracked_non_dirs_from_index(&runner, &ctx, &extra_envs)
                .await?;
            let mut conflicts: BTreeSet<String> = find_tree_conflicts_with_protected_paths(
                &runner,
                &ctx,
                &pre_head_oid,
                &protected,
                &extra_envs,
            )
            .await?;
            if keep_index {
                let idx_conflicts = find_index_conflicts_with_protected_paths(
                    &runner,
                    &ctx,
                    &protected,
                    &extra_envs,
                )
                .await?;
                conflicts.extend(idx_conflicts);
            }
            if !conflicts.is_empty() {
                let blocking_paths: Vec<String> = conflicts.into_iter().collect();
                let preview = blocking_paths
                    .iter()
                    .take(5)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(AppError::repo_conflict(
                    format!(
                        "创建 Stash 恢复工作区时会覆盖未纳入贮藏的未跟踪或被忽略本地路径（{preview}），已拒绝执行以保护本地文件"
                    ),
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "stash_save_would_overwrite_untracked_or_ignored",
                    "conflictingPaths": blocking_paths,
                })));
            }
        }

        // W3A-R2-P1-01：写前采集本次预期贮藏的独立三树内容证据
        let expected_evidence = collect_expected_stash_evidence_before_push(
            &runner,
            &ctx,
            &pre_head_oid,
            include_untracked,
            &extra_envs,
        )
        .await?;

        // W3A-R6-P1-05：Git 上游 `builtin/stash.c` 在 `keepIndex=true` 且写前 Index 为空树（例如已暂存删除全部已跟踪文件）时，
        // 内部 `reset --hard` 恢复 HEAD 后会因原 Index 树为空而跳过恢复暂存区步骤，导致原暂存删除静默失效；写前明确拒绝以保护原暂存状态
        if keep_index && expected_evidence.expected_index_entries.is_empty() {
            return Err(AppError::repo_conflict(
                "当前暂存区为空树（例如已暂存删除全部已跟踪文件），Git 在 keepIndex=true 下无法保留空暂存区状态并将丢失原有暂存删除，已拒绝执行创建 Stash",
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "stash_save_keep_index_empty_index_unsupported",
            })));
        }

        // W3A-R7-P0-01：复用共享 gitlink 与嵌套仓库类型转换保护，在 Save 启动前同时核查 HEAD 恢复树及需要保留的 Index 树，
        // 彻底阻止 Git 内部 `reset --hard` 进入 `entry.c:remove_subtree` 递归销毁嵌套 Git 仓库
        let head_tree_entries = read_tree_entries_with_types_readonly(
            &runner,
            &ctx,
            &pre_head_oid,
            None,
            &extra_envs,
        )
        .await?;
        let mut existing_gitlinks: HashSet<Vec<u8>> = expected_evidence
            .expected_index_entries
            .iter()
            .filter(|(_, (mode, _))| mode == "160000")
            .map(|(p, _)| p.clone())
            .collect();
        for (mode, _ty, path) in &head_tree_entries {
            if mode == "160000" {
                existing_gitlinks.insert(path.clone());
            }
        }
        let index_tree_entries_for_keep = if keep_index {
            Some(build_tree_entries_from_index_stage0(
                &expected_evidence.expected_index_entries,
            ))
        } else {
            None
        };
        let wt_for_gitlink = ctx.worktree_root.clone();
        let op_id_g = ctx.operation_id.clone();
        let base_s_g = ctx.base_state_version;
        let base_i_g = ctx.base_index_version;
        let protected_nested_dirs = tokio::task::spawn_blocking(
            move || -> Result<HashSet<Vec<u8>>, AppError> {
                let (mut dirs, _frozen_head) = check_gitlink_and_nested_repo_transitions_sync(
                    &wt_for_gitlink,
                    &existing_gitlinks,
                    &head_tree_entries,
                    &op_id_g,
                    base_s_g,
                    base_i_g,
                    "创建 Stash",
                    "stash_save_gitlink_or_nested_repo_blocked",
                )?;
                if let Some(ref idx_entries) = index_tree_entries_for_keep {
                    let (dirs_idx, _frozen_idx) = check_gitlink_and_nested_repo_transitions_sync(
                        &wt_for_gitlink,
                        &existing_gitlinks,
                        idx_entries,
                        &op_id_g,
                        base_s_g,
                        base_i_g,
                        "创建 Stash（keepIndex）",
                        "stash_save_gitlink_or_nested_repo_blocked",
                    )?;
                    dirs.extend(dirs_idx);
                }
                Ok(dirs)
            },
        )
        .await
        .map_err(|err| AppError::internal_error(format!("校验 Stash Save 嵌套仓库边界失败: {err}")))??;

        // W3A-R2-P0-02：冻结所有可能被 `git stash push` 恢复的目标路径、受保护嵌套仓边界及其父目录的磁盘身份（含原本不存在的路径如被 `git rm` 删除的 `item`）
        let mut freeze_target_raw_paths = collect_stash_save_freeze_targets(
            &runner,
            &ctx,
            &pre_head_oid,
            keep_index,
            &extra_envs,
        )
        .await?;
        freeze_target_raw_paths.extend(protected_nested_dirs);
        let wt_for_freeze = ctx.worktree_root.clone();
        let frozen_presences = tokio::task::spawn_blocking(move || {
            capture_frozen_path_presences_sync(&wt_for_freeze, &freeze_target_raw_paths)
        })
        .await
        .map_err(|err| AppError::internal_error(format!("冻结 Stash 保护路径身份失败: {err}")))??;

        // W3A-R4-P0-04：按规范 `common_dir` 获取跨 linked worktree 共享 Stash 写互斥锁，
        // 严格串行化所有修改共享 `refs/stash` 的 Save/Drop/Pop，杜绝双工作树交错误删
        let _stash_common_dir_guard = acquire_common_dir_stash_mutex_cancellable(
            &ctx.common_dir,
            &ctx.operation_id,
            "创建 Stash",
            session_token,
            ctx.cancel.as_ref(),
        )
        .await?;

        let before_entries =
            enumerate_stash_reflog_in_write_lock(&runner, &ctx, &extra_envs).await?;

        // 测试屏障：位于受保护路径扫描完成、读取列表之后，紧邻 spawn 终检之前（覆盖 W3A-R2-P0-02 真实漏洞窗口）
        #[cfg(test)]
        if let Some(hook) = before_spawn_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Stash Save 写前测试屏障失败: {err}"))
            })?;
        }

        let mut args = vec![
            OsString::from("-c"),
            OsString::from("color.ui=false"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("-c"),
            OsString::from("submodule.recurse=false"),
            OsString::from("stash"),
            OsString::from("push"),
        ];
        if include_untracked {
            args.push(OsString::from("-u"));
        }
        if keep_index {
            args.push(OsString::from("--keep-index"));
        }
        if let Some(ref msg) = custom_message {
            args.push(OsString::from("-m"));
            args.push(OsString::from(msg));
        }

        let cmd = build_write_git_command_with_auth_and_envs(
            &runner,
            &ctx,
            &args,
            true,
            AuthMode::BackgroundNonInteractive,
            &extra_envs,
        )?;
        let spawned_flag = AtomicBool::new(false);
        let output = match runner
            .run_command_tracking_spawn_with_post_spawn(
                cmd,
                ctx.cancel.as_ref(),
                Some(WRITE_GIT_TIMEOUT),
                Some(&spawned_flag),
                || {
                    check_cancelled(
                        ctx.cancel.as_ref(),
                        &ctx.operation_id,
                        "创建 Stash 操作已取消",
                    )?;
                    verify_handle_live_identity_sync(handle_ref, &ctx)?;
                    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                    if !collect_active_git_operation_markers(&ctx.git_dir).is_empty() {
                        return Err(AppError::repo_conflict(
                            "启动创建 Stash 前检测到仓库进入进行中操作状态，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let (live_kind, live_branch, live_oid) =
                        probe_disk_head_exact_sync(&ctx.git_dir, &ctx.common_dir)?;
                    if live_kind != pre_head_kind
                        || live_branch != pre_head_branch
                        || live_oid.as_deref() != Some(pre_head_oid.as_str())
                    {
                        return Err(AppError::stale_state(
                            "启动创建 Stash 前检测到 HEAD 发生外部漂移，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    let live_idx = reader::compute_index_fingerprint(&ctx.git_dir)?;
                    if !live_idx.content_equals(&confirmed_index_fp) {
                        return Err(AppError::stale_state(
                            "启动创建 Stash 前检测到暂存区发生外部变更，已中止执行",
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    // W3A-R2-P0-02：零 await 复核所有受恢复影响路径与父目录的冻结磁盘身份（含原本不存在的路径）
                    verify_frozen_path_presences_sync(
                        &ctx.worktree_root,
                        &frozen_presences,
                        &ctx.operation_id,
                        ctx.base_state_version,
                        ctx.base_index_version,
                        "创建 Stash",
                    )?;
                    acquire_wave3a_spawn_permit(handle_ref, session_token, &ctx, "创建 Stash")
                },
                || {},
            )
            .await
        {
            Ok(out) => out,
            Err(err) => {
                // W3A-R3-P1-08：若子进程已启动后发生异常，保留写入不确定性并禁止自动重试
                return Err(enrich_spawned_process_failure_error(
                    err,
                    &ctx.operation_id,
                    "创建 Stash",
                    "stash_save",
                    spawned_flag.load(Ordering::Acquire),
                    None,
                ));
            }
        };
        if output.cancelled {
            return Err(build_cancelled_write_error(
                &ctx.operation_id,
                "git stash push",
                spawned_flag.load(Ordering::Acquire),
            ));
        }
        if is_abnormal_spawned_write_output(&output) {
            return Err(enrich_spawned_abnormal_output_error(
                &output,
                &ctx.operation_id,
                "git stash push",
                "创建 Stash",
                "stash_save",
                spawned_flag.load(Ordering::Acquire),
                None,
                None,
            ));
        }
        if !output.success {
            return Err(classify_git_write_error_with_common_dir(
                &output,
                &ctx.git_dir,
                Some(&ctx.common_dir),
                &ctx.operation_id,
                "git stash push",
            ));
        }

        // 主写命令已以退出码 0 结束：首先依据 stdout 区分“确无变更”与“已真实创建 Stash”
        let raw_stdout = output.stdout_lossy();
        let (confirmed_no_changes, saved_label) = parse_stash_push_stdout_evidence(&raw_stdout);
        if confirmed_no_changes {
            return Err(AppError::invalid_input(
                "当前工作区没有可贮藏的实际内容变更（Git 未生成新的 Stash 条目）",
            ));
        }

        #[cfg(test)]
        if let Some(hook) = after_push_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Stash Save 写后并发测试钩子失败: {err}"))
            })?;
        }

        // W3A-R6-P1-05：`keepIndex=true` 写后独立核验实时暂存区树与写前预期暂存树严格一致，绝不静默放过暂存状态丢失
        let mut keep_index_diag_note: Option<String> = None;
        let mut keep_index_probe_err: Option<String> = None;
        if keep_index {
            match read_live_index_stage0_entries_readonly(&runner, &ctx, false, &extra_envs).await {
                Ok(post_index_entries) => {
                    if post_index_entries != expected_evidence.expected_index_entries {
                        let note = "警告：Stash 已创建，但写后核验发现当前暂存区树与 keepIndex=true 预期保留的写前暂存状态不一致，请立即核实暂存区内容"
                            .to_string();
                        keep_index_probe_err = Some(note.clone());
                        keep_index_diag_note = Some(note);
                    }
                }
                Err(probe_err) => {
                    let note = format!(
                        "提示：Stash 已创建，但写后核验 keepIndex=true 暂存区一致性失败（{}），请刷新并核实暂存区内容",
                        probe_err.message
                    );
                    keep_index_probe_err = Some(probe_err.message);
                    keep_index_diag_note = Some(note);
                }
            }
        }

        let attach_keep_index_check = |mut outcome: StashSaveExecOutcome| -> StashSaveExecOutcome {
            if let Some(note) = keep_index_diag_note {
                outcome.diagnostic_output =
                    append_save_diagnostic_line(outcome.diagnostic_output, note);
            }
            if outcome.post_probe_error.is_none() {
                outcome.post_probe_error = keep_index_probe_err;
            }
            outcome
        };

        // W3A-R2-P1-06：主写入已成功，此后任意探针失败都绝不通过 `.await?` 丢弃已成功的写入结论！
        let after_entries = match enumerate_stash_reflog_in_write_lock(&runner, &ctx, &extra_envs)
            .await
        {
            Ok(entries) => entries,
            Err(probe_err) => {
                return Ok(attach_keep_index_check(StashSaveExecOutcome {
                    created_stash_oid: None,
                    identity_uncertain: true,
                    diagnostic_output: Some(format!(
                        "Stash 已成功创建，但写后枚举 Stash 列表失败（{}），无法确认归属 OID，请刷新 Stash 列表核对",
                        probe_err.message
                    )),
                    post_probe_error: Some(probe_err.message),
                }));
            }
        };

        let before_oids: Vec<&str> = before_entries
            .iter()
            .map(|e| e.stash_oid.as_str())
            .collect();
        let after_oids: Vec<&str> = after_entries
            .iter()
            .map(|e| e.stash_oid.as_str())
            .collect();

        // W3A-R2-P1-01：若净增 0 条但 stdout 未报告无变更（说明外部已删除刚创建的 A），严禁误报“没有可贮藏变更”
        if after_oids == before_oids {
            return Ok(attach_keep_index_check(StashSaveExecOutcome {
                created_stash_oid: None,
                identity_uncertain: true,
                diagnostic_output: Some(
                    "Stash 已成功创建并清理工作区，但写后 Stash 列表未观测到新增条目（可能已被外部进程立即移除），无法确认归属 OID，请刷新列表核实"
                        .to_string(),
                ),
                post_probe_error: None,
            }));
        }

        // 净增恰好 1 条且旧尾部完全一致时，进一步用独立三树内容证据 + stdout 标签验证归属（防外部删 A 存 B 冒充）
        if after_entries.len() == before_entries.len().saturating_add(1)
            && after_oids[1..] == before_oids[..]
        {
            let candidate = &after_entries[0];
            match verify_candidate_stash_matches_evidence_readonly(
                &runner,
                &ctx,
                candidate,
                &expected_evidence,
                saved_label.as_deref(),
                &extra_envs,
            )
            .await
            {
                Ok(true) => {
                    return Ok(attach_keep_index_check(StashSaveExecOutcome {
                        created_stash_oid: Some(candidate.stash_oid.clone()),
                        identity_uncertain: false,
                        diagnostic_output: None,
                        post_probe_error: None,
                    }));
                }
                Ok(false) => {
                    return Ok(attach_keep_index_check(StashSaveExecOutcome {
                        created_stash_oid: None,
                        identity_uncertain: true,
                        diagnostic_output: Some(
                            "Stash 写入已完成，但当前栈顶条目与本次贮藏的内容证据或备注不一致（可能发生了外部并发替换），已按身份不确定处理且不返回确定 OID，请刷新 Stash 列表核对"
                                .to_string(),
                        ),
                        post_probe_error: None,
                    }));
                }
                Err(probe_err) => {
                    return Ok(attach_keep_index_check(StashSaveExecOutcome {
                        created_stash_oid: None,
                        identity_uncertain: true,
                        diagnostic_output: Some(format!(
                            "Stash 已成功创建，但写后核验新条目内容证据失败（{}），无法唯一确认归属 OID，请刷新 Stash 列表核对",
                            probe_err.message
                        )),
                        post_probe_error: Some(probe_err.message),
                    }));
                }
            }
        }

        let delta = after_entries.len().saturating_sub(before_entries.len());
        Ok(attach_keep_index_check(StashSaveExecOutcome {
            created_stash_oid: None,
            identity_uncertain: true,
            diagnostic_output: Some(format!(
                "Stash 写入已完成，但写后检测到外部并发修改了 Stash 列表（净增 {delta} 条记录），无法唯一归属本次创建的 Stash OID，请刷新 Stash 列表核对"
            )),
            post_probe_error: None,
        }))
    };

    let post_closure = move |exec_outcome: StashSaveExecOutcome, snapshot, rescan_err| async move {
        let base_known_outcome = serde_json::json!({
            "createdStashOid": exec_outcome.created_stash_oid,
            "identityUncertain": exec_outcome.identity_uncertain,
            "diagnosticOutput": exec_outcome.diagnostic_output,
        });
        if let Some(err) = rescan_err {
            ensure_wave3a_session_before_delivery(
                handle_ref,
                session_token,
                &op_id_for_post,
                "stash_save",
                "创建 Stash",
                WriteCompletionStatus::Succeeded,
                base_known_outcome.clone(),
                Some(&err),
                exec_outcome.post_probe_error.as_deref(),
            )?;
            return Err(enrich_post_write_rescan_failure_with_status(
                err,
                &op_id_for_post,
                &snapshot,
                "stash_save",
                WriteCompletionStatus::Succeeded,
                base_known_outcome,
                exec_outcome.post_probe_error.as_deref(),
            ));
        }

        // W3A-R3-P1-05：在异步读取新建条目摘要前零 `.await` 复核不可变会话令牌
        ensure_wave3a_session_before_delivery(
            handle_ref,
            session_token,
            &op_id_for_post,
            "stash_save",
            "创建 Stash",
            WriteCompletionStatus::Succeeded,
            base_known_outcome,
            None,
            exec_outcome.post_probe_error.as_deref(),
        )?;

        #[cfg(test)]
        if let Some(hook) = before_summary_read_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Stash Save 摘要读取前测试钩子失败: {err}"))
            })?;
        }

        // W3A-R3-P1-04 & P1-05：显式处理单条摘要读取结果，绝不 `.ok().flatten()` 静默吞错或掩盖关仓 StaleState
        let mut diagnostic_output = exec_outcome.diagnostic_output;
        let mut post_probe_error = exec_outcome.post_probe_error;
        let created_entry = if let Some(ref oid) = exec_outcome.created_stash_oid {
            match reader::read_single_stash_entry_summary_for_session(
                handle_ref,
                session_token,
                oid,
                handle_ref.env_state(),
            )
            .await
            {
                Ok(Some(entry)) => Some(entry),
                Ok(None) => {
                    let note = format!(
                        "提示：Stash（OID {oid}）已成功创建，但写后单条摘要查询未找到对应唯一条目（可能已被外部并发变更），请刷新 Stash 列表核对"
                    );
                    diagnostic_output = append_save_diagnostic_line(diagnostic_output, note);
                    None
                }
                Err(summary_err) => {
                    // 先零 `.await` 复核会话，确保不会把关仓/换代 StaleState 当成普通摘要读取失败而交付旧快照
                    ensure_wave3a_session_before_delivery(
                        handle_ref,
                        session_token,
                        &op_id_for_post,
                        "stash_save",
                        "创建 Stash",
                        WriteCompletionStatus::Succeeded,
                        serde_json::json!({
                            "createdStashOid": exec_outcome.created_stash_oid,
                            "identityUncertain": exec_outcome.identity_uncertain,
                            "diagnosticOutput": diagnostic_output,
                            "summaryReadError": summary_err.message,
                        }),
                        None,
                        Some(summary_err.message.as_str()),
                    )?;
                    let note = format!(
                        "提示：Stash（OID {oid}）已成功创建，但写后读取新建条目摘要失败（{}），请刷新 Stash 列表核对",
                        summary_err.message
                    );
                    diagnostic_output = append_save_diagnostic_line(diagnostic_output, note);
                    if post_probe_error.is_none() {
                        post_probe_error = Some(summary_err.message);
                    }
                    None
                }
            }
        } else {
            None
        };

        #[cfg(test)]
        if let Some(hook) = after_summary_read_hook {
            tokio::task::spawn_blocking(hook).await.map_err(|err| {
                AppError::internal_error(format!("执行 Stash Save 摘要读取后测试钩子失败: {err}"))
            })?;
        }

        // W3A-R3-P1-05：最终交付响应前零 `.await` 复核不可变会话令牌（覆盖摘要读取后关仓窗口）
        ensure_wave3a_session_before_delivery(
            handle_ref,
            session_token,
            &op_id_for_post,
            "stash_save",
            "创建 Stash",
            WriteCompletionStatus::Succeeded,
            serde_json::json!({
                "createdStashOid": exec_outcome.created_stash_oid,
                "identityUncertain": exec_outcome.identity_uncertain,
                "diagnosticOutput": diagnostic_output,
            }),
            None,
            post_probe_error.as_deref(),
        )?;

        let resp = StashSaveResponse {
            operation_id: op_id_for_post,
            snapshot: snapshot.clone(),
            created_stash_oid: exec_outcome.created_stash_oid,
            identity_uncertain: exec_outcome.identity_uncertain,
            created_entry,
            diagnostic_output,
        };
        Ok((resp, snapshot))
    };

    #[cfg(test)]
    let outcome = if post_rescan_hook.is_some() {
        handle
            .execute_write_for_session_with_post_publish_and_rescan_hook_for_test(
                write_req,
                session_token,
                cancel,
                write_closure,
                post_closure,
                post_rescan_hook,
            )
            .await?
    } else {
        handle
            .execute_write_for_session_with_post_publish(
                write_req,
                session_token,
                cancel,
                write_closure,
                post_closure,
            )
            .await?
    };

    #[cfg(not(test))]
    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            write_closure,
            post_closure,
        )
        .await?;

    Ok(outcome.value)
}
