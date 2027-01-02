//! 单 Hunk 局部写引擎：写队列内原始来源指纹重验 + 无损补丁构造 + stdin 受控临时文件执行 `git apply`

use super::hunk_discard::{
    execute_isolated_hunk_discard, execute_isolated_hunk_discard_recreate,
    HunkDiscardPublishIoInjector, IsolatedHunkDiscardParams, IsolatedHunkDiscardRecreateParams,
};
use super::process_stdin::run_command_with_stdin_file;
use super::stage_paths_guard::validate_single_write_path;
use super::write_errors::classify_git_write_error;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, probe_state_async_cancellable, verify_request_repo_id,
    verify_write_context_identity_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::patcher::{build_single_hunk_patch, HunkPatchBuildInput};
use crate::git::reader::{
    read_live_hunk_diff_source_for_write, verify_hunk_write_source_anchor_unchanged,
    HunkWriteTargetAnchor, LiveHunkDiffSource, LiveHunkSourceCheckInput, RawDiffBasis,
    RawWorktreeFileAnchor,
};
use crate::git::state::{self, StateAction};
use crate::ipc::{AppError, ApplyHunkRequest, DiffBasis, HunkAction, RepoSnapshot};
use crate::ipc_m12::validate_apply_hunk_request;
use crate::platform::{self, AuthMode, ExclusiveTempDir};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteOpRequest};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 托管隔离临时目录中的补丁文件，离开作用域自动清理，绝不写入用户工作区
pub(super) struct PatchTempFileGuard {
    _dir: ExclusiveTempDir,
    file_path: PathBuf,
}

impl PatchTempFileGuard {
    pub(super) fn file_path(&self) -> &Path {
        &self.file_path
    }
}

/// 将内存补丁字节按 64 KiB 分块可取消写入系统隔离临时目录的独立文件（绝不写入用户仓库工作区，P1-R4-08）
async fn write_patch_temp_file_async(
    patch_bytes: Vec<u8>,
    cancel: Option<&CancellationToken>,
) -> Result<PatchTempFileGuard, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            "写入临时补丁文件已取消",
            None,
            None,
        ));
    }
    let cancel_owned = cancel.cloned();
    tokio::task::spawn_blocking(move || -> Result<PatchTempFileGuard, AppError> {
        let dir = ExclusiveTempDir::new("turret-hunk-patch")
            .map_err(|err| AppError::io_error(format!("创建临时补丁目录失败: {err}")))?;
        let file_path = dir.path().join("hunk.patch");
        let mut file = crate::platform::create_private_file_new(&file_path)
            .map_err(|err| AppError::io_error(format!("创建临时补丁文件失败: {err}")))?;
        for chunk in patch_bytes.chunks(64 * 1024) {
            if cancel_owned
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(AppError::cancelled(
                    None,
                    "写入临时补丁文件已取消",
                    None,
                    None,
                ));
            }
            file.write_all(chunk)
                .map_err(|err| AppError::io_error(format!("写入临时补丁文件失败: {err}")))?;
        }
        Ok(PatchTempFileGuard {
            _dir: dir,
            file_path,
        })
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待临时补丁文件写入任务失败: {err}")))?
}

/// 测试专用：在来源重验与临时补丁写入后、紧邻启动 `git apply` 前触发的竞态注入钩子
#[cfg(test)]
pub(super) type HunkBeforeApplySpawnHook = Box<dyn FnOnce() + Send + 'static>;

#[cfg(not(test))]
pub(super) type HunkBeforeApplySpawnHook = Box<dyn FnOnce() + Send + 'static>;

/// 在单仓串行写队列内对单个 Hunk 执行 Stage / Unstage / Discard 局部写入
///
/// 安全保证：
/// - 写前在会话绑定串行队列内重读原始差异并按 `compute_diff_source_fingerprint` 同源算法重算来源指纹；
/// - 来源过期（外部 IDE 同长度改写、换行变化、改名、删除或外部 Git 改动 Index/HEAD）一律拒写并返回 `StaleState`；
/// - `ignoreWhitespace == true` 或来源指纹对应忽略空白视图时一律拒绝并返回清晰中文错误；
/// - 在启动 `git apply` 紧邻前再次复核工作区原始字节、HEAD、Index 与取消/会话状态；
/// - 通过隔离临时文件经 stdin 喂给 `git apply`，失败绝不降级整文件覆盖，写后无论成败均强制重扫。
pub async fn apply_hunk(
    handle: &RepoHandle,
    request: ApplyHunkRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    let session_token = handle.session_token();
    apply_hunk_for_session(handle, &session_token, request, cancel).await
}

/// 在已捕获的不可变仓库会话令牌约束下执行单 Hunk 局部写入（关闭关仓与注册之间的取消窗口，P1-09）
pub async fn apply_hunk_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ApplyHunkRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    apply_hunk_internal(handle, session_token, request, cancel, None, None, None).await
}

#[cfg(test)]
pub(super) async fn apply_hunk_with_before_spawn_hook(
    handle: &RepoHandle,
    request: ApplyHunkRequest,
    cancel: Option<&CancellationToken>,
    before_apply_spawn_hook: Option<HunkBeforeApplySpawnHook>,
) -> Result<RepoSnapshot, AppError> {
    let session_token = handle.session_token();
    apply_hunk_internal(
        handle,
        &session_token,
        request,
        cancel,
        before_apply_spawn_hook,
        None,
        None,
    )
    .await
}

#[cfg(test)]
pub(super) async fn apply_hunk_with_after_temp_prepared_hook(
    handle: &RepoHandle,
    request: ApplyHunkRequest,
    cancel: Option<&CancellationToken>,
    after_temp_prepared_hook: Option<HunkBeforeApplySpawnHook>,
) -> Result<RepoSnapshot, AppError> {
    let session_token = handle.session_token();
    apply_hunk_internal(
        handle,
        &session_token,
        request,
        cancel,
        None,
        after_temp_prepared_hook,
        None,
    )
    .await
}

#[cfg(test)]
pub(super) async fn apply_hunk_with_publish_io_injector(
    handle: &RepoHandle,
    request: ApplyHunkRequest,
    cancel: Option<&CancellationToken>,
    inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
) -> Result<RepoSnapshot, AppError> {
    let session_token = handle.session_token();
    apply_hunk_internal(
        handle,
        &session_token,
        request,
        cancel,
        None,
        None,
        inject_publish_io_error,
    )
    .await
}

async fn apply_hunk_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: ApplyHunkRequest,
    cancel: Option<&CancellationToken>,
    before_apply_spawn_hook: Option<HunkBeforeApplySpawnHook>,
    after_temp_prepared_hook: Option<HunkBeforeApplySpawnHook>,
    inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
) -> Result<RepoSnapshot, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_apply_hunk_request(&request)?;

    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{}'（代次 {}）已关闭，已拒绝执行 Hunk 局部写入",
                request.repo_id,
                session_token.session_generation()
            ),
            Some(request.operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let worktree_for_check = handle.worktree_root().to_path_buf();
    let path_for_check = request.repo_path.clone();
    let validated_write_path = tokio::task::spawn_blocking(move || {
        validate_single_write_path(&worktree_for_check, &path_for_check)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("校验 Hunk 写入路径任务失败: {err}")))??;
    let validated_raw_bytes = validated_write_path.raw_bytes;
    let validated_rel_path = validated_write_path.rel_path;

    let write_req = WriteOpRequest::new(request.operation_id.clone()).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let extra_envs = handle.git_env_overrides();
    let handle_for_closure = handle;
    let handle_for_post = handle;
    let raw_basis = match request.basis {
        DiffBasis::Unstaged => RawDiffBasis::Unstaged,
        DiffBasis::Staged => RawDiffBasis::Staged,
        DiffBasis::Commit => {
            return Err(AppError::invalid_input(
                "Commit 历史只读基准不支持执行 Hunk 局部写入操作",
            ));
        }
    };

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "Hunk 局部写入操作已取消",
                )?;
                if session_token.is_closed() || !handle_for_closure.is_session_token_current(session_token) {
                    return Err(AppError::stale_state(
                        "仓库会话已关闭，已中止 Hunk 局部写入",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                // P1-R5-07：首次只读状态探测贯穿取消令牌，运行期间取消立即返回 Cancelled 而非 GitCliFailed
                let probe = probe_state_async_cancellable(
                    &ctx.worktree_root,
                    &ctx.env_state,
                    &ctx.git_env_overrides,
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                )
                .await?;
                match request.action {
                    HunkAction::Stage => state::validate_state_action(&probe, StateAction::Stage)?,
                    HunkAction::Unstage => {
                        state::validate_state_action(&probe, StateAction::Unstage)?
                    }
                    HunkAction::Discard => {
                        // Discard 统一交由下游 `read_live_hunk_diff_source_for_write` 先执行精确 ITA (`ce_flags`) 与实时差异核验，
                        // 避免 `git add -N` 叠加 assume-unchanged/skip-worktree 时在 `has_unstaged_changes` 处提前误报
                    }
                }

                // 捕获持有写锁时的基线快照（版本与 `ctx.base_*` 严格一致），同源重算原始差异与来源指纹
                let mut base_snapshot = handle_for_closure.latest_snapshot();
                base_snapshot.state_version = ctx.base_state_version;
                base_snapshot.index_version = ctx.base_index_version;
                base_snapshot.head_kind = probe.head_kind;
                base_snapshot.head_branch = probe.head_branch.clone();
                base_snapshot.head_oid = probe.head_oid.clone();
                let base_fixed = handle_for_closure.latest_fixed_index_snapshot();

                let (pub_state, pub_index, published_targets) =
                    handle_for_closure.latest_published_worktree_targets();
                let empty_targets = std::collections::HashMap::new();
                let published_targets_ref =
                    if pub_state == ctx.base_state_version && pub_index == ctx.base_index_version {
                        published_targets.as_ref()
                    } else {
                        &empty_targets
                    };

                let live_source = read_live_hunk_diff_source_for_write(LiveHunkSourceCheckInput {
                    worktree_root: &ctx.worktree_root,
                    git_dir: &ctx.git_dir,
                    common_dir: &ctx.common_dir,
                    is_linked_worktree: ctx.is_linked_worktree,
                    env_state: &ctx.env_state,
                    extra_envs: &extra_envs,
                    snapshot: &base_snapshot,
                    fixed: &base_fixed,
                    session_generation: session_token.session_generation(),
                    published_worktree_targets: published_targets_ref,
                    repo_path: &request.repo_path,
                    basis: request.basis,
                    action: request.action,
                    expected_source_fingerprint: &request.source_fingerprint,
                    cancel: ctx.cancel.as_ref(),
                })
                .await?;

                let (
                    canonical_repo_path,
                    raw_diff_bytes,
                    is_untracked_file,
                    is_intent_to_add,
                    source_anchor,
                ) = match live_source {
                    LiveHunkDiffSource::MatchesIgnoreWhitespaceView => {
                        return Err(AppError::invalid_input(
                            "当前 Diff 来源指纹来自忽略空白（Ignore Whitespace）视图，为防止行偏移错打已拒绝局部 Hunk 写入，请关闭忽略空白后重试",
                        ));
                    }
                    LiveHunkDiffSource::MissingOrEmpty => {
                        return Err(AppError::stale_state(
                            format!(
                                "目标文件 '{}' 的原始差异已过期或已被外部修改/删除，已拒绝写入，请刷新最新 Diff 后重试",
                                request.repo_path
                            ),
                            Some(ctx.operation_id.clone()),
                            Some(ctx.base_state_version),
                            Some(ctx.base_index_version),
                        ));
                    }
                    LiveHunkDiffSource::UnsupportedKind {
                        source_fingerprint,
                        reason,
                    } => {
                        if source_fingerprint != request.source_fingerprint {
                            return Err(AppError::stale_state(
                                format!(
                                    "目标文件 '{}' 在入队后已被外部修改（来源指纹已过期），已拒绝局部 Hunk 写入，请刷新最新 Diff 后重试",
                                    request.repo_path
                                ),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ));
                        }
                        return Err(AppError::invalid_input(reason));
                    }
                    LiveHunkDiffSource::Text {
                        canonical_repo_path,
                        source_fingerprint,
                        raw_diff_bytes,
                        is_untracked_file,
                        is_intent_to_add,
                        source_anchor,
                    } => {
                        if source_fingerprint != request.source_fingerprint {
                            return Err(AppError::stale_state(
                                format!(
                                    "目标文件 '{}' 的原始差异来源指纹已过期（工作区、索引或 HEAD 已发生外部变动），已拒绝写入，请刷新最新 Diff 后重试",
                                    request.repo_path
                                ),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ));
                        }
                        (
                            canonical_repo_path,
                            raw_diff_bytes,
                            is_untracked_file,
                            is_intent_to_add,
                            source_anchor,
                        )
                    }
                };

                // 使用纯内存 patcher 构造单个 Hunk 的无损补丁（含 P0-01 坐标重算、P0-02 /dev/null 拒写与 P1-01 零上下文拦截）
                let built_patch = build_single_hunk_patch(&HunkPatchBuildInput {
                    raw_diff_bytes: &raw_diff_bytes,
                    target_repo_path: &canonical_repo_path,
                    basis: request.basis,
                    action: request.action,
                    hunk_index: request.hunk_index,
                    hunk_id: request.hunk_id.as_deref(),
                    ignore_whitespace: request.ignore_whitespace,
                    is_untracked_file,
                    is_intent_to_add,
                })?;

                // 写入受控临时文件并经 stdin 投递给 `git apply`（绝不写入用户工作区，支持写入中取消，用后自动清理）
                let patch_guard =
                    write_patch_temp_file_async(built_patch.patch_bytes, ctx.cancel.as_ref())
                        .await?;

                // P0-R5-02 / P0-R6-01 / P0-R6-02 / P1-R6-03：工作区已跟踪 Hunk Discard 不再在真实工作区裸跑 `git apply --reverse`；
                // - 常规文件：隔离副本执行反向补丁 + 流式核验未选区域逐字节保真 + 保留权限/ACL/macOS xattr 与资源分支 + 同目录原子替换；
                // - 已删除文本文件（新侧 /dev/null 且当前仍 Missing）：隔离副本反向创建 + 禁止覆盖原子发布。
                if request.action == HunkAction::Discard {
                    // d04 撤销支持：在隔离 Hunk Discard 执行前捕获受影响文件的精确写前内容（超限大文件拒录但不阻断正常 Discard）
                    let undo_pre = crate::undo_stack::capture_hunk_discard_pre_state(
                        handle_for_closure,
                        &ctx,
                        &canonical_repo_path,
                        validated_raw_bytes.clone(),
                        request.hunk_index,
                        ctx.cancel.as_ref(),
                    )
                    .await?;
                    // R2-08：隔离 Hunk Discard / Recreate 在原子发布前基于实际写入私有临时文件的内容与元数据直接返回写后指纹
                    let published_fp = match (&source_anchor.target, built_patch.is_deleted_file_recreation) {
                        (
                            HunkWriteTargetAnchor::Unstaged(RawWorktreeFileAnchor::Regular {
                                identity,
                                ..
                            }),
                            false,
                        ) => {
                            let unselected_spec =
                                built_patch.discard_unselected_spec.as_ref().ok_or_else(|| {
                                    AppError::internal_error(
                                        "缺少常规已跟踪文件单块 Discard 的未选区域校验规格",
                                    )
                                })?;
                            execute_isolated_hunk_discard(IsolatedHunkDiscardParams {
                                ctx: &ctx,
                                handle: handle_for_closure,
                                session_token,
                                extra_envs: &extra_envs,
                                rel_path: &validated_rel_path,
                                canonical_repo_path: &canonical_repo_path,
                                orig_identity: *identity,
                                source_anchor: &source_anchor,
                                git_apply_args: &built_patch.git_apply_args,
                                unselected_spec,
                                patch_guard: &patch_guard,
                                before_apply_spawn_hook,
                                after_temp_prepared_hook,
                                inject_publish_io_error,
                            })
                            .await?
                        }
                        (HunkWriteTargetAnchor::Unstaged(RawWorktreeFileAnchor::Missing), true) => {
                            execute_isolated_hunk_discard_recreate(
                                IsolatedHunkDiscardRecreateParams {
                                    ctx: &ctx,
                                    handle: handle_for_closure,
                                    session_token,
                                    extra_envs: &extra_envs,
                                    rel_path: &validated_rel_path,
                                    canonical_repo_path: &canonical_repo_path,
                                    source_anchor: &source_anchor,
                                    git_apply_args: &built_patch.git_apply_args,
                                    patch_guard: &patch_guard,
                                    before_apply_spawn_hook,
                                    after_temp_prepared_hook,
                                    inject_publish_io_error,
                                },
                            )
                            .await?
                        }
                        (HunkWriteTargetAnchor::Unstaged(RawWorktreeFileAnchor::Missing), false) => {
                            return Err(AppError::stale_state(
                                format!(
                                    "目标文件 '{}' 当前已不存在但补丁并非已删除文本文件反向创建，请刷新后重试",
                                    request.repo_path
                                ),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ));
                        }
                        (
                            HunkWriteTargetAnchor::Unstaged(RawWorktreeFileAnchor::Regular {
                                ..
                            }),
                            true,
                        ) => {
                            return Err(AppError::stale_state(
                                format!(
                                    "目标文件 '{}' 当前已重新存在，拒绝应用已删除文本文件的反向创建补丁以防覆盖，请刷新后重试",
                                    request.repo_path
                                ),
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ));
                        }
                        _ => {
                            return Err(AppError::invalid_input(format!(
                                "目标路径 '{}' 不是受支持的常规文本文件或已删除文本文件，拒绝执行单块 Discard",
                                request.repo_path
                            )));
                        }
                    };
                    drop(patch_guard);
                    let undo_outcome = crate::undo_stack::capture::flatten_finalize_outcome(
                        "丢弃代码块更改",
                        crate::undo_stack::finalize_hunk_discard_undo_record(
                            handle_for_closure,
                            &ctx,
                            undo_pre,
                            &canonical_repo_path,
                            published_fp,
                        )
                        .await,
                    );
                    return Ok(undo_outcome);
                }

                let patch_open_path = patch_guard.file_path().to_path_buf();
                let stdin_file =
                    tokio::task::spawn_blocking(move || fs::File::open(&patch_open_path))
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!("打开临时补丁文件任务失败: {err}"))
                        })?
                        .map_err(|err| {
                            AppError::io_error(format!("打开临时补丁文件失败: {err}"))
                        })?;

                if let Some(hook) = before_apply_spawn_hook {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!("执行 Hunk 写前竞态测试钩子失败: {err}"))
                    })?;
                }

                // P1-02 / P1-09：实际启动 `git apply` 紧邻前复核取消态、会话活跃性、规范仓库身份、外部锁及工作区原始字节/HEAD/Index 锚点
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "Hunk 局部写入操作已取消",
                )?;
                if session_token.is_closed() || !handle_for_closure.is_session_token_current(session_token) {
                    return Err(AppError::stale_state(
                        "仓库会话在启动 git apply 前已关闭，已中止局部写入",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_hunk_write_source_anchor_unchanged(
                    &ctx.worktree_root,
                    &ctx.git_dir,
                    &ctx.common_dir,
                    ctx.is_linked_worktree,
                    &ctx.env_state,
                    &extra_envs,
                    &canonical_repo_path,
                    raw_basis,
                    &source_anchor,
                    &ctx.operation_id,
                    ctx.base_state_version,
                    ctx.base_index_version,
                    ctx.cancel.as_ref(),
                )
                .await?;

                // P0-R8-04：无论常规实例还是 D0 隔离实例，Hunk Stage / Unstage（git apply --cached / --cached --reverse）
                // 均显式禁用外部 fsmonitor，并将 core.hooksPath 指向经独占创建并实时核验为空的隔离目录
                let empty_hooks_dir = tokio::task::spawn_blocking(
                    platform::ensure_verified_empty_hooks_dir,
                )
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "核验 Hunk 局部写入禁用外部 Hook 空目录任务失败: {err}"
                    ))
                })?
                .map_err(|err| {
                    AppError::io_error(format!(
                        "创建或核验 Hunk 局部写入禁用外部 Hook 的隔离空目录失败: {err}"
                    ))
                })?;
                let mut hooks_kv = OsString::from("core.hooksPath=");
                hooks_kv.push(path_for_git_env(&empty_hooks_dir));

                let mut args = vec![
                    OsString::from("-c"),
                    OsString::from("core.fsmonitor=false"),
                    OsString::from("-c"),
                    hooks_kv,
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("apply.whitespace=nowarn"),
                    OsString::from("apply"),
                ];
                for flag in &built_patch.git_apply_args {
                    args.push(OsString::from(flag));
                }

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let cmd = build_write_git_command_with_auth_and_envs(
                    &runner,
                    &ctx,
                    &args,
                    false,
                    AuthMode::BackgroundNonInteractive,
                    &extra_envs,
                )?;
                let op_label = match request.action {
                    HunkAction::Stage => "git apply --cached",
                    HunkAction::Unstage => "git apply --cached --reverse",
                    HunkAction::Discard => "git apply --reverse",
                };
                let output = run_command_with_stdin_file(
                    &ctx.env_state,
                    cmd,
                    stdin_file,
                    ctx.cancel.as_ref(),
                    Some(WRITE_GIT_TIMEOUT),
                )
                .await?;
                drop(patch_guard);

                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        format!("{op_label} 已取消"),
                        None,
                        None,
                    ));
                }
                if !output.success {
                    return Err(classify_git_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        op_label,
                    ));
                }

                Ok::<Result<Option<crate::undo_stack::types::UndoRecord>, String>, AppError>(Ok(
                    None,
                ))
            },
            |value, snapshot, rescan_err| async move {
                if let Some(err) = rescan_err {
                    // 若 Hunk Discard 已落盘但重扫失败，清理旧栈顶避免继续展示过期撤销项（P1-08 / P2-04）
                    if matches!(value, Ok(Some(_)) | Err(_)) {
                        crate::undo_stack::capture::commit_captured_undo_outcome(
                            handle_for_post,
                            Err("丢弃代码块更改后写后重扫失败，已跳过撤销记录并清理过期撤销栈顶"
                                .to_string()),
                        );
                    }
                    return Err(err);
                }
                // P2-04：在写锁释放前的 post_publish 阶段原子交付撤销记录
                crate::undo_stack::capture::commit_captured_undo_outcome(handle_for_post, value);
                Ok(((), snapshot))
            },
        )
        .await?;

    Ok(outcome.snapshot)
}
