//! Git CLI 串行写引擎：路径安全校验、暂存/撤暂存、提交（含 Hook 实时输出与脱敏）、头部建分支与状态机退出操作

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{mpsc, Notify};

use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState, ProcessRunner};
use crate::git::reader::{self, IndexFingerprint};
use crate::git::state::{self, OperationExitAction, RepoStateProbe, StateAction};
use crate::ipc::{
    sanitize_diagnostic, AppError, CommitRequest, FileChangeStatus, HeadKind, RepoOperationKind,
    RepoSnapshot, StagePathsRequest, UnstagePathsRequest,
};
use crate::platform::{self, AuthMode, ExclusiveTempDir, PathResolutionMode, PlatformTarget};
use crate::repo_manager::{
    derive_repo_id, resolve_canonical_repo_paths, RepoHandle, WriteContext, WriteOpRequest,
};

/// 常规本地 Git 写命令超时上限（30 秒）
const WRITE_GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// `git commit`（可能运行本地 pre-commit / commit-msg Hook）超时上限（120 秒）
const COMMIT_GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// 引用名格式校验与只读辅助查询超时上限（10 秒）
const AUX_GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// 进程树优雅退出宽限期与强杀确认超时（与 `env_fix` 保持一致）
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);
const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Hook 实时输出行转发轮询间隔、有界队列容量与超时强停回收窗口
const HOOK_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(10);
const HOOK_LINE_QUEUE_CAPACITY: usize = 1_024;
const FORWARD_ABORT_RECLAIM_TIMEOUT: Duration = Duration::from_millis(100);

/// `git commit --no-verify` 跳过范围的如实说明
const NO_VERIFY_SKIPPED_NOTE: &str = "git commit --no-verify skips only pre-commit and commit-msg hooks; prepare-commit-msg, commit signing, author identity checks, and repository locks remain enforced.";

/// Hook 实时输出行回调句柄（线程安全，按脱敏后的逐行文本实时转发）
pub type HookOutputSink = Arc<dyn Fn(&str) + Send + Sync>;

/// 提交成功后的结构化返回结果（含最新快照、新提交 OID、Hook 输出与 `--no-verify` 跳过范围说明）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitOutcome {
    pub snapshot: RepoSnapshot,
    pub commit_oid: String,
    pub hook_stdout: String,
    pub hook_stderr: String,
    pub skipped_hooks: Vec<String>,
    pub skipped_hooks_note: Option<String>,
}

/// 基于当前 HEAD 创建新分支的请求（不切走 HEAD）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBranchAtHeadRequest {
    pub branch_name: String,
    pub operation_id: String,
    pub expected_state_version: Option<u64>,
    pub expected_index_version: Option<u64>,
}

impl CreateBranchAtHeadRequest {
    /// 构造不附带版本预期的基于 HEAD 建分支请求
    pub fn new(branch_name: impl Into<String>, operation_id: impl Into<String>) -> Self {
        Self {
            branch_name: branch_name.into(),
            operation_id: operation_id.into(),
            expected_state_version: None,
            expected_index_version: None,
        }
    }

    /// 绑定写前乐观并发预期版本
    pub fn with_expected_versions(
        mut self,
        expected_state_version: Option<u64>,
        expected_index_version: Option<u64>,
    ) -> Self {
        self.expected_state_version = expected_state_version;
        self.expected_index_version = expected_index_version;
        self
    }
}

/// 基于当前 HEAD 创建新分支成功后的返回结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateBranchOutcome {
    pub branch_name: String,
    pub target_oid: String,
    pub snapshot: RepoSnapshot,
}

/// 进行中仓库操作（Merge / Rebase / CherryPick / Revert）的推进或退出请求
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationExitRequest {
    pub action: OperationExitAction,
    pub operation_id: String,
    pub expected_state_version: Option<u64>,
    pub expected_index_version: Option<u64>,
}

impl OperationExitRequest {
    /// 构造不附带版本预期的仓库操作推进/退出请求
    pub fn new(action: OperationExitAction, operation_id: impl Into<String>) -> Self {
        Self {
            action,
            operation_id: operation_id.into(),
            expected_state_version: None,
            expected_index_version: None,
        }
    }

    /// 绑定写前乐观并发预期版本
    pub fn with_expected_versions(
        mut self,
        expected_state_version: Option<u64>,
        expected_index_version: Option<u64>,
    ) -> Self {
        self.expected_state_version = expected_state_version;
        self.expected_index_version = expected_index_version;
        self
    }
}

/// 在单仓串行写队列内暂存指定相对路径列表（覆盖新增、修改、已删除跟踪文件、未跟踪文件与已解决冲突文件）
pub async fn stage_paths(
    handle: &RepoHandle,
    request: StagePathsRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let validated_paths =
        validate_write_repo_paths_async(handle.worktree_root(), &request.paths).await?;

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git add cancelled")?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe = probe_state_async(&ctx.worktree_root, &ctx.env_state).await?;
            state::validate_state_action(&probe, StateAction::Stage)?;

            let runner = ProcessRunner::new(ctx.env_state.clone());
            let is_unborn = probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none();
            // 在写队列内按当前权威 Index、HEAD 树与工作区状态复核每个请求路径：
            // - 拒绝普通目录与未选中的双向文件-目录祖先冲突，杜绝 `git add` 递归暂存或隐式删掉未选暂存项；
            // - 已追踪删除文件（含被同名目录取代的场景）改走精确 `update-index --force-remove -z --stdin`
            let index_state = read_authoritative_index_state(&runner, &ctx).await?;
            let head_state = match probe.head_oid.as_deref() {
                Some(head_oid) if !is_unborn => {
                    Some(read_authoritative_head_tree_state(&runner, &ctx, head_oid).await?)
                }
                _ => None,
            };
            let conflict_ctx = StageConflictContext {
                operation_id: ctx.operation_id.clone(),
                base_state_version: ctx.base_state_version,
                base_index_version: ctx.base_index_version,
            };
            let plan = classify_stage_paths_async(
                &ctx.worktree_root,
                validated_paths,
                index_state,
                head_state,
                conflict_ctx,
            )
            .await?;

            if !plan.force_remove_paths.is_empty() {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git add cancelled")?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                run_update_index_force_remove(
                    &ctx,
                    plan.force_remove_paths,
                    "git update-index --force-remove",
                )
                .await?;
            }

            if !plan.add_paths.is_empty() {
                let pathspec_guard =
                    write_nul_paths_temp_file_async("turret-stage-paths", plan.add_paths).await?;

                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, "git add cancelled")?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                let mut pathspec_flag = OsString::from("--pathspec-from-file=");
                pathspec_flag.push(path_for_git_env(pathspec_guard.file_path()));
                let args = vec![
                    OsString::from("--literal-pathspecs"),
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("add"),
                    pathspec_flag,
                    OsString::from("--pathspec-file-nul"),
                ];

                let cmd = build_write_git_command(&runner, &ctx, &args, false);
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                    .await?;
                drop(pathspec_guard);

                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git add cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    return Err(classify_git_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git add",
                    ));
                }
            }

            Ok(())
        })
        .await?;

    Ok(outcome.snapshot)
}

/// 在单仓串行写队列内取消暂存指定相对路径列表（区分有 HEAD 与 Unborn 空仓，绝不改工作区字节）
pub async fn unstage_paths(
    handle: &RepoHandle,
    request: UnstagePathsRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let validated_paths =
        validate_write_repo_paths_async(handle.worktree_root(), &request.paths).await?;

    // 提前采集当前快照中已识别的重命名对（`index_status == Renamed` 且携带 `old_path`），
    // 与写队列内权威 Index/HEAD 探测结果合并校验，对单路径重命名撤销做后端成对兜底
    let snapshot_rename_hints: Vec<(String, String)> = handle
        .latest_snapshot()
        .files
        .into_iter()
        .filter(|entry| entry.index_status == FileChangeStatus::Renamed)
        .filter_map(|entry| entry.old_path.map(|old_path| (old_path, entry.repo_path)))
        .collect();

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git unstage cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe = probe_state_async(&ctx.worktree_root, &ctx.env_state).await?;
            state::validate_state_action(&probe, StateAction::Unstage)?;

            let runner = ProcessRunner::new(ctx.env_state.clone());
            let is_unborn = probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none();

            // 在写队列内按当前权威 Index、HEAD 树与工作区复核全部待撤销路径：
            // 接受重命名新旧双路径（旧路径仅存于 HEAD、新路径存于 Index/工作区），同时禁止目录递归展开
            let index_state = read_authoritative_index_state(&runner, &ctx).await?;
            let head_state = match probe.head_oid.as_deref() {
                Some(head_oid) if !is_unborn => {
                    Some(read_authoritative_head_tree_state(&runner, &ctx, head_oid).await?)
                }
                _ => None,
            };
            // 识别当前仍在 Index 中保持配对删除/新增状态的已暂存重命名对，单侧传入时自动补全 `[old_path, new_path]`
            let verified_rename_pairs = if let (Some(head_oid), Some(head_ref)) = (
                probe.head_oid.as_deref().filter(|_| !is_unborn),
                head_state.as_ref(),
            ) {
                let live_rename_pairs =
                    read_authoritative_staged_rename_pairs(&runner, &ctx, head_oid).await?;
                collect_verified_staged_rename_pairs(
                    live_rename_pairs,
                    &snapshot_rename_hints,
                    &index_state,
                    head_ref,
                )
            } else {
                Vec::new()
            };
            let raw_paths = validate_unstage_paths_async(
                &ctx.worktree_root,
                validated_paths,
                index_state,
                head_state,
            )
            .await?;
            let raw_paths =
                expand_unstage_paths_with_rename_pairs(raw_paths, &verified_rename_pairs);

            if is_unborn {
                // 空仓无 HEAD 时使用 `git update-index --force-remove -z --stdin`：
                // 支持半选文件撤销暂存（Index 同时不同于工作区与空 HEAD），绝不触碰工作区且永不目录递归
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git unstage cancelled",
                )?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                run_update_index_force_remove(&ctx, raw_paths, "git update-index --force-remove")
                    .await?;
            } else {
                // 有 HEAD 时使用 `git reset -q --pathspec-from-file=<tmp> --pathspec-file-nul HEAD`：
                // 原子重置重命名新旧双路径与大批量路径，仅恢复 Index 至 HEAD、不改工作区
                let pathspec_guard =
                    write_nul_paths_temp_file_async("turret-unstage-paths", raw_paths).await?;

                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "git unstage cancelled",
                )?;
                verify_write_context_identity_async(&ctx).await?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

                let mut pathspec_flag = OsString::from("--pathspec-from-file=");
                pathspec_flag.push(path_for_git_env(pathspec_guard.file_path()));
                let args = vec![
                    OsString::from("--literal-pathspecs"),
                    OsString::from("-c"),
                    OsString::from("color.ui=false"),
                    OsString::from("-c"),
                    OsString::from("core.quotePath=false"),
                    OsString::from("reset"),
                    OsString::from("-q"),
                    pathspec_flag,
                    OsString::from("--pathspec-file-nul"),
                    OsString::from("HEAD"),
                ];

                let cmd = build_write_git_command(&runner, &ctx, &args, false);
                let output = runner
                    .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                    .await?;
                drop(pathspec_guard);

                if output.cancelled {
                    return Err(AppError::cancelled(
                        Some(ctx.operation_id),
                        "git reset HEAD cancelled",
                        None,
                        None,
                    ));
                }
                if !output.success {
                    return Err(classify_git_write_error(
                        &output,
                        &ctx.git_dir,
                        &ctx.operation_id,
                        "git reset HEAD",
                    ));
                }
            }

            Ok(())
        })
        .await?;

    Ok(outcome.snapshot)
}

#[derive(Debug, Clone)]
struct CommitPrecondition {
    head_kind: HeadKind,
    head_oid: Option<String>,
    operation_kind: RepoOperationKind,
    conflict_count: u32,
    index_fingerprint: IndexFingerprint,
}

struct CommitExecOutput {
    verified_created_oid: Option<String>,
    fallback_head_oid: Option<String>,
    hook_stdout: String,
    hook_stderr: String,
}

/// 在单仓串行写队列内执行 Git 提交（50/72 绝不截断、支持 `--amend`/`--no-verify`、实时转发 Hook 输出）
pub async fn commit(
    handle: &RepoHandle,
    request: CommitRequest,
    hook_sink: Option<HookOutputSink>,
    cancel: Option<&CancellationToken>,
) -> Result<CommitOutcome, AppError> {
    commit_internal(handle, request, hook_sink, cancel, None).await
}

async fn commit_internal(
    handle: &RepoHandle,
    request: CommitRequest,
    hook_sink: Option<HookOutputSink>,
    cancel: Option<&CancellationToken>,
    before_final_check: Option<Box<dyn FnOnce() + Send>>,
) -> Result<CommitOutcome, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }
    if request.subject.trim().is_empty() {
        return Err(AppError::invalid_input("Commit subject must not be empty"));
    }

    let operation_id_for_err = request.operation_id.clone();
    let full_message = build_commit_message(&request.subject, &request.body);
    let amend = request.amend;
    let no_verify = request.no_verify;

    // 若句柄缓存版本与调用方预期版本一致，则提前捕获提交基线用于收敛外部并发竞争窗口
    let pre_snap = handle.latest_snapshot();
    let pre_fixed = handle.latest_fixed_index_snapshot();
    let expected_baseline = if pre_snap.state_version == request.expected_state_version
        && pre_snap.index_version == request.expected_index_version
        && pre_fixed.index_version == request.expected_index_version
    {
        Some(CommitPrecondition {
            head_kind: pre_snap.head_kind,
            head_oid: pre_snap.head_oid,
            operation_kind: pre_snap.operation_kind,
            conflict_count: pre_snap.conflict_count,
            index_fingerprint: pre_fixed.index_fingerprint,
        })
    } else {
        None
    };

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git commit cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let initial_probe = probe_state_async(&ctx.worktree_root, &ctx.env_state).await?;
            validate_commit_state(&initial_probe, amend)?;
            let initial_index_fp = compute_index_fingerprint_async(&ctx.git_dir).await?;

            if let Some(expected) = expected_baseline.as_ref() {
                if !commit_precondition_matches(expected, &initial_probe, &initial_index_fp) {
                    return Err(AppError::stale_state(
                        "Repository HEAD, index, or operation state changed externally before git commit",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
            }

            let baseline = CommitPrecondition {
                head_kind: initial_probe.head_kind,
                head_oid: initial_probe.head_oid.clone(),
                operation_kind: initial_probe.operation_kind,
                conflict_count: initial_probe.conflict_count,
                index_fingerprint: initial_index_fp,
            };

            let runner = ProcessRunner::new(ctx.env_state.clone());
            let pre_head_parents = if amend {
                match baseline.head_oid.as_deref() {
                    Some(head_oid) => read_commit_object_parents(&runner, &ctx, head_oid).await?,
                    None => Vec::new(),
                }
            } else {
                Vec::new()
            };

            // 通过排他临时文件 `-F <file>` + `--cleanup=verbatim` 传递完整长标题与多段正文，
            // 同时在同一排他临时目录内分配 `trace2.jsonl` 以获取可验证的 Hook 失败证据
            let message_bytes = full_message.into_bytes();
            let (_msg_dir_guard, msg_file_path, trace2_file_path) = tokio::task::spawn_blocking(
                move || -> Result<(ExclusiveTempDir, PathBuf, PathBuf), AppError> {
                    let dir = ExclusiveTempDir::new("turret-commit-msg").map_err(|err| {
                        AppError::io_error(format!(
                            "Failed creating temporary commit message directory: {err}"
                        ))
                    })?;
                    let file_path = dir.path().join("COMMIT_EDITMSG");
                    fs::write(&file_path, &message_bytes).map_err(|err| {
                        AppError::io_error(format!(
                            "Failed writing temporary commit message file: {err}"
                        ))
                    })?;
                    let trace2_path = dir.path().join("trace2.jsonl");
                    Ok((dir, file_path, trace2_path))
                },
            )
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining commit message file setup: {err}"))
            })??;

            if let Some(test_hook) = before_final_check {
                tokio::task::spawn_blocking(test_hook)
                    .await
                    .map_err(|err| {
                        AppError::internal_error(format!(
                            "Failed joining pre-commit test hook: {err}"
                        ))
                    })?;
            }

            // 临时消息文件写完之后、`git commit` 启动前的最后一步复核：
            // 严格校验取消标志、仓库规范身份、外部 index.lock、HEAD OID、Index 指纹与操作状态，
            // 最大限度收敛与外部进程之间的竞争窗口
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git commit cancelled",
            )?;
            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            let final_probe = probe_state_async(&ctx.worktree_root, &ctx.env_state).await?;
            let final_index_fp = compute_index_fingerprint_async(&ctx.git_dir).await?;
            if !commit_precondition_matches(&baseline, &final_probe, &final_index_fp) {
                return Err(AppError::stale_state(
                    "Repository HEAD, index, or operation state changed externally before git commit could start",
                    Some(ctx.operation_id.clone()),
                    Some(ctx.base_state_version),
                    Some(ctx.base_index_version),
                ));
            }
            validate_commit_state(&final_probe, amend)?;

            let mut args = vec![
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("-c"),
                OsString::from("core.editor=true"),
                OsString::from("commit"),
                OsString::from("--cleanup=verbatim"),
                OsString::from("-F"),
                path_for_git_env(&msg_file_path),
            ];
            if amend {
                args.push(OsString::from("--amend"));
            }
            if no_verify {
                args.push(OsString::from("--no-verify"));
            }

            let mut cmd = build_write_git_command(&runner, &ctx, &args, true);
            cmd.env("GIT_TRACE2_EVENT", path_for_git_env(&trace2_file_path));

            let (output, stream_incomplete_note) = match hook_sink {
                Some(sink) => {
                    let res = run_command_with_line_sink(
                        &ctx.env_state,
                        cmd,
                        sink,
                        ctx.cancel.as_ref(),
                        Some(COMMIT_GIT_TIMEOUT),
                    )
                    .await?;
                    let note = format_hook_stream_incomplete_note(
                        res.forward_timed_out,
                        res.dropped_lines,
                    );
                    (res.output, note)
                }
                None => {
                    let out = runner
                        .run_command(cmd, ctx.cancel.as_ref(), Some(COMMIT_GIT_TIMEOUT))
                        .await?;
                    (out, None)
                }
            };

            if output.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "git commit cancelled",
                    None,
                    None,
                ));
            }
            if !output.success {
                let hook_evidence =
                    read_trace2_hook_failure_evidence_async(&trace2_file_path).await;
                let mut err = classify_commit_error(
                    &output,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    &hook_evidence,
                );
                if let Some(note) = stream_incomplete_note {
                    append_stream_incomplete_note_to_error(&mut err, &note);
                }
                return Err(err);
            }

            let raw_stdout = output.stdout_lossy();
            let raw_stderr = output.stderr_lossy();

            let (verified_created_oid, fallback_head_oid) = resolve_created_commit_oid(
                &runner,
                &ctx,
                &raw_stdout,
                baseline.head_oid.as_deref(),
                &pre_head_parents,
                amend,
            )
            .await?;

            let mut hook_stderr = sanitize_hook_diagnostic(&raw_stderr);
            if let Some(note) = stream_incomplete_note {
                let clean_note = sanitize_hook_diagnostic(&note);
                if !hook_stderr.is_empty() && !hook_stderr.ends_with('\n') {
                    hook_stderr.push('\n');
                }
                hook_stderr.push_str(&clean_note);
            }
            let hook_stderr = sanitize_hook_diagnostic(&hook_stderr);
            let hook_stdout = sanitize_hook_diagnostic(&raw_stdout);

            Ok(CommitExecOutput {
                verified_created_oid,
                fallback_head_oid,
                hook_stdout,
                hook_stderr,
            })
        })
        .await?;

    // 明确区分本次提交创建的 commit_oid 与写后重扫时仓库的当前 HEAD（防止被 post-commit Hook 移动 HEAD 误导）
    let commit_oid = if let Some(verified_oid) = outcome.value.verified_created_oid {
        verified_oid
    } else if let Some(fallback_oid) = outcome.value.fallback_head_oid {
        if outcome.snapshot.head_oid.as_deref() == Some(fallback_oid.as_str()) {
            fallback_oid
        } else {
            return Err(AppError::stale_state(
                "Commit completed, but HEAD drifted before the created commit OID could be reliably confirmed",
                Some(operation_id_for_err),
                Some(outcome.snapshot.state_version),
                Some(outcome.snapshot.index_version),
            ));
        }
    } else {
        return Err(AppError::stale_state(
            "Commit completed, but the newly created commit OID could not be reliably confirmed due to HEAD drift",
            Some(operation_id_for_err),
            Some(outcome.snapshot.state_version),
            Some(outcome.snapshot.index_version),
        ));
    };

    let (skipped_hooks, skipped_hooks_note) = if no_verify {
        (
            vec!["pre-commit".to_string(), "commit-msg".to_string()],
            Some(NO_VERIFY_SKIPPED_NOTE.to_string()),
        )
    } else {
        (Vec::new(), None)
    };

    Ok(CommitOutcome {
        snapshot: outcome.snapshot,
        commit_oid,
        hook_stdout: outcome.value.hook_stdout,
        hook_stderr: outcome.value.hook_stderr,
        skipped_hooks,
        skipped_hooks_note,
    })
}

/// 在单仓串行写队列内基于当前 HEAD 创建分支（不切走 HEAD，分离头保持 Detached）
pub async fn create_branch_at_head(
    handle: &RepoHandle,
    request: CreateBranchAtHeadRequest,
    cancel: Option<&CancellationToken>,
) -> Result<CreateBranchOutcome, AppError> {
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    validate_branch_name_lexical(&request.branch_name)?;
    let branch_name = request.branch_name.clone();

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        request.expected_state_version,
        request.expected_index_version,
    );

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git branch cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe = probe_state_async(&ctx.worktree_root, &ctx.env_state).await?;
            state::validate_state_action(&probe, StateAction::CreateBranchAtHead)?;

            let head_oid = probe.head_oid.clone().ok_or_else(|| {
                AppError::invalid_input("Cannot create a branch at an unborn HEAD with no commits")
            })?;

            let runner = ProcessRunner::new(ctx.env_state.clone());

            // 调用原生 `git check-ref-format --branch <name>` 严格校验分支名合法性
            let check_args = [
                OsString::from("--no-optional-locks"),
                OsString::from("check-ref-format"),
                OsString::from("--branch"),
                OsString::from(&branch_name),
            ];
            let check_cmd = build_write_git_command(&runner, &ctx, &check_args, false);
            let check_out = runner
                .run_command(check_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
                .await?;
            if check_out.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "Branch name validation cancelled",
                    None,
                    None,
                ));
            }
            if !check_out.success {
                let detail = check_out.sanitized_stderr();
                let msg = if detail.trim().is_empty() {
                    format!("Invalid branch name '{branch_name}'")
                } else {
                    format!("Invalid branch name '{branch_name}': {}", detail.trim())
                };
                return Err(AppError::invalid_input(msg));
            }

            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            // 执行 `git branch -- <name> <head_oid>` 创建指向当前 HEAD OID 的分支且绝不切换 HEAD
            let branch_args = [
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("branch"),
                OsString::from("--"),
                OsString::from(&branch_name),
                OsString::from(&head_oid),
            ];
            let branch_cmd = build_write_git_command(&runner, &ctx, &branch_args, false);
            let branch_out = runner
                .run_command(branch_cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                .await?;

            if branch_out.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    "git branch cancelled",
                    None,
                    None,
                ));
            }
            if !branch_out.success {
                return Err(classify_git_write_error(
                    &branch_out,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    "git branch",
                ));
            }

            Ok(head_oid)
        })
        .await?;

    Ok(CreateBranchOutcome {
        branch_name: request.branch_name,
        target_oid: outcome.value,
        snapshot: outcome.snapshot,
    })
}

/// 在单仓串行写队列内推进或中止进行中的仓库操作（Merge / Rebase / CherryPick / Revert），Merge 绝不伪造 Skip
pub async fn execute_operation_exit(
    handle: &RepoHandle,
    request: OperationExitRequest,
    cancel: Option<&CancellationToken>,
) -> Result<RepoSnapshot, AppError> {
    if request.operation_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write operation_id must not be empty",
        ));
    }

    let action = request.action;
    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        request.expected_state_version,
        request.expected_index_version,
    );

    let outcome = handle
        .execute_write(write_req, cancel, move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "Repository operation exit cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let probe = probe_state_async(&ctx.worktree_root, &ctx.env_state).await?;
            state::validate_state_action(&probe, StateAction::Operation(action))?;

            let (subcommand, flag, non_interactive_editor) =
                map_operation_exit_command(probe.operation_kind, action)?;

            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            let mut args = vec![
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
            ];
            if non_interactive_editor {
                args.push(OsString::from("-c"));
                args.push(OsString::from("core.editor=true"));
            }
            args.push(OsString::from(subcommand));
            args.push(OsString::from(flag));

            let runner = ProcessRunner::new(ctx.env_state.clone());
            let cmd = build_write_git_command(&runner, &ctx, &args, non_interactive_editor);
            let output = runner
                .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                .await?;

            if output.cancelled {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id),
                    format!("git {subcommand} {flag} cancelled"),
                    None,
                    None,
                ));
            }
            if !output.success {
                // 检查多步 Rebase/CherryPick/Revert 在 --continue/--skip 后是否触发新冲突
                let post_conflict = if matches!(
                    action,
                    OperationExitAction::Continue | OperationExitAction::Skip
                ) {
                    probe_state_async(&ctx.worktree_root, &ctx.env_state)
                        .await
                        .is_ok_and(|p| p.conflict_count > 0)
                } else {
                    false
                };
                return Err(classify_operation_exit_error(
                    &output,
                    &ctx.git_dir,
                    &ctx.operation_id,
                    subcommand,
                    flag,
                    post_conflict,
                ));
            }

            Ok(())
        })
        .await?;

    Ok(outcome.snapshot)
}

fn verify_request_repo_id(handle: &RepoHandle, request_repo_id: &str) -> Result<(), AppError> {
    if request_repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Write request repo_id must not be empty",
        ));
    }
    if request_repo_id != handle.repo_id() {
        return Err(AppError::invalid_input(format!(
            "Write request repo_id '{request_repo_id}' does not match target repository handle '{}'",
            handle.repo_id()
        )));
    }
    Ok(())
}

async fn verify_write_context_identity_async(ctx: &WriteContext) -> Result<(), AppError> {
    let expected_worktree = ctx.worktree_root.clone();
    let expected_git_dir = ctx.git_dir.clone();
    let expected_common_dir = ctx.common_dir.clone();
    let expected_linked = ctx.is_linked_worktree;
    let expected_repo_id = ctx.repo_id.clone();
    let operation_id = ctx.operation_id.clone();
    let base_state = ctx.base_state_version;
    let base_index = ctx.base_index_version;

    tokio::task::spawn_blocking(move || {
        let actual = resolve_canonical_repo_paths(&expected_worktree).map_err(|err| {
            AppError::stale_state(
                format!(
                    "Repository identity drifted or became unavailable at '{}': {}",
                    expected_worktree.display(),
                    err.message
                ),
                Some(operation_id.clone()),
                Some(base_state),
                Some(base_index),
            )
        })?;

        if actual.worktree_root == expected_worktree
            && actual.git_dir == expected_git_dir
            && actual.common_dir == expected_common_dir
            && actual.is_linked_worktree == expected_linked
            && derive_repo_id(&actual.git_dir) == expected_repo_id
        {
            Ok(())
        } else {
            Err(AppError::stale_state(
                format!(
                    "Repository identity drifted before Git write for '{}': expected git_dir='{}', actual git_dir='{}'",
                    expected_repo_id,
                    expected_git_dir.display(),
                    actual.git_dir.display(),
                ),
                Some(operation_id),
                Some(base_state),
                Some(base_index),
            ))
        }
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining pre-command repository identity verification: {err}"
        ))
    })?
}

fn check_cancelled(
    cancel: Option<&CancellationToken>,
    operation_id: &str,
    message: &str,
) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            message,
            None,
            None,
        ));
    }
    Ok(())
}

fn ensure_no_external_index_lock(git_dir: &Path, operation_id: &str) -> Result<(), AppError> {
    let lock_path = git_dir.join("index.lock");
    if fs::symlink_metadata(&lock_path).is_ok() {
        let lock_str = sanitize_hook_diagnostic(&lock_path.to_string_lossy());
        let mut err = AppError::external_lock(
            format!("External Git index lock at '{lock_str}'; refusing to write or remove it"),
            Some(lock_str),
        );
        err.operation_id = Some(operation_id.to_string());
        return Err(err);
    }
    Ok(())
}

async fn probe_state_async(
    worktree_root: &Path,
    env_state: &EnvFixState,
) -> Result<RepoStateProbe, AppError> {
    let wt = worktree_root.to_path_buf();
    let env = env_state.clone();
    tokio::task::spawn_blocking(move || state::probe_repo_state_with_env(&wt, &env))
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining repository state probe: {err}"))
        })?
}

async fn compute_index_fingerprint_async(git_dir: &Path) -> Result<IndexFingerprint, AppError> {
    let gd = git_dir.to_path_buf();
    tokio::task::spawn_blocking(move || reader::compute_index_fingerprint(&gd))
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining index fingerprint calculation: {err}"
            ))
        })?
}

fn commit_precondition_matches(
    baseline: &CommitPrecondition,
    probe: &RepoStateProbe,
    index_fp: &IndexFingerprint,
) -> bool {
    baseline.head_kind == probe.head_kind
        && baseline.head_oid == probe.head_oid
        && baseline.operation_kind == probe.operation_kind
        && baseline.conflict_count == probe.conflict_count
        && baseline.index_fingerprint.content_equals(index_fp)
}

#[derive(Debug, Clone)]
struct ValidatedWritePath {
    raw_bytes: Vec<u8>,
    rel_path: PathBuf,
}

#[derive(Debug, Default)]
struct AuthoritativeIndexState {
    /// 精确 Index 路径 -> 是否存在非 gitlink（mode != 0o160000）的常规文件或符号链接条目
    exact_entries: HashMap<Vec<u8>, bool>,
    /// Index 中全部祖先目录前缀（不含尾部 `/`） -> 该前缀下所有唯一已追踪子项的原始字节路径
    dir_prefix_descendants: HashMap<Vec<u8>, Vec<Vec<u8>>>,
}

impl AuthoritativeIndexState {
    fn has_dir_prefix(&self, path: &[u8]) -> bool {
        self.dir_prefix_descendants.contains_key(path)
    }
}

#[derive(Debug, Clone)]
struct StageConflictContext {
    operation_id: String,
    base_state_version: u64,
    base_index_version: u64,
}

#[derive(Debug, Default)]
struct AuthoritativeHeadTreeState {
    exact_entries: HashSet<Vec<u8>>,
    dir_prefixes: HashSet<Vec<u8>>,
}

#[derive(Debug, Default)]
struct StagePathPlan {
    force_remove_paths: Vec<Vec<u8>>,
    add_paths: Vec<Vec<u8>>,
}

struct NulPathFileGuard {
    _dir: ExclusiveTempDir,
    file_path: PathBuf,
}

impl NulPathFileGuard {
    fn file_path(&self) -> &Path {
        &self.file_path
    }
}

fn insert_parent_dir_prefixes(raw_path: &[u8], prefixes: &mut HashSet<Vec<u8>>) {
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

async fn read_authoritative_index_state(
    runner: &ProcessRunner,
    ctx: &WriteContext,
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
    let cmd = build_write_git_command(runner, ctx, &args, false);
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

async fn read_authoritative_head_tree_state(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    head_oid: &str,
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
    let cmd = build_write_git_command(runner, ctx, &args, false);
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
async fn read_authoritative_staged_rename_pairs(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    head_oid: &str,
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
    let cmd = build_write_git_command(runner, ctx, &args, false);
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

fn is_safe_rename_pair_path(raw_bytes: &[u8]) -> bool {
    if raw_bytes.is_empty() || raw_bytes.contains(&0) {
        return false;
    }
    if raw_bytes[0] == b'/' || raw_bytes[0] == b'\\' {
        return false;
    }
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return false;
    }
    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." || seg.eq_ignore_ascii_case(b".git") {
            return false;
        }
    }
    for seg in raw_bytes.split(|&b| b == b'/' || b == b'\\') {
        if seg == b"." || seg == b".." || seg.eq_ignore_ascii_case(b".git") {
            return false;
        }
    }
    true
}

/// 合并实时权威 `git diff --cached` 与快照中的重命名对，仅保留配对删除/新增仍在 Index 中生效且路径安全的重命名对
fn collect_verified_staged_rename_pairs(
    live_pairs: Vec<(Vec<u8>, Vec<u8>)>,
    snapshot_hints: &[(String, String)],
    index_state: &AuthoritativeIndexState,
    head_state: &AuthoritativeHeadTreeState,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut seen: HashSet<(Vec<u8>, Vec<u8>)> = HashSet::new();
    let mut verified: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();

    let mut try_add = |old_path: Vec<u8>, new_path: Vec<u8>| {
        if old_path == new_path
            || !is_safe_rename_pair_path(&old_path)
            || !is_safe_rename_pair_path(&new_path)
        {
            return;
        }
        if index_state.has_dir_prefix(&old_path)
            || index_state.has_dir_prefix(&new_path)
            || head_state.dir_prefixes.contains(&old_path)
            || head_state.dir_prefixes.contains(&new_path)
        {
            return;
        }
        // 配对删除仍在 Index 中（old 存在于 HEAD 但不存在于 Index）且配对新增仍在 Index 中（new 存在于 Index）
        let old_deleted_in_index = !index_state.exact_entries.contains_key(&old_path)
            && head_state.exact_entries.contains(&old_path);
        let new_present_in_index = index_state.exact_entries.contains_key(&new_path);
        if old_deleted_in_index
            && new_present_in_index
            && seen.insert((old_path.clone(), new_path.clone()))
        {
            verified.push((old_path, new_path));
        }
    };

    for (old_path, new_path) in live_pairs {
        try_add(old_path, new_path);
    }
    for (old_encoded, new_encoded) in snapshot_hints {
        if let (Ok(old_bytes), Ok(new_bytes)) = (
            reader::decode_repo_path_bytes(old_encoded),
            reader::decode_repo_path_bytes(new_encoded),
        ) {
            try_add(old_bytes, new_bytes);
        }
    }

    verified
}

/// 当调用方仅传入重命名新路径（或旧路径）时自动补全成对 `[old_path, new_path]` 并去重保序，杜绝遗留孤立删除或新增
fn expand_unstage_paths_with_rename_pairs(
    raw_paths: Vec<Vec<u8>>,
    verified_pairs: &[(Vec<u8>, Vec<u8>)],
) -> Vec<Vec<u8>> {
    if verified_pairs.is_empty() {
        return raw_paths;
    }

    let cap = raw_paths.len().saturating_mul(2);
    let mut expanded = Vec::with_capacity(cap);
    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(cap);

    for path in raw_paths {
        let mut matched_any = false;
        for (old_path, new_path) in verified_pairs {
            if path == *new_path || path == *old_path {
                matched_any = true;
                if seen.insert(old_path.clone()) {
                    expanded.push(old_path.clone());
                }
                if seen.insert(new_path.clone()) {
                    expanded.push(new_path.clone());
                }
            }
        }
        if !matched_any && seen.insert(path.clone()) {
            expanded.push(path);
        }
    }

    expanded
}

async fn classify_stage_paths_async(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: AuthoritativeIndexState,
    head_state: Option<AuthoritativeHeadTreeState>,
    conflict_ctx: StageConflictContext,
) -> Result<StagePathPlan, AppError> {
    let wt = worktree_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        classify_stage_paths_sync(&wt, paths, &index_state, head_state.as_ref(), &conflict_ctx)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining authoritative stage path verification: {err}"
        ))
    })?
}

fn classify_stage_paths_sync(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: &AuthoritativeIndexState,
    head_state: Option<&AuthoritativeHeadTreeState>,
    conflict_ctx: &StageConflictContext,
) -> Result<StagePathPlan, AppError> {
    let mut plan = StagePathPlan::default();

    // 第一阶段：按工作区真实文件类型与 Index 精确条目完成路径分流（禁止递归暂存目录）
    for path in paths {
        let display = String::from_utf8_lossy(&path.raw_bytes);
        let full_path = worktree_root.join(&path.rel_path);

        match fs::symlink_metadata(&full_path) {
            Ok(meta) if meta.is_dir() => {
                // 工作区是真实目录（非符号链接）：
                // 若它同时是 Index 中已追踪子项的祖先目录，则直接拒绝目录递归；
                // 仅当它是 Index 中精确存在的常规/符号链接文件（已追踪文件被删除且被同名目录取代）时，
                // 走精确索引移除，绝不走会递归扫描目录的 `git add`
                if index_state.has_dir_prefix(&path.raw_bytes) {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory in the index; file-level staging does not allow recursive directory paths"
                    )));
                }
                if index_state
                    .exact_entries
                    .get(&path.raw_bytes)
                    .copied()
                    .unwrap_or(false)
                {
                    plan.force_remove_paths.push(path.raw_bytes);
                } else {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory; file-level staging does not allow recursive directory paths"
                    )));
                }
            }
            Ok(_) => {
                // 工作区为普通文件或符号链接（符号链接本身按单文件暂存，不跟随目标目录）；
                // 即使该路径在 Index 中是目录前缀，也交由第二阶段核查是否已显式选中全部子项
                plan.add_paths.push(path.raw_bytes);
            }
            Err(err)
                if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::NotADirectory =>
            {
                if index_state.has_dir_prefix(&path.raw_bytes) {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory in the index; file-level staging does not allow recursive directory paths"
                    )));
                }
                // 工作区不存在（或祖先目录已被同名文件替换）：仅允许对 Index 中精确存在的已追踪删除项走精确移除
                if index_state.exact_entries.contains_key(&path.raw_bytes) {
                    plan.force_remove_paths.push(path.raw_bytes);
                } else {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' does not exist in worktree or index"
                    )));
                }
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed inspecting worktree path '{display}': {err}"
                )));
            }
        }
    }

    // 第二阶段：双向文件-目录祖先冲突校验，阻止 `git add` 隐式连带删除未选中的 Index 条目
    let force_remove_set: HashSet<&[u8]> =
        plan.force_remove_paths.iter().map(Vec::as_slice).collect();

    for add_path in &plan.add_paths {
        let requested_display = String::from_utf8_lossy(add_path);
        let requested_encoded = reader::encode_repo_path_bytes(add_path);

        // 方向 A（祖先文件冲突）：请求暂存 `d/private.txt`，但祖先 `d` 仍是 Index 中的文件且未被本次请求显式移除
        for (idx, &b) in add_path.iter().enumerate() {
            if b != b'/' || idx == 0 {
                continue;
            }
            let ancestor = &add_path[..idx];
            if index_state.exact_entries.contains_key(ancestor)
                && !force_remove_set.contains(ancestor)
            {
                let anc_display = String::from_utf8_lossy(ancestor);
                let anc_encoded = reader::encode_repo_path_bytes(ancestor);
                let in_head = head_state.is_some_and(|h| h.exact_entries.contains(ancestor));
                let head_suffix = if in_head {
                    " (also tracked in HEAD)"
                } else {
                    ""
                };
                return Err(AppError::repo_conflict(
                    format!(
                        "Cannot stage '{requested_display}': ancestor path '{anc_display}' is a tracked file in the index{head_suffix} and was not selected; staging would implicitly remove '{anc_display}'"
                    ),
                    Some(conflict_ctx.operation_id.clone()),
                    Some(conflict_ctx.base_state_version),
                    Some(conflict_ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "file_directory_ancestor_conflict",
                    "direction": "ancestor_file_in_index",
                    "requestedPath": requested_encoded,
                    "conflictingPaths": [anc_encoded],
                    "totalConflictingCount": 1,
                    "inHead": in_head,
                })));
            }
        }

        // 方向 B（后代文件冲突）：请求暂存普通文件/符号链接 `d`，但 Index 中仍存在未选中的子项（如 `d/file.txt`）
        if let Some(descendants) = index_state.dir_prefix_descendants.get(add_path.as_slice()) {
            let mut unselected: Vec<&[u8]> = descendants
                .iter()
                .map(Vec::as_slice)
                .filter(|desc| !force_remove_set.contains(*desc))
                .collect();
            if !unselected.is_empty() {
                unselected.sort_unstable();
                let total_count = unselected.len();
                let any_in_head = head_state
                    .is_some_and(|h| unselected.iter().any(|d| h.exact_entries.contains(*d)));
                let preview_names: Vec<String> = unselected
                    .iter()
                    .take(5)
                    .map(|d| format!("'{}'", String::from_utf8_lossy(d)))
                    .collect();
                let preview_str = if total_count > 5 {
                    format!(
                        "{}, ... (+{} more)",
                        preview_names.join(", "),
                        total_count - 5
                    )
                } else {
                    preview_names.join(", ")
                };
                let encoded_conflicts: Vec<String> = unselected
                    .iter()
                    .copied()
                    .take(32)
                    .map(reader::encode_repo_path_bytes)
                    .collect();
                return Err(AppError::repo_conflict(
                    format!(
                        "Cannot stage file '{requested_display}': index contains unselected descendant file(s) {preview_str}; staging would implicitly remove them"
                    ),
                    Some(conflict_ctx.operation_id.clone()),
                    Some(conflict_ctx.base_state_version),
                    Some(conflict_ctx.base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "file_directory_ancestor_conflict",
                    "direction": "descendant_files_in_index",
                    "requestedPath": requested_encoded,
                    "conflictingPaths": encoded_conflicts,
                    "totalConflictingCount": total_count,
                    "inHead": any_in_head,
                })));
            }
        }
    }

    Ok(plan)
}

async fn validate_unstage_paths_async(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: AuthoritativeIndexState,
    head_state: Option<AuthoritativeHeadTreeState>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let wt = worktree_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        validate_unstage_paths_sync(&wt, paths, &index_state, head_state.as_ref())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining authoritative unstage path verification: {err}"
        ))
    })?
}

fn validate_unstage_paths_sync(
    worktree_root: &Path,
    paths: Vec<ValidatedWritePath>,
    index_state: &AuthoritativeIndexState,
    head_state: Option<&AuthoritativeHeadTreeState>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let mut raw_paths = Vec::with_capacity(paths.len());

    for path in paths {
        let display = String::from_utf8_lossy(&path.raw_bytes);

        if index_state.has_dir_prefix(&path.raw_bytes) {
            return Err(AppError::invalid_input(format!(
                "Repository path '{display}' is a directory in the index; file-level unstaging does not allow recursive directory paths"
            )));
        }
        if head_state.is_some_and(|h| h.dir_prefixes.contains(&path.raw_bytes)) {
            return Err(AppError::invalid_input(format!(
                "Repository path '{display}' is a directory in HEAD; file-level unstaging does not allow recursive directory paths"
            )));
        }

        let in_index = index_state.exact_entries.contains_key(&path.raw_bytes);
        let in_head = head_state.is_some_and(|h| h.exact_entries.contains(&path.raw_bytes));
        if !in_index && !in_head {
            let full_path = worktree_root.join(&path.rel_path);
            if let Ok(meta) = fs::symlink_metadata(&full_path) {
                if meta.is_dir() {
                    return Err(AppError::invalid_input(format!(
                        "Repository path '{display}' is a directory; file-level unstaging does not allow directory paths"
                    )));
                }
            }
        }

        raw_paths.push(path.raw_bytes);
    }

    Ok(raw_paths)
}

async fn write_nul_paths_temp_file_async(
    prefix: &'static str,
    paths: Vec<Vec<u8>>,
) -> Result<NulPathFileGuard, AppError> {
    tokio::task::spawn_blocking(move || -> Result<NulPathFileGuard, AppError> {
        let dir = ExclusiveTempDir::new(prefix).map_err(|err| {
            AppError::io_error(format!(
                "Failed creating temporary pathspec directory: {err}"
            ))
        })?;
        let file_path = dir.path().join("paths.nul");
        let total_len: usize = paths.iter().map(|p| p.len().saturating_add(1)).sum();
        let mut payload = Vec::with_capacity(total_len);
        for p in paths {
            payload.extend_from_slice(&p);
            payload.push(0);
        }
        fs::write(&file_path, &payload).map_err(|err| {
            AppError::io_error(format!("Failed writing temporary pathspec file: {err}"))
        })?;
        Ok(NulPathFileGuard {
            _dir: dir,
            file_path,
        })
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining temporary pathspec file setup: {err}"
        ))
    })?
}

async fn run_update_index_force_remove(
    ctx: &WriteContext,
    paths: Vec<Vec<u8>>,
    op_label: &str,
) -> Result<(), AppError> {
    let nul_guard = write_nul_paths_temp_file_async("turret-update-index", paths).await?;
    let open_path = nul_guard.file_path().to_path_buf();
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&open_path))
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining temporary stdin file open: {err}"))
        })?
        .map_err(|err| {
            AppError::io_error(format!(
                "Failed opening temporary update-index stdin: {err}"
            ))
        })?;

    let runner = ProcessRunner::new(ctx.env_state.clone());
    let args = [
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("update-index"),
        OsString::from("--force-remove"),
        OsString::from("-z"),
        OsString::from("--stdin"),
    ];
    let cmd = build_write_git_command(&runner, ctx, &args, false);
    let output = run_command_with_stdin_file(
        &ctx.env_state,
        cmd,
        stdin_file,
        ctx.cancel.as_ref(),
        Some(WRITE_GIT_TIMEOUT),
    )
    .await?;
    drop(nul_guard);

    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("{op_label} cancelled"),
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

    Ok(())
}

/// 批量校验并解码仓内相对路径列表（非空、去重、防穿越、拒 `.git` 元数据路径与 NUL 字节）
async fn validate_write_repo_paths_async(
    canonical_worktree_root: &Path,
    paths: &[String],
) -> Result<Vec<ValidatedWritePath>, AppError> {
    if paths.is_empty() {
        return Err(AppError::invalid_input(
            "Repository paths list must not be empty",
        ));
    }

    let wt = canonical_worktree_root.to_path_buf();
    let owned_paths = paths.to_vec();
    tokio::task::spawn_blocking(move || validate_write_repo_paths_sync(&wt, &owned_paths))
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining write path validation task: {err}"))
        })?
}

fn validate_write_repo_paths_sync(
    canonical_worktree_root: &Path,
    paths: &[String],
) -> Result<Vec<ValidatedWritePath>, AppError> {
    if paths.is_empty() {
        return Err(AppError::invalid_input(
            "Repository paths list must not be empty",
        ));
    }

    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(paths.len());
    let mut validated: Vec<ValidatedWritePath> = Vec::with_capacity(paths.len());

    for encoded in paths {
        let item = validate_single_write_path(canonical_worktree_root, encoded)?;
        if seen.insert(item.raw_bytes.clone()) {
            validated.push(item);
        }
    }

    Ok(validated)
}

/// 校验单个写操作相对路径：解码 `gitraw:` / UTF-8 原始字节，拒绝绝对路径、`..` 穿越、`.git` 段、NUL 与符号链接目录穿越
fn validate_single_write_path(
    canonical_worktree_root: &Path,
    encoded_repo_path: &str,
) -> Result<ValidatedWritePath, AppError> {
    if encoded_repo_path.is_empty() {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    let raw_bytes = reader::decode_repo_path_bytes(encoded_repo_path)?;
    if raw_bytes.is_empty() {
        return Err(AppError::invalid_input(
            "Decoded repository path cannot be empty",
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "Repository path cannot contain NUL bytes",
        ));
    }
    if raw_bytes[0] == b'/' || raw_bytes[0] == b'\\' {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return Err(AppError::invalid_input(
            "Repository path cannot contain a drive letter prefix",
        ));
    }

    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(AppError::invalid_input(
                "Repository path contains invalid or parent-traversal segment",
            ));
        }
        if seg.eq_ignore_ascii_case(b".git") {
            return Err(AppError::invalid_input(
                "Repository path cannot target .git metadata directory",
            ));
        }
    }

    // 跨平台防御 `\` 分隔符形式的 `..` 穿越与 `.git` 段访问（同时保留 POSIX 正常文件名中的字面反斜杠如 `a\b`）
    for seg in raw_bytes.split(|&b| b == b'/' || b == b'\\') {
        if seg == b"." || seg == b".." {
            return Err(AppError::invalid_input(
                "Repository path cannot contain parent-directory traversal segment",
            ));
        }
        if seg.eq_ignore_ascii_case(b".git") {
            return Err(AppError::invalid_input(
                "Repository path cannot target .git metadata directory",
            ));
        }
    }

    let rel_path = platform::path_buf_from_raw_bytes(&raw_bytes).map_err(|err| {
        AppError::invalid_input(format!("Invalid repository path encoding: {err}"))
    })?;
    if rel_path.is_absolute() {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }

    let mut comp_count = 0usize;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                    return Err(AppError::invalid_input(
                        "Repository path cannot target .git metadata directory",
                    ));
                }
                comp_count += 1;
            }
            Component::ParentDir
            | Component::CurDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(AppError::invalid_input(
                    "Repository path must contain only normal relative path segments",
                ));
            }
        }
    }
    if comp_count == 0 {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    ensure_no_symlink_parent_traversal(canonical_worktree_root, &rel_path)?;

    Ok(ValidatedWritePath {
        raw_bytes,
        rel_path,
    })
}

fn ensure_no_symlink_parent_traversal(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<(), AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.len() <= 1 {
        return Ok(());
    }

    let mut cursor = canonical_worktree_root.to_path_buf();
    for seg in &components[..components.len() - 1] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AppError::invalid_input(
                        "Repository path traverses a symbolic link directory",
                    ));
                }
                if meta.is_dir() {
                    if let Ok(canon_dir) = fs::canonicalize(&cursor) {
                        if !canon_dir.starts_with(canonical_worktree_root) {
                            return Err(AppError::invalid_input(
                                "Repository path escapes worktree root",
                            ));
                        }
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => break,
            Err(_) => break,
        }
    }
    Ok(())
}

fn build_commit_message(subject: &str, body: &str) -> String {
    let norm_subject = subject.replace("\r\n", "\n");
    let clean_subject = norm_subject.trim_end_matches(['\r', '\n']);
    if body.trim().is_empty() {
        format!("{clean_subject}\n")
    } else {
        let norm_body = body.replace("\r\n", "\n");
        let clean_body = norm_body.trim_end_matches(['\r', '\n']);
        format!("{clean_subject}\n\n{clean_body}\n")
    }
}

fn validate_commit_state(probe: &RepoStateProbe, amend: bool) -> Result<(), AppError> {
    if amend {
        if probe.head_kind == HeadKind::Unborn || probe.head_oid.is_none() {
            return Err(AppError::invalid_input(
                "Cannot amend commit on an unborn HEAD with no existing commits",
            ));
        }
        if probe.conflict_count > 0 {
            return state::validate_state_action(probe, StateAction::Commit);
        }
        if probe.operation_kind == RepoOperationKind::Merging {
            return Err(AppError::invalid_input(
                "Cannot amend commit while a merge is in progress",
            ));
        }
        // 允许在无冲突、非 Unborn、非 Merge 时执行仅修改提交消息的 --amend
        return Ok(());
    }

    state::validate_state_action(probe, StateAction::Commit)
}

fn validate_branch_name_lexical(branch_name: &str) -> Result<(), AppError> {
    if branch_name.trim().is_empty() {
        return Err(AppError::invalid_input("Branch name must not be empty"));
    }
    if branch_name.contains('\0') {
        return Err(AppError::invalid_input(
            "Branch name cannot contain NUL bytes",
        ));
    }
    if branch_name.starts_with('-') {
        return Err(AppError::invalid_input("Branch name cannot start with '-'"));
    }
    if branch_name == "HEAD" || branch_name == "@" {
        return Err(AppError::invalid_input(format!(
            "Branch name '{branch_name}' is reserved by Git"
        )));
    }
    if branch_name.contains("@{") {
        return Err(AppError::invalid_input(
            "Branch name cannot contain '@{' sequence",
        ));
    }
    Ok(())
}

fn map_operation_exit_command(
    operation_kind: RepoOperationKind,
    action: OperationExitAction,
) -> Result<(&'static str, &'static str, bool), AppError> {
    match (operation_kind, action) {
        (RepoOperationKind::Merging, OperationExitAction::Continue) => {
            Ok(("merge", "--continue", true))
        }
        (RepoOperationKind::Merging, OperationExitAction::Abort) => Ok(("merge", "--abort", false)),
        (RepoOperationKind::Merging, OperationExitAction::Skip) => Err(AppError::invalid_input(
            "Merge operations do not support skip; resolve conflicts or abort",
        )),
        (RepoOperationKind::Rebasing, OperationExitAction::Continue) => {
            Ok(("rebase", "--continue", true))
        }
        (RepoOperationKind::Rebasing, OperationExitAction::Skip) => Ok(("rebase", "--skip", true)),
        (RepoOperationKind::Rebasing, OperationExitAction::Abort) => {
            Ok(("rebase", "--abort", false))
        }
        (RepoOperationKind::CherryPicking, OperationExitAction::Continue) => {
            Ok(("cherry-pick", "--continue", true))
        }
        (RepoOperationKind::CherryPicking, OperationExitAction::Skip) => {
            Ok(("cherry-pick", "--skip", true))
        }
        (RepoOperationKind::CherryPicking, OperationExitAction::Abort) => {
            Ok(("cherry-pick", "--abort", false))
        }
        (RepoOperationKind::Reverting, OperationExitAction::Continue) => {
            Ok(("revert", "--continue", true))
        }
        (RepoOperationKind::Reverting, OperationExitAction::Skip) => Ok(("revert", "--skip", true)),
        (RepoOperationKind::Reverting, OperationExitAction::Abort) => {
            Ok(("revert", "--abort", false))
        }
        (RepoOperationKind::None, _) => Err(AppError::invalid_input(
            "No repository operation (merge/rebase/cherry-pick/revert) is active",
        )),
    }
}

/// 为 Git CLI 环境变量或参数准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
fn path_for_git_env(path: &Path) -> OsString {
    if platform::current_platform() == PlatformTarget::Windows {
        if let Some(text) = path.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                return OsString::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = text.strip_prefix(r"\\?\") {
                let bytes = rest.as_bytes();
                if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    return OsString::from(rest);
                }
            }
        }
    }
    path.as_os_str().to_os_string()
}

/// 构造绑定已验证仓库规范身份（`GIT_DIR`、`GIT_WORK_TREE` 与适用时的 `GIT_COMMON_DIR`）的写引擎 Git 命令
fn build_write_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
) -> std::process::Command {
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    }
    if non_interactive_editor {
        cmd.env("GIT_EDITOR", "true");
        cmd.env("EDITOR", "true");
    }
    cmd
}

/// 提交失败时可验证的 Hook 失败证据（优先基于 Git trace2 事件，绝不凭 Hook 文件存在误判普通 Git 错误）
#[derive(Debug, Clone, PartialEq, Eq)]
enum HookFailureEvidence {
    /// 通过 Git trace2 事件直接观测到指定提交 Hook 进程非零退出
    VerifiedTrace2 {
        hook_name: Option<String>,
        exit_code: Option<i32>,
    },
    /// Git trace2 已完整记录本次执行，未观测到任何提交 Hook 进程失败
    Trace2NoHookFailure,
    /// trace2 不可用（例如老版本 Git 或追踪文件缺失），仅凭明确诊断证据分类
    Unavailable,
}

fn extract_path_basename(raw: &str) -> &str {
    raw.rsplit(['/', '\\']).next().unwrap_or(raw)
}

fn is_shell_program_basename(base: &str) -> bool {
    matches!(
        base.to_ascii_lowercase().as_str(),
        "sh" | "sh.exe" | "bash" | "bash.exe" | "dash" | "zsh" | "cmd" | "cmd.exe"
    )
}

fn recognize_commit_blocking_hook_name(base: &str) -> Option<&'static str> {
    match base {
        "pre-commit" => Some("pre-commit"),
        "prepare-commit-msg" => Some("prepare-commit-msg"),
        "commit-msg" => Some("commit-msg"),
        _ => None,
    }
}

fn is_non_blocking_post_hook(base: &str) -> bool {
    matches!(base, "post-commit" | "post-rewrite" | "post-index-change")
}

/// 判定 trace2 的 `child_start` 事件是否属于 `git commit` 的阻塞型 Hook 子进程
fn classify_trace2_commit_hook(child_class: Option<&str>, argv: &[&str]) -> Option<Option<String>> {
    if child_class == Some("hook") {
        let mut matched_name: Option<String> = None;
        for arg in argv {
            let base = extract_path_basename(arg);
            if is_non_blocking_post_hook(base) {
                return None;
            }
            if let Some(name) = recognize_commit_blocking_hook_name(base) {
                matched_name = Some(name.to_string());
                break;
            }
        }
        return Some(matched_name);
    }

    // 兼容较老 Git 版本（无 `child_class == "hook"`）：仅严格核对首参或 shell 次参的精确 Hook 基名
    let first = argv.first().copied()?;
    let first_base = extract_path_basename(first);
    if let Some(name) = recognize_commit_blocking_hook_name(first_base) {
        return Some(Some(name.to_string()));
    }
    if is_shell_program_basename(first_base) {
        if let Some(second) = argv.get(1).copied() {
            let second_base = extract_path_basename(second);
            if let Some(name) = recognize_commit_blocking_hook_name(second_base) {
                return Some(Some(name.to_string()));
            }
        }
    }
    None
}

fn parse_trace2_hook_failure_evidence(raw: &[u8]) -> HookFailureEvidence {
    let mut root_sid: Option<String> = None;
    let mut saw_any_root_event = false;
    let mut hook_children: HashMap<i64, Option<String>> = HashMap::new();
    let mut failed_hook: Option<(Option<String>, Option<i32>)> = None;

    for line in raw.split(|&b| b == b'\n') {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(event) = val.get("event").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(sid) = val.get("sid").and_then(serde_json::Value::as_str) else {
            continue;
        };

        // 顶层 `git commit` 的 trace2 sid 不含 `/`（嵌套子进程如 Hook 内部调用的 `git add` 会带 `/`）
        if root_sid.is_none() && !sid.contains('/') {
            root_sid = Some(sid.to_string());
        }
        if root_sid.as_deref() != Some(sid) {
            continue;
        }
        saw_any_root_event = true;

        match event {
            "child_start" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                let child_class = val.get("child_class").and_then(serde_json::Value::as_str);
                let argv: Vec<&str> = val
                    .get("argv")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(hook_name) = classify_trace2_commit_hook(child_class, &argv) {
                    hook_children.insert(child_id, hook_name);
                }
            }
            "child_exit" => {
                let Some(child_id) = val.get("child_id").and_then(serde_json::Value::as_i64) else {
                    continue;
                };
                if let Some(hook_name) = hook_children.get(&child_id) {
                    let code_i64 = val.get("code").and_then(serde_json::Value::as_i64);
                    if code_i64 != Some(0) {
                        failed_hook = Some((
                            hook_name.clone(),
                            code_i64.and_then(|c| i32::try_from(c).ok()),
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    if let Some((hook_name, exit_code)) = failed_hook {
        HookFailureEvidence::VerifiedTrace2 {
            hook_name,
            exit_code,
        }
    } else if saw_any_root_event {
        HookFailureEvidence::Trace2NoHookFailure
    } else {
        HookFailureEvidence::Unavailable
    }
}

async fn read_trace2_hook_failure_evidence_async(trace2_path: &Path) -> HookFailureEvidence {
    let path = trace2_path.to_path_buf();
    tokio::task::spawn_blocking(move || match fs::read(&path) {
        Ok(raw) => parse_trace2_hook_failure_evidence(&raw),
        Err(_) => HookFailureEvidence::Unavailable,
    })
    .await
    .unwrap_or(HookFailureEvidence::Unavailable)
}

fn parse_commit_object_parents(raw: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(raw);
    let mut parents = Vec::new();
    for line in text.lines() {
        let clean = line.strip_suffix('\r').unwrap_or(line);
        if clean.is_empty() {
            break;
        }
        if let Some(oid) = clean.strip_prefix("parent ") {
            let trimmed = oid.trim();
            if !trimmed.is_empty() {
                parents.push(trimmed.to_ascii_lowercase());
            }
        }
    }
    parents
}

async fn read_commit_object_parents(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    commit_oid: &str,
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--no-replace-objects"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("cat-file"),
        OsString::from("commit"),
        OsString::from(commit_oid),
    ];
    let cmd = build_write_git_command(runner, ctx, &args, false);
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if !output.success {
        return Err(output.to_git_error("git cat-file commit", Some(ctx.operation_id.clone())));
    }
    Ok(parse_commit_object_parents(&output.stdout))
}

async fn resolve_commit_oid_verified(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    rev: &str,
) -> Result<Option<String>, AppError> {
    let spec = format!("{rev}^{{commit}}");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--no-replace-objects"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from(spec),
    ];
    let cmd = build_write_git_command(runner, ctx, &args, false);
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if !output.success {
        return Ok(None);
    }
    let text = output.stdout_lossy();
    let trimmed = text.trim();
    if matches!(trimmed.len(), 40 | 64) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(trimmed.to_ascii_lowercase()))
    } else {
        Ok(None)
    }
}

/// 从 `git commit` 标准输出逆序提取提交摘要行 `[<branch> <short_oid>]` 中的短 OID 候选列表
fn extract_commit_summary_oid_candidates(stdout: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    for line in stdout.lines().rev() {
        let trimmed = line.trim_end_matches('\r');
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        for (close_idx, _) in rest.match_indices(']') {
            let inside = &rest[..close_idx];
            if let Some(last_tok) = inside.split_ascii_whitespace().last() {
                if (4..=64).contains(&last_tok.len())
                    && last_tok.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    let lower = last_tok.to_ascii_lowercase();
                    if !candidates.contains(&lower) {
                        candidates.push(lower);
                    }
                }
            }
        }
    }
    candidates
}

fn matches_expected_commit_parents(
    actual_parents: &[String],
    pre_head_oid: Option<&str>,
    pre_head_parents: &[String],
    amend: bool,
) -> bool {
    if amend {
        actual_parents == pre_head_parents
    } else {
        match pre_head_oid {
            Some(prev) => actual_parents.first().map(String::as_str) == Some(prev),
            None => actual_parents.is_empty(),
        }
    }
}

async fn resolve_created_commit_oid(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_stdout: &str,
    pre_head_oid: Option<&str>,
    pre_head_parents: &[String],
    amend: bool,
) -> Result<(Option<String>, Option<String>), AppError> {
    // 1. 优先解析 `git commit` 摘要行输出的新建提交短 OID（即使 post-commit Hook 随后移动了 HEAD，
    //    `print_commit_summary` 输出的仍是本次实际创建的提交对象 OID），并用父提交链二次校验
    for short_oid in extract_commit_summary_oid_candidates(raw_stdout) {
        if let Some(full_oid) = resolve_commit_oid_verified(runner, ctx, &short_oid).await? {
            if let Ok(parents) = read_commit_object_parents(runner, ctx, &full_oid).await {
                if matches_expected_commit_parents(&parents, pre_head_oid, pre_head_parents, amend)
                {
                    return Ok((Some(full_oid), None));
                }
            }
        }
    }

    // 2. 若摘要行未能解析，则检查命令结束瞬间的 HEAD 是否匹配预期父提交链，并在重扫后复核无漂移
    if let Some(head_oid) = resolve_commit_oid_verified(runner, ctx, "HEAD").await? {
        let progressed = amend || pre_head_oid != Some(head_oid.as_str());
        if progressed {
            if let Ok(parents) = read_commit_object_parents(runner, ctx, &head_oid).await {
                if matches_expected_commit_parents(&parents, pre_head_oid, pre_head_parents, amend)
                {
                    return Ok((None, Some(head_oid)));
                }
            }
        }
    }

    Ok((None, None))
}

fn format_hook_stream_incomplete_note(
    forward_timed_out: bool,
    dropped_lines: usize,
) -> Option<String> {
    match (forward_timed_out, dropped_lines > 0) {
        (true, true) => Some(format!(
            "[turret] hook output streaming incomplete: callback drain timed out and {dropped_lines} queued lines were dropped"
        )),
        (true, false) => Some(
            "[turret] hook output streaming incomplete: callback drain timed out and was terminated"
                .to_string(),
        ),
        (false, true) => Some(format!(
            "[turret] hook output streaming incomplete: {dropped_lines} queued lines were dropped due to bounded queue capacity"
        )),
        (false, false) => None,
    }
}

/// 统一对提交 Hook 实时输出与成功/失败诊断文本执行凭据脱敏（复用 `crate::ipc::sanitize_diagnostic`）
fn sanitize_hook_diagnostic(raw: &str) -> String {
    sanitize_diagnostic(raw)
}

/// 统一组装并脱敏提交 Hook / 冲突诊断文本（优先 stderr，stderr 为空时回退 stdout，绝不绕过脱敏）
fn assemble_sanitized_hook_failure_detail(raw_stderr: &str, raw_stdout: &str) -> Option<String> {
    let clean_stderr = sanitize_hook_diagnostic(raw_stderr);
    let trimmed_stderr = clean_stderr.trim();
    if !trimmed_stderr.is_empty() {
        return Some(trimmed_stderr.to_string());
    }
    let clean_stdout = sanitize_hook_diagnostic(raw_stdout);
    let trimmed_stdout = clean_stdout.trim();
    if !trimmed_stdout.is_empty() {
        return Some(trimmed_stdout.to_string());
    }
    None
}

fn append_stream_incomplete_note_to_error(err: &mut AppError, note: &str) {
    let clean_note = sanitize_hook_diagnostic(note);
    match &mut err.details {
        Some(serde_json::Value::Object(map)) => {
            map.insert(
                "hookStreamIncomplete".to_string(),
                serde_json::Value::Bool(true),
            );
            map.insert(
                "hookStreamNote".to_string(),
                serde_json::Value::String(clean_note),
            );
        }
        _ => {
            err.details = Some(serde_json::json!({
                "hookStreamIncomplete": true,
                "hookStreamNote": clean_note,
            }));
        }
    }
}

fn detect_external_lock_from_stderr(stderr: &str, git_dir: &Path) -> Option<Option<String>> {
    let lower = stderr.to_ascii_lowercase();
    let is_lock = lower.contains("another git process seems to be running")
        || (lower.contains("unable to create")
            && lower.contains(".lock")
            && (lower.contains("file exists") || lower.contains("already exists")))
        || (lower.contains("could not lock") && lower.contains(".lock"))
        || (lower.contains("index.lock")
            && (lower.contains("file exists")
                || lower.contains("unable to create")
                || lower.contains("cannot lock")));

    if !is_lock {
        return None;
    }

    if let Some(quoted_lock) = extract_quoted_lock_path(stderr) {
        return Some(Some(quoted_lock));
    }
    if lower.contains("index.lock") {
        return Some(Some(sanitize_hook_diagnostic(
            &git_dir.join("index.lock").to_string_lossy(),
        )));
    }
    Some(None)
}

fn extract_quoted_lock_path(stderr: &str) -> Option<String> {
    for quote in ['\'', '"'] {
        let mut rest = stderr;
        while let Some(start) = rest.find(quote) {
            let after_start = &rest[start + 1..];
            let Some(end) = after_start.find(quote) else {
                break;
            };
            let candidate = &after_start[..end];
            if candidate.to_ascii_lowercase().ends_with(".lock") {
                return Some(sanitize_hook_diagnostic(candidate));
            }
            rest = &after_start[end + 1..];
        }
    }
    None
}

fn is_conflict_diagnostic(lower_text: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "unmerged files",
        "committing is not possible because you have unmerged",
        "unresolved conflict",
        "resolve all conflicts manually",
        "fix conflicts and then run",
        "conflict (content)",
        "conflict (add/add)",
        "conflict (modify/delete)",
        "conflict (rename/",
        "could not apply",
        "after resolving the conflicts",
    ];
    PATTERNS.iter().any(|p| lower_text.contains(p))
}

fn is_non_hook_commit_failure(lower_stderr: &str, lower_stdout: &str) -> bool {
    const STDERR_PATTERNS: &[&str] = &[
        "author identity unknown",
        "committer identity unknown",
        "please tell me who you are",
        "unable to auto-detect email address",
        "unable to auto-detect name",
        "empty ident name",
        "gpg failed to sign",
        "failed to sign the data",
        "failed to write commit object",
        "cannot run gpg",
        "no secret key",
        "secret key not available",
        "error: load key",
        "ssh-keygen",
        "you are in the middle of a merge -- cannot amend",
        "you have nothing to amend",
        "aborting commit due to empty commit message",
        "cannot do a partial commit during a merge",
        "fatal: could not read",
        "fatal: cannot lock ref",
    ];
    const COMBINED_PATTERNS: &[&str] = &[
        "nothing to commit",
        "nothing added to commit",
        "no changes added to commit",
    ];

    STDERR_PATTERNS.iter().any(|p| lower_stderr.contains(p))
        || COMBINED_PATTERNS
            .iter()
            .any(|p| lower_stderr.contains(p) || lower_stdout.contains(p))
}

fn classify_git_write_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    context: &str,
) -> AppError {
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{context}: operation cancelled"),
            None,
            None,
        );
    }
    if !output.timed_out {
        let raw_stderr = output.stderr_lossy();
        if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, git_dir) {
            let detail = sanitize_hook_diagnostic(raw_stderr.trim());
            let msg = if detail.is_empty() {
                format!("{context}: blocked by external Git lock")
            } else {
                format!("{context}: {detail}")
            };
            let mut err = AppError::external_lock(msg, lock_path);
            err.operation_id = Some(operation_id.to_string());
            return err;
        }
    }
    output.to_git_error(context, Some(operation_id.to_string()))
}

fn classify_commit_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    hook_evidence: &HookFailureEvidence,
) -> AppError {
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            "git commit cancelled",
            None,
            None,
        );
    }
    if output.timed_out {
        return output.to_git_error("git commit", Some(operation_id.to_string()));
    }

    let raw_stderr = output.stderr_lossy();
    let raw_stdout = output.stdout_lossy();

    if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, git_dir) {
        let detail = sanitize_hook_diagnostic(raw_stderr.trim());
        let msg = if detail.is_empty() {
            "External Git lock prevented commit".to_string()
        } else {
            format!("External Git lock prevented commit: {detail}")
        };
        let mut err = AppError::external_lock(msg, lock_path);
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    let lower_stderr = raw_stderr.to_ascii_lowercase();
    let lower_stdout = raw_stdout.to_ascii_lowercase();

    if is_conflict_diagnostic(&lower_stderr) || is_conflict_diagnostic(&lower_stdout) {
        let msg = match assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout) {
            Some(detail) => format!("Cannot commit due to unresolved conflicts: {detail}"),
            None => "Cannot commit while unresolved conflicts exist".to_string(),
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None);
    }

    match hook_evidence {
        HookFailureEvidence::VerifiedTrace2 {
            hook_name,
            exit_code,
        } => {
            let detail_text = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
            let hook_label = hook_name.as_deref().unwrap_or("commit");
            let effective_code = (*exit_code).or(output.status_code);
            let message = match &detail_text {
                Some(detail) => {
                    sanitize_hook_diagnostic(&format!("Git {hook_label} hook failed: {detail}"))
                }
                None => format!("Git {hook_label} hook failed with exit code {effective_code:?}"),
            };
            return AppError::hook_failed(
                message,
                effective_code,
                detail_text,
                Some(operation_id.to_string()),
                None,
                None,
            );
        }
        HookFailureEvidence::Trace2NoHookFailure => {
            // trace2 证实没有任何提交 Hook 进程失败：即使存在可执行 Hook，未知/本地化 Git 错误一律保留 GitCliFailed
            return output.to_git_error("git commit failed", Some(operation_id.to_string()));
        }
        HookFailureEvidence::Unavailable => {}
    }

    if is_non_hook_commit_failure(&lower_stderr, &lower_stdout) {
        return output.to_git_error("git commit failed", Some(operation_id.to_string()));
    }

    let explicit_hook_evidence = lower_stderr.contains("pre-commit hook")
        || lower_stderr.contains("commit-msg hook")
        || lower_stderr.contains("prepare-commit-msg hook")
        || lower_stderr.contains("hook declined")
        || lower_stderr.contains("hook failed");

    if explicit_hook_evidence {
        let detail_text = assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout);
        let message = match &detail_text {
            Some(detail) => sanitize_hook_diagnostic(&format!("Git commit hook failed: {detail}")),
            None => format!(
                "Git commit hook failed with exit code {:?}",
                output.status_code
            ),
        };
        return AppError::hook_failed(
            message,
            output.status_code,
            detail_text,
            Some(operation_id.to_string()),
            None,
            None,
        );
    }

    output.to_git_error("git commit failed", Some(operation_id.to_string()))
}

fn classify_operation_exit_error(
    output: &CommandOutput,
    git_dir: &Path,
    operation_id: &str,
    subcommand: &str,
    flag: &str,
    post_conflict: bool,
) -> AppError {
    let context = format!("git {subcommand} {flag}");
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("{context}: operation cancelled"),
            None,
            None,
        );
    }
    if output.timed_out {
        return output.to_git_error(&context, Some(operation_id.to_string()));
    }

    let raw_stderr = output.stderr_lossy();
    let raw_stdout = output.stdout_lossy();

    if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, git_dir) {
        let detail = sanitize_hook_diagnostic(raw_stderr.trim());
        let msg = if detail.is_empty() {
            format!("{context}: blocked by external Git lock")
        } else {
            format!("{context}: {detail}")
        };
        let mut err = AppError::external_lock(msg, lock_path);
        err.operation_id = Some(operation_id.to_string());
        return err;
    }

    let lower_stderr = raw_stderr.to_ascii_lowercase();
    let lower_stdout = raw_stdout.to_ascii_lowercase();
    if post_conflict
        || is_conflict_diagnostic(&lower_stderr)
        || is_conflict_diagnostic(&lower_stdout)
    {
        let msg = match assemble_sanitized_hook_failure_detail(&raw_stderr, &raw_stdout) {
            Some(detail) => format!("{context}: {detail}"),
            None => format!("{context}: unresolved conflicts remain"),
        };
        return AppError::repo_conflict(msg, Some(operation_id.to_string()), None, None);
    }

    output.to_git_error(&context, Some(operation_id.to_string()))
}

struct WriteProcessTreeGuard {
    tree: Option<platform::ProcessTreeHandle>,
    stdout_abort: Option<tokio::task::AbortHandle>,
    stderr_abort: Option<tokio::task::AbortHandle>,
    extract_abort: Option<tokio::task::AbortHandle>,
    forward_abort: Option<tokio::task::AbortHandle>,
    sink_closed: Option<Arc<AtomicBool>>,
    completed_cleanly: bool,
}

impl Drop for WriteProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(closed) = self.sink_closed.take() {
            closed.store(true, Ordering::SeqCst);
        }
        if self.completed_cleanly {
            return;
        }
        if let Some(handle) = self.extract_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.forward_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.stdout_abort.take() {
            handle.abort();
        }
        if let Some(handle) = self.stderr_abort.take() {
            handle.abort();
        }
        if let Some(mut tree) = self.tree.take() {
            tree.drop_kill_sync();
        }
    }
}

struct StreamDrainOutcome {
    timed_out: bool,
}

struct LineSinkCommandOutcome {
    output: CommandOutput,
    forward_timed_out: bool,
    dropped_lines: usize,
}

fn take_sink_bytes(sink: &Arc<StdMutex<Vec<u8>>>) -> Vec<u8> {
    let mut guard = sink
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *guard)
}

fn read_async_stream_into<R: AsyncRead + Unpin>(
    mut reader: R,
    sink: Arc<StdMutex<Vec<u8>>>,
    eof_flag: Arc<AtomicBool>,
    failed_flag: Arc<AtomicBool>,
) -> impl Future<Output = std::io::Result<()>> {
    struct StreamAbortGuard {
        failed_flag: Arc<AtomicBool>,
        saw_eof: bool,
    }

    impl StreamAbortGuard {
        fn mark_eof(&mut self) {
            self.saw_eof = true;
        }
    }

    impl Drop for StreamAbortGuard {
        fn drop(&mut self) {
            if !self.saw_eof {
                self.failed_flag.store(true, Ordering::Release);
            }
        }
    }

    let mut guard = StreamAbortGuard {
        failed_flag,
        saw_eof: false,
    };

    async move {
        let mut buf = [0u8; 8192];
        loop {
            let n = std::future::poll_fn(|cx| {
                let mut read_buf = ReadBuf::new(&mut buf);
                match std::pin::Pin::new(&mut reader).poll_read(cx, &mut read_buf) {
                    std::task::Poll::Ready(Ok(())) => {
                        std::task::Poll::Ready(Ok(read_buf.filled().len()))
                    }
                    std::task::Poll::Ready(Err(err)) => std::task::Poll::Ready(Err(err)),
                    std::task::Poll::Pending => std::task::Poll::Pending,
                }
            })
            .await;

            match n {
                Ok(0) => {
                    guard.mark_eof();
                    eof_flag.store(true, Ordering::Release);
                    break;
                }
                Ok(count) => {
                    let mut sink_guard = sink
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    sink_guard.extend_from_slice(&buf[..count]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    guard.failed_flag.store(true, Ordering::Release);
                    return Err(err);
                }
            }
        }
        drop(guard);
        Ok(())
    }
}

fn enqueue_complete_lines_from_sink(
    buf_mutex: &Arc<StdMutex<Vec<u8>>>,
    cursor: &mut usize,
    line_tx: &mpsc::Sender<String>,
    dropped_lines: &AtomicUsize,
) {
    let lines: Vec<String> = {
        let guard = buf_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cursor >= guard.len() {
            return;
        }
        let available = &guard[*cursor..];
        let mut extracted = Vec::new();
        let mut offset = 0usize;
        while let Some(rel_nl) = available[offset..].iter().position(|&b| b == b'\n') {
            let line_slice = &available[offset..offset + rel_nl];
            let trimmed_cr = line_slice.strip_suffix(b"\r").unwrap_or(line_slice);
            extracted.push(sanitize_hook_diagnostic(&String::from_utf8_lossy(
                trimmed_cr,
            )));
            offset += rel_nl + 1;
        }
        *cursor += offset;
        extracted
    };

    for line in lines {
        match line_tx.try_send(line) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                dropped_lines.fetch_add(1, Ordering::Relaxed);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => break,
        }
    }
}

fn enqueue_trailing_partial_line_from_sink(
    buf_mutex: &Arc<StdMutex<Vec<u8>>>,
    cursor: &mut usize,
    line_tx: &mpsc::Sender<String>,
    dropped_lines: &AtomicUsize,
) {
    let trailing: Option<String> = {
        let guard = buf_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cursor >= guard.len() {
            None
        } else {
            let available = &guard[*cursor..];
            let trimmed_cr = available.strip_suffix(b"\r").unwrap_or(available);
            *cursor = guard.len();
            Some(sanitize_hook_diagnostic(&String::from_utf8_lossy(
                trimmed_cr,
            )))
        }
    };
    if let Some(line) = trailing {
        if let Err(mpsc::error::TrySendError::Full(_)) = line_tx.try_send(line) {
            dropped_lines.fetch_add(1, Ordering::Relaxed);
        }
    }
}

async fn poll_stream_reader_task(
    task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    deadline: tokio::time::Instant,
    abort_on_timeout: bool,
    is_eof: impl Fn() -> bool,
    mark_failed: impl Fn(),
) -> Result<bool, AppError> {
    let Some(handle) = task.as_mut() else {
        return Ok(false);
    };
    let timed_result = if handle.is_finished() {
        Ok(handle.await)
    } else {
        tokio::time::timeout_at(deadline, handle).await
    };
    match timed_result {
        Ok(joined) => {
            let _ = task.take();
            match joined {
                Ok(Ok(())) => {
                    if !is_eof() {
                        mark_failed();
                        return Err(AppError::io_error(
                            "Process stream reader exited without observing EOF",
                        ));
                    }
                    Ok(false)
                }
                Ok(Err(err)) => {
                    mark_failed();
                    Err(AppError::io_error(format!(
                        "Failed reading process stream: {err}"
                    )))
                }
                Err(join_err) if join_err.is_cancelled() => {
                    if !is_eof() {
                        mark_failed();
                    }
                    if abort_on_timeout {
                        Ok(false)
                    } else {
                        Err(AppError::io_error(
                            "Process stream reader was cancelled before observing EOF",
                        ))
                    }
                }
                Err(join_err) => {
                    if !is_eof() {
                        mark_failed();
                    }
                    Err(AppError::io_error(format!(
                        "Failed joining stream reader: {join_err}"
                    )))
                }
            }
        }
        Err(_) => {
            if abort_on_timeout {
                if let Some(h) = task.take() {
                    h.abort();
                    let _ = tokio::time::timeout(Duration::from_millis(25), h).await;
                }
                if !is_eof() {
                    mark_failed();
                }
            }
            Ok(true)
        }
    }
}

async fn drain_streams_bounded(
    stdout_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    stderr_task: &mut Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    pipe_monitor: &platform::PipeEofMonitor,
    timeout: Duration,
    abort_on_timeout: bool,
) -> Result<StreamDrainOutcome, AppError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let res_out = poll_stream_reader_task(
        stdout_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stdout_eof(),
        || pipe_monitor.mark_stdout_failed(),
    )
    .await;
    let res_err = poll_stream_reader_task(
        stderr_task,
        deadline,
        abort_on_timeout,
        || pipe_monitor.is_stderr_eof(),
        || pipe_monitor.mark_stderr_failed(),
    )
    .await;
    let out_timed_out = res_out?;
    let err_timed_out = res_err?;
    Ok(StreamDrainOutcome {
        timed_out: out_timed_out || err_timed_out,
    })
}

/// 在全平台进程树监管边界内执行带临时文件 stdin 的子进程（支持整树终止、有界排流与退出确认）
async fn run_command_with_stdin_file(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    stdin_file: fs::File,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<CommandOutput, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(CommandOutput {
            status_code: None,
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: true,
            timed_out: false,
            stream_drain_timed_out: false,
        });
    }

    let program_label = cmd.get_program().to_string_lossy().into_owned();
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    let is_windows = platform::current_platform() == PlatformTarget::Windows;
    let has_explicit_path = cmd.get_envs().any(|(k, _)| {
        if is_windows {
            k.as_encoded_bytes().eq_ignore_ascii_case(b"PATH")
        } else {
            k == OsStr::new("PATH")
        }
    });
    if !has_explicit_path {
        cmd.env("PATH", env_state.merged_path_env());
    }

    let mut tree = platform::ProcessTreeHandle::prepare(&mut cmd);
    let mut tokio_cmd = tokio::process::Command::from(cmd);
    tokio_cmd
        .kill_on_drop(true)
        .stdin(Stdio::from(stdin_file))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = tokio_cmd.spawn().map_err(|err| {
        AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
    })?;
    if let Some(pid) = child.id() {
        tree.attach_pid(pid);
    }

    let stdout_sink = Arc::new(StdMutex::new(Vec::new()));
    let stderr_sink = Arc::new(StdMutex::new(Vec::new()));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let mut stdout_task = child.stdout.take().map(|stream| {
        tokio::spawn(read_async_stream_into(
            stream,
            Arc::clone(&stdout_sink),
            pipe_monitor.stdout_flag(),
            pipe_monitor.stdout_failed_flag(),
        ))
    });
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }
    let mut stderr_task = child.stderr.take().map(|stream| {
        tokio::spawn(read_async_stream_into(
            stream,
            Arc::clone(&stderr_sink),
            pipe_monitor.stderr_flag(),
            pipe_monitor.stderr_failed_flag(),
        ))
    });
    if stderr_task.is_none() {
        pipe_monitor.mark_stderr_eof();
    }
    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let mut guard = WriteProcessTreeGuard {
        tree: Some(tree),
        stdout_abort: stdout_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        stderr_abort: stderr_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        extract_abort: None,
        forward_abort: None,
        sink_closed: None,
        completed_cleanly: false,
    };

    let deadline = timeout.map(|dur| tokio::time::Instant::now() + dur);
    let mut cancelled = false;
    let mut timed_out = false;
    let mut stream_drain_timed_out = false;
    let mut status_opt: Option<std::process::ExitStatus> = None;

    let wait_outcome = {
        let mut cancel_fut = std::pin::pin!(async {
            match cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut timeout_fut = std::pin::pin!(async {
            match deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut wait_fut = std::pin::pin!(async {
            if let Some(tree) = guard.tree.as_mut() {
                tree.wait_tokio_child(&mut child).await
            } else {
                child.wait().await
            }
        });

        std::future::poll_fn(|cx| {
            if cancel_fut.as_mut().poll(cx).is_ready() {
                cancelled = true;
                return std::task::Poll::Ready(None);
            }
            if timeout_fut.as_mut().poll(cx).is_ready() {
                timed_out = true;
                return std::task::Poll::Ready(None);
            }
            if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                return std::task::Poll::Ready(Some(res));
            }
            std::task::Poll::Pending
        })
        .await
    };

    if let Some(res) = wait_outcome {
        let status = res.map_err(|err| {
            AppError::io_error(format!(
                "Failed waiting for process '{program_label}': {err}"
            ))
        })?;
        status_opt = Some(status);

        let drain_res = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(dl).await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut drain_fut = std::pin::pin!(drain_streams_bounded(
                &mut stdout_task,
                &mut stderr_task,
                &pipe_monitor,
                PIPE_DRAIN_TIMEOUT,
                false,
            ));

            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    cancelled = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    timed_out = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                drain_fut.as_mut().poll(cx)
            })
            .await
        };
        let drain_outcome = drain_res?;
        if drain_outcome.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    if cancelled || timed_out || stream_drain_timed_out {
        if status_opt.is_none() {
            if let Some(tree) = guard.tree.as_mut() {
                if let Ok(Some(exit_status)) = tree.try_wait_tokio_child(&mut child) {
                    status_opt = Some(exit_status);
                }
            } else if let Ok(Some(exit_status)) = child.try_wait() {
                status_opt = Some(exit_status);
            }
        }
        let root_exited_early = status_opt.is_some();
        let term_outcome = if let Some(tree) = guard.tree.as_mut() {
            tree.terminate_tree_async(
                root_exited_early,
                PROCESS_TERM_GRACE,
                POST_KILL_CONFIRM_TIMEOUT,
                || {
                    if status_opt.is_none() {
                        if let Ok(Some(exit_status)) = child.try_wait() {
                            status_opt = Some(exit_status);
                        }
                    }
                },
            )
            .await
        } else {
            platform::TerminationOutcome::ConfirmedExited
        };

        match term_outcome {
            platform::TerminationOutcome::ConfirmedExited => {}
            platform::TerminationOutcome::TerminationFailed(detail)
            | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                let _ = child.start_kill();
                if status_opt.is_none() {
                    let _ = tokio::time::timeout(Duration::from_millis(100), async {
                        if let Some(tree) = guard.tree.as_mut() {
                            tree.wait_tokio_child(&mut child).await
                        } else {
                            child.wait().await
                        }
                    })
                    .await;
                }
                if let Some(handle) = stdout_task.take() {
                    handle.abort();
                    if !pipe_monitor.is_stdout_eof() {
                        pipe_monitor.mark_stdout_failed();
                    }
                }
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                    if !pipe_monitor.is_stderr_eof() {
                        pipe_monitor.mark_stderr_failed();
                    }
                }
                guard.completed_cleanly = true;
                return Err(AppError::io_error(format!(
                    "Failed to terminate process tree for '{program_label}': {detail}"
                )));
            }
        }

        if status_opt.is_none() {
            if let Ok(Ok(status)) = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree) = guard.tree.as_mut() {
                    tree.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await
            {
                status_opt = Some(status);
            }
        }
        let post_drain = drain_streams_bounded(
            &mut stdout_task,
            &mut stderr_task,
            &pipe_monitor,
            PIPE_DRAIN_TIMEOUT,
            true,
        )
        .await?;
        if post_drain.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    if pipe_monitor.has_read_failure() {
        guard.completed_cleanly = true;
        return Err(AppError::io_error(format!(
            "Pipe read failure prevented verifying EOF for '{program_label}' (stdout_failed={}, stderr_failed={})",
            pipe_monitor.is_stdout_failed(),
            pipe_monitor.is_stderr_failed()
        )));
    }

    guard.completed_cleanly = true;

    let stdout_bytes = take_sink_bytes(&stdout_sink);
    let stderr_bytes = take_sink_bytes(&stderr_sink);
    let success = !cancelled
        && !timed_out
        && !stream_drain_timed_out
        && status_opt.is_some_and(|s| s.success());

    Ok(CommandOutput {
        status_code: status_opt.and_then(|s| s.code()),
        success,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        cancelled,
        timed_out,
        stream_drain_timed_out,
    })
}

/// 在全平台受监管子进程边界内执行命令，并通过有界队列实时按行向 `hook_sink` 转发脱敏后的 stdout/stderr 输出
async fn run_command_with_line_sink(
    env_state: &EnvFixState,
    cmd: std::process::Command,
    hook_sink: HookOutputSink,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<LineSinkCommandOutcome, AppError> {
    run_command_with_line_sink_with_drain_timeout(
        env_state,
        cmd,
        hook_sink,
        cancel,
        timeout,
        PIPE_DRAIN_TIMEOUT,
    )
    .await
}

async fn run_command_with_line_sink_with_drain_timeout(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    hook_sink: HookOutputSink,
    cancel: Option<&CancellationToken>,
    timeout: Option<Duration>,
    forward_drain_timeout: Duration,
) -> Result<LineSinkCommandOutcome, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(LineSinkCommandOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            forward_timed_out: false,
            dropped_lines: 0,
        });
    }

    let program_label = cmd.get_program().to_string_lossy().into_owned();
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    let is_windows = platform::current_platform() == PlatformTarget::Windows;
    let has_explicit_path = cmd.get_envs().any(|(k, _)| {
        if is_windows {
            k.as_encoded_bytes().eq_ignore_ascii_case(b"PATH")
        } else {
            k == OsStr::new("PATH")
        }
    });
    if !has_explicit_path {
        cmd.env("PATH", env_state.merged_path_env());
    }

    let (mut child, mut tree) = platform::spawn_supervised_async(cmd).map_err(|err| {
        AppError::io_error(format!("Failed to spawn process '{program_label}': {err}"))
    })?;

    let stdout_sink = Arc::new(StdMutex::new(Vec::new()));
    let stderr_sink = Arc::new(StdMutex::new(Vec::new()));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let mut stdout_task = child.spawn_stdout_reader(Arc::clone(&stdout_sink), pipe_monitor.clone());
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }
    let mut stderr_task = child.spawn_stderr_reader(Arc::clone(&stderr_sink), pipe_monitor.clone());
    if stderr_task.is_none() {
        pipe_monitor.mark_stderr_eof();
    }
    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let (line_tx, mut line_rx) = mpsc::channel::<String>(HOOK_LINE_QUEUE_CAPACITY);
    let sink_closed = Arc::new(AtomicBool::new(false));
    let dropped_lines = Arc::new(AtomicUsize::new(0));
    let extract_stop = Arc::new(AtomicBool::new(false));
    let extract_notify = Arc::new(Notify::new());

    let mut consumer_task = {
        let closed = Arc::clone(&sink_closed);
        Some(tokio::spawn(async move {
            while let Some(line) = line_rx.recv().await {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                // 纵深防御：转发至外部 Hook 回调前统一二次经过凭据脱敏边界，杜绝原始行泄漏
                let clean_line = sanitize_hook_diagnostic(&line);
                hook_sink(&clean_line);
                if closed.load(Ordering::Acquire) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        }))
    };

    let mut extract_task = {
        let out_buf = Arc::clone(&stdout_sink);
        let err_buf = Arc::clone(&stderr_sink);
        let stop = Arc::clone(&extract_stop);
        let notify = Arc::clone(&extract_notify);
        let closed = Arc::clone(&sink_closed);
        let dropped = Arc::clone(&dropped_lines);
        Some(tokio::spawn(async move {
            let mut stdout_cursor = 0usize;
            let mut stderr_cursor = 0usize;
            loop {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                enqueue_complete_lines_from_sink(&out_buf, &mut stdout_cursor, &line_tx, &dropped);
                enqueue_complete_lines_from_sink(&err_buf, &mut stderr_cursor, &line_tx, &dropped);

                let notified = notify.notified();
                let mut pinned = std::pin::pin!(notified);
                pinned.as_mut().enable();

                if stop.load(Ordering::Acquire) {
                    if !closed.load(Ordering::Acquire) {
                        enqueue_complete_lines_from_sink(
                            &out_buf,
                            &mut stdout_cursor,
                            &line_tx,
                            &dropped,
                        );
                        enqueue_complete_lines_from_sink(
                            &err_buf,
                            &mut stderr_cursor,
                            &line_tx,
                            &dropped,
                        );
                        enqueue_trailing_partial_line_from_sink(
                            &out_buf,
                            &mut stdout_cursor,
                            &line_tx,
                            &dropped,
                        );
                        enqueue_trailing_partial_line_from_sink(
                            &err_buf,
                            &mut stderr_cursor,
                            &line_tx,
                            &dropped,
                        );
                    }
                    break;
                }

                let _ = tokio::time::timeout(HOOK_STREAM_POLL_INTERVAL, pinned).await;
            }
            drop(line_tx);
        }))
    };

    let mut guard = WriteProcessTreeGuard {
        tree: Some(tree),
        stdout_abort: stdout_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        stderr_abort: stderr_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        extract_abort: extract_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        forward_abort: consumer_task
            .as_ref()
            .map(tokio::task::JoinHandle::abort_handle),
        sink_closed: Some(Arc::clone(&sink_closed)),
        completed_cleanly: false,
    };

    let deadline = timeout.map(|dur| tokio::time::Instant::now() + dur);
    let mut cancelled = false;
    let mut timed_out = false;
    let mut stream_drain_timed_out = false;
    let mut status_opt: Option<std::process::ExitStatus> = None;

    let wait_outcome = {
        let mut cancel_fut = std::pin::pin!(async {
            match cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut timeout_fut = std::pin::pin!(async {
            match deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut wait_fut = std::pin::pin!(child.wait());

        std::future::poll_fn(|cx| {
            if cancel_fut.as_mut().poll(cx).is_ready() {
                cancelled = true;
                return std::task::Poll::Ready(None);
            }
            if timeout_fut.as_mut().poll(cx).is_ready() {
                timed_out = true;
                return std::task::Poll::Ready(None);
            }
            if let std::task::Poll::Ready(res) = wait_fut.as_mut().poll(cx) {
                return std::task::Poll::Ready(Some(res));
            }
            std::task::Poll::Pending
        })
        .await
    };

    if let Some(res) = wait_outcome {
        let status = res.map_err(|err| {
            AppError::io_error(format!(
                "Failed waiting for process '{program_label}': {err}"
            ))
        })?;
        status_opt = Some(status);

        let drain_res = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(async {
                match deadline {
                    Some(dl) => tokio::time::sleep_until(dl).await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut drain_fut = std::pin::pin!(drain_streams_bounded(
                &mut stdout_task,
                &mut stderr_task,
                &pipe_monitor,
                PIPE_DRAIN_TIMEOUT,
                false,
            ));

            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    cancelled = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    timed_out = true;
                    return std::task::Poll::Ready(Ok(StreamDrainOutcome { timed_out: false }));
                }
                drain_fut.as_mut().poll(cx)
            })
            .await
        };
        let drain_outcome = drain_res?;
        if drain_outcome.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    if cancelled || timed_out || stream_drain_timed_out {
        if status_opt.is_none() {
            if let Ok(Some(exit_status)) = child.try_wait() {
                status_opt = Some(exit_status);
            }
        }
        let root_exited_early = status_opt.is_some();
        let term_outcome = if let Some(tree) = guard.tree.as_mut() {
            tree.terminate_tree_async(
                root_exited_early,
                PROCESS_TERM_GRACE,
                POST_KILL_CONFIRM_TIMEOUT,
                || {
                    if status_opt.is_none() {
                        if let Ok(Some(exit_status)) = child.try_wait() {
                            status_opt = Some(exit_status);
                        }
                    }
                },
            )
            .await
        } else {
            platform::TerminationOutcome::ConfirmedExited
        };

        match term_outcome {
            platform::TerminationOutcome::ConfirmedExited => {}
            platform::TerminationOutcome::TerminationFailed(detail)
            | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                let _ = child.start_kill();
                if status_opt.is_none() {
                    let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
                }
                if let Some(handle) = stdout_task.take() {
                    handle.abort();
                    if !pipe_monitor.is_stdout_eof() {
                        pipe_monitor.mark_stdout_failed();
                    }
                }
                if let Some(handle) = stderr_task.take() {
                    handle.abort();
                    if !pipe_monitor.is_stderr_eof() {
                        pipe_monitor.mark_stderr_failed();
                    }
                }
                sink_closed.store(true, Ordering::SeqCst);
                extract_stop.store(true, Ordering::Release);
                extract_notify.notify_one();
                if let Some(handle) = extract_task.take() {
                    handle.abort();
                    let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
                }
                if let Some(handle) = consumer_task.take() {
                    handle.abort();
                    let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
                }
                guard.completed_cleanly = true;
                return Err(AppError::io_error(format!(
                    "Failed to terminate process tree for '{program_label}': {detail}"
                )));
            }
        }

        if status_opt.is_none() {
            if let Ok(Ok(status)) =
                tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, child.wait()).await
            {
                status_opt = Some(status);
            }
        }
        let post_drain = drain_streams_bounded(
            &mut stdout_task,
            &mut stderr_task,
            &pipe_monitor,
            PIPE_DRAIN_TIMEOUT,
            true,
        )
        .await?;
        if post_drain.timed_out {
            stream_drain_timed_out = true;
            timed_out = true;
        }
    }

    // 排流完毕后通知提取任务完成末行刷新并关闭有界队列，超时后必须显式 abort 并回收句柄、永久关闭回调入口
    extract_stop.store(true, Ordering::Release);
    extract_notify.notify_one();

    let mut forward_timed_out = false;
    if let Some(mut handle) = extract_task.take() {
        if tokio::time::timeout(forward_drain_timeout, &mut handle)
            .await
            .is_err()
        {
            forward_timed_out = true;
            sink_closed.store(true, Ordering::SeqCst);
            handle.abort();
            let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
        }
    }

    if let Some(mut handle) = consumer_task.take() {
        if forward_timed_out {
            sink_closed.store(true, Ordering::SeqCst);
            handle.abort();
            let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
        } else if tokio::time::timeout(forward_drain_timeout, &mut handle)
            .await
            .is_err()
        {
            forward_timed_out = true;
            sink_closed.store(true, Ordering::SeqCst);
            handle.abort();
            let _ = tokio::time::timeout(FORWARD_ABORT_RECLAIM_TIMEOUT, handle).await;
        }
    }

    // 终态返回前永久关闭回调入口，杜绝终态后的迟到回调
    sink_closed.store(true, Ordering::SeqCst);

    if pipe_monitor.has_read_failure() {
        guard.completed_cleanly = true;
        return Err(AppError::io_error(format!(
            "Pipe read failure prevented verifying EOF for '{program_label}' (stdout_failed={}, stderr_failed={})",
            pipe_monitor.is_stdout_failed(),
            pipe_monitor.is_stderr_failed()
        )));
    }

    guard.completed_cleanly = true;

    let stdout_bytes = take_sink_bytes(&stdout_sink);
    let stderr_bytes = take_sink_bytes(&stderr_sink);
    let success = !cancelled
        && !timed_out
        && !stream_drain_timed_out
        && status_opt.is_some_and(|s| s.success());

    Ok(LineSinkCommandOutcome {
        output: CommandOutput {
            status_code: status_opt.and_then(|s| s.code()),
            success,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            cancelled,
            timed_out,
            stream_drain_timed_out,
        },
        forward_timed_out,
        dropped_lines: dropped_lines.load(Ordering::Relaxed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AppErrorCode;
    use crate::repo_manager::RepoManager;

    fn build_test_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build current-thread tokio runtime")
    }

    struct TempGitRepo {
        _guard: ExclusiveTempDir,
        repo_dir: PathBuf,
        empty_gitconfig: PathBuf,
        env_state: EnvFixState,
    }

    impl TempGitRepo {
        fn new(prefix: &str, with_initial_commit: bool) -> Self {
            let guard = ExclusiveTempDir::new_or_panic(prefix);
            let repo_dir = guard.path().join("repo");
            let empty_gitconfig = guard.path().join("empty.gitconfig");
            fs::create_dir_all(&repo_dir).expect("create repo dir");
            fs::write(&empty_gitconfig, b"").expect("create isolated gitconfig");
            let env_state = EnvFixState::new();

            let repo = Self {
                _guard: guard,
                repo_dir,
                empty_gitconfig,
                env_state,
            };
            repo.git_ok(&["init", "--template=", "-b", "main"]);
            repo.git_ok(&["config", "--local", "user.name", "Turret Writer Test"]);
            repo.git_ok(&["config", "--local", "user.email", "writer@turret.local"]);
            repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
            repo.git_ok(&["config", "--local", "commit.gpgsign", "false"]);
            repo.git_ok(&["config", "--local", "tag.gpgsign", "false"]);
            repo.git_ok(&["config", "--local", "core.hooksPath", ".git/hooks"]);
            if with_initial_commit {
                repo.write_file("README.md", b"# Initial\n");
                repo.write_file("tracked.txt", b"base line\n");
                repo.git_ok(&["add", "README.md", "tracked.txt"]);
                repo.git_ok(&["commit", "-m", "chore: initial commit"]);
            }
            repo
        }

        fn path(&self) -> &Path {
            &self.repo_dir
        }

        fn write_file(&self, rel: &str, bytes: &[u8]) {
            let full = self.repo_dir.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dirs");
            }
            fs::write(&full, bytes).expect("write repo file");
        }

        fn read_file(&self, rel: &str) -> Vec<u8> {
            fs::read(self.repo_dir.join(rel)).expect("read repo file")
        }

        fn git_raw(&self, args: &[&str]) -> std::process::Output {
            let git_bin = self.env_state.resolve_git_program(None);
            let mut cmd = std::process::Command::new(git_bin);
            platform::strip_inherited_git_env(&mut cmd);
            cmd.current_dir(&self.repo_dir)
                .env("GIT_CONFIG_GLOBAL", &self.empty_gitconfig)
                .env("GIT_CONFIG_SYSTEM", &self.empty_gitconfig)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", "Turret Writer Test")
                .env("GIT_AUTHOR_EMAIL", "writer@turret.local")
                .env("GIT_AUTHOR_DATE", "1700000000 +0000")
                .env("GIT_COMMITTER_NAME", "Turret Writer Test")
                .env("GIT_COMMITTER_EMAIL", "writer@turret.local")
                .env("GIT_COMMITTER_DATE", "1700000000 +0000")
                .args(args)
                .output()
                .expect("run isolated git command")
        }

        fn git_ok(&self, args: &[&str]) -> std::process::Output {
            let out = self.git_raw(args);
            assert!(
                out.status.success(),
                "git {args:?} failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            out
        }

        fn git_stdout(&self, args: &[&str]) -> String {
            String::from_utf8_lossy(&self.git_ok(args).stdout).into_owned()
        }
    }

    #[test]
    fn validate_write_paths_rejects_unsafe_inputs_and_accepts_safe_relative_paths() {
        let dir = ExclusiveTempDir::new_or_panic("turret-writer-path-check");
        let root = fs::canonicalize(dir.path()).expect("canonicalize temp root");

        assert_eq!(
            validate_write_repo_paths_sync(&root, &[])
                .expect_err("empty list must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        let unsafe_cases = [
            "",
            "gitraw:",
            "gitraw:lit:",
            "gitraw:zz",
            "gitraw:abc",
            "foo\0bar",
            "gitraw:666f6f00626172",
            "/etc/passwd",
            "\\etc\\passwd",
            "\\\\server\\share\\file.txt",
            "C:\\Windows\\System32\\cmd.exe",
            "c:/repo/file.txt",
            "..",
            "../secret.txt",
            "src/../secret.txt",
            "src/..",
            "src\\..\\secret.txt",
            ".",
            "./README.md",
            "src/./main.rs",
            "src//main.rs",
            "src/",
            ".git",
            ".GIT",
            ".git/config",
            ".git/hooks/pre-commit",
            "sub/.git",
            "sub/.git/HEAD",
            "sub\\.git\\config",
        ];

        for bad in unsafe_cases {
            let err = match validate_single_write_path(&root, bad) {
                Ok(_) => panic!("unsafe path '{bad}' must be rejected"),
                Err(err) => err,
            };
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }

        let safe_cases = [
            "README.md",
            "src/main.rs",
            ".gitignore",
            ".gitattributes",
            ".gitmodules",
            ".github/workflows/ci.yml",
            "docs/中文 路径/说明 文件.md",
            "-leading-dash.txt",
            "glob[1]*.txt",
            "gitraw:lit:gitraw:ff",
        ];
        let owned: Vec<String> = safe_cases.iter().map(|s| (*s).to_string()).collect();
        let validated =
            validate_write_repo_paths_sync(&root, &owned).expect("all safe paths must pass");
        assert_eq!(validated.len(), safe_cases.len());
    }

    #[test]
    fn stage_and_unstage_paths_cover_normal_unborn_partial_deleted_and_external_lock() {
        let rt = build_test_rt();
        rt.block_on(async {
            // 1. 正常仓：新增、修改、已删除跟踪文件、半选与撤暂存不改工作区
            let repo = TempGitRepo::new("turret-writer-stage-normal", true);
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open normal repo");

            repo.write_file("new_file.txt", b"new content\n");
            repo.write_file("tracked.txt", b"modified v1\n");
            fs::remove_file(repo.path().join("README.md")).expect("delete README.md");

            let snap1 = handle.refresh_snapshot(None).await.expect("refresh");
            assert!(snap1.state_version > snap0.state_version);

            // 过期版本必须被拒并返回 StaleState
            let stale_err = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["new_file.txt".to_string()],
                    operation_id: "op-stage-stale".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect_err("stale stage must fail");
            assert_eq!(stale_err.code, AppErrorCode::StaleState);
            assert_eq!(stale_err.latest_state_version, Some(snap1.state_version));

            // 外部 index.lock 存在时返回 ExternalLock 且绝不删除锁文件
            let lock_path = handle.git_dir().join("index.lock");
            fs::write(&lock_path, b"external-lock-sentinel").expect("write external index.lock");
            let lock_err = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["new_file.txt".to_string()],
                    operation_id: "op-stage-locked".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect_err("external lock must block stage");
            assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
            assert_eq!(
                fs::read(&lock_path).expect("lock file must remain"),
                b"external-lock-sentinel"
            );
            fs::remove_file(&lock_path).expect("remove test index.lock");

            // 暂存新增、修改、已删除跟踪文件
            let snap2 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec![
                        "new_file.txt".to_string(),
                        "tracked.txt".to_string(),
                        "README.md".to_string(),
                    ],
                    operation_id: "op-stage-all".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage new/modified/deleted should succeed");

            fn find<'a>(s: &'a RepoSnapshot, p: &str) -> &'a crate::ipc::FileStatusEntry {
                s.files
                    .iter()
                    .find(|f| f.repo_path == p)
                    .expect("expected entry")
            }
            assert_eq!(
                find(&snap2, "new_file.txt").index_status,
                FileChangeStatus::Added
            );
            assert_eq!(
                find(&snap2, "tracked.txt").index_status,
                FileChangeStatus::Modified
            );
            assert_eq!(
                find(&snap2, "README.md").index_status,
                FileChangeStatus::Deleted
            );

            // 撤暂存 tracked.txt 与 new_file.txt：工作区字节必须原样保留
            repo.write_file("tracked.txt", b"modified v2 worktree\n");
            let snap2_wt = handle.refresh_snapshot(None).await.expect("refresh wt");
            let snap3 = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["tracked.txt".to_string(), "new_file.txt".to_string()],
                    operation_id: "op-unstage-normal".to_string(),
                    expected_state_version: snap2_wt.state_version,
                    expected_index_version: snap2_wt.index_version,
                },
                None,
            )
            .await
            .expect("unstage on normal repo should succeed");

            assert_eq!(repo.read_file("tracked.txt"), b"modified v2 worktree\n");
            assert_eq!(repo.read_file("new_file.txt"), b"new content\n");
            assert_eq!(
                find(&snap3, "tracked.txt").index_status,
                FileChangeStatus::Unmodified
            );
            assert_eq!(
                find(&snap3, "tracked.txt").worktree_status,
                FileChangeStatus::Modified
            );
            assert_eq!(
                find(&snap3, "new_file.txt").worktree_status,
                FileChangeStatus::Untracked
            );

            // 2. Unborn 空仓：撤暂存使用 `git update-index --force-remove -z --stdin`，不改工作区，重复撤暂存幂等安全
            let unborn = TempGitRepo::new("turret-writer-stage-unborn", false);
            let (u_handle, _) = manager
                .open_repo_handle(unborn.path(), None)
                .await
                .expect("open unborn repo");

            unborn.write_file("alpha.txt", b"alpha bytes\n");
            unborn.write_file("beta.txt", b"beta bytes\n");
            unborn.write_file("unselected.txt", b"untouched worktree\n");
            let u_snap0 = u_handle
                .refresh_snapshot(None)
                .await
                .expect("refresh unborn");
            assert_eq!(u_snap0.head_kind, HeadKind::Unborn);

            let u_snap1 = stage_paths(
                &u_handle,
                StagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["alpha.txt".to_string(), "beta.txt".to_string()],
                    operation_id: "op-unborn-stage".to_string(),
                    expected_state_version: u_snap0.state_version,
                    expected_index_version: u_snap0.index_version,
                },
                None,
            )
            .await
            .expect("stage in unborn repo");

            let u_snap2 = unstage_paths(
                &u_handle,
                UnstagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["alpha.txt".to_string()],
                    operation_id: "op-unborn-unstage-1".to_string(),
                    expected_state_version: u_snap1.state_version,
                    expected_index_version: u_snap1.index_version,
                },
                None,
            )
            .await
            .expect("first unstage in unborn repo");
            assert_eq!(unborn.read_file("alpha.txt"), b"alpha bytes\n");
            assert_eq!(unborn.read_file("unselected.txt"), b"untouched worktree\n");
            assert_eq!(
                find(&u_snap2, "alpha.txt").worktree_status,
                FileChangeStatus::Untracked
            );
            assert_eq!(
                find(&u_snap2, "beta.txt").index_status,
                FileChangeStatus::Added
            );

            // 重复撤暂存已撤的 alpha.txt（beta.txt 仍暂存）：幂等成功且工作区文件零修改
            let u_snap3 = unstage_paths(
                &u_handle,
                UnstagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["alpha.txt".to_string()],
                    operation_id: "op-unborn-unstage-repeat".to_string(),
                    expected_state_version: u_snap2.state_version,
                    expected_index_version: u_snap2.index_version,
                },
                None,
            )
            .await
            .expect("duplicate unstage in unborn repo must be idempotent");
            assert_eq!(unborn.read_file("alpha.txt"), b"alpha bytes\n");
            assert_eq!(unborn.read_file("unselected.txt"), b"untouched worktree\n");
            assert_eq!(
                find(&u_snap3, "beta.txt").index_status,
                FileChangeStatus::Added
            );
        });
    }

    #[test]
    fn commit_preserves_long_message_handles_amend_hooks_and_no_verify_honestly() {
        let rt = build_test_rt();
        rt.block_on(async {
            // 1. Unborn HEAD 禁止 amend
            let unborn = TempGitRepo::new("turret-writer-commit-unborn", false);
            let manager = RepoManager::new(unborn.env_state.clone());
            let (u_handle, _) = manager
                .open_repo_handle(unborn.path(), None)
                .await
                .expect("open unborn");
            unborn.write_file("init.txt", b"hello\n");
            let u_snap = u_handle.refresh_snapshot(None).await.expect("refresh");
            let u_staged = stage_paths(
                &u_handle,
                StagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["init.txt".to_string()],
                    operation_id: "op-u-stage".to_string(),
                    expected_state_version: u_snap.state_version,
                    expected_index_version: u_snap.index_version,
                },
                None,
            )
            .await
            .expect("stage init.txt");

            let amend_unborn_err = commit(
                &u_handle,
                CommitRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    subject: "feat: invalid amend".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-u-amend".to_string(),
                    expected_state_version: u_staged.state_version,
                    expected_index_version: u_staged.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("amend on unborn HEAD must return InvalidInput");
            assert_eq!(amend_unborn_err.code, AppErrorCode::InvalidInput);

            // 2. 长标题 (>100 字符) + 多段长正文 (>100 字符含 # 行) 完整无截断保留
            let repo = TempGitRepo::new("turret-writer-commit-full", true);
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open commit repo");
            repo.write_file("feature.txt", b"feature payload\n");
            let snap1 = handle.refresh_snapshot(None).await.expect("refresh");
            let snap2 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["feature.txt".to_string()],
                    operation_id: "op-c-stage".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage feature.txt");

            let long_subject = format!("feat(writer): {}", "x".repeat(95));
            let long_body = format!(
                "First paragraph with more than seventy-two characters: {}\n\n# Keep Hash Heading\nSecond paragraph intact.",
                "y".repeat(90)
            );
            let commit_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: long_subject.clone(),
                    body: long_body.clone(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-c-long".to_string(),
                    expected_state_version: snap2.state_version,
                    expected_index_version: snap2.index_version,
                },
                None,
                None,
            )
            .await
            .expect("long commit should succeed");
            assert!(!commit_out.commit_oid.is_empty());
            assert!(commit_out.skipped_hooks.is_empty());
            assert!(commit_out.skipped_hooks_note.is_none());

            let recorded_msg = repo.git_stdout(&["log", "-1", "--format=%B"]);
            assert_eq!(recorded_msg.trim_end(), format!("{long_subject}\n\n{long_body}"));

            // 3. 仅改提交消息的 --amend 成功
            let amend_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat(writer): amended message only".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-c-amend".to_string(),
                    expected_state_version: commit_out.snapshot.state_version,
                    expected_index_version: commit_out.snapshot.index_version,
                },
                None,
                None,
            )
            .await
            .expect("message-only amend should succeed");
            assert_ne!(amend_out.commit_oid, commit_out.commit_oid);
            assert_eq!(
                repo.git_stdout(&["log", "-1", "--format=%s"]).trim(),
                "feat(writer): amended message only"
            );

            // 4. pre-commit Hook 改 Index 后失败：实时转发输出、脱敏 stderr、返回 HookFailed 并推进最新版本号
            let hook_path = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(hook_path.parent().expect("hooks dir")).expect("create hooks dir");
            fs::write(
                &hook_path,
                "#!/bin/sh\necho 'hook-stdout: scanning'\nprintf 'hook-mutated\\n' > hook_added.txt\ngit add hook_added.txt\necho 'hook-stderr: failed Bearer secret_hook_tok_123' >&2\nexit 1\n",
            )
            .expect("write pre-commit hook");
            platform::set_executable_permissions(&hook_path).expect("chmod pre-commit");

            repo.write_file("next.txt", b"next\n");
            let snap_next = handle.refresh_snapshot(None).await.expect("refresh next");
            let snap_next_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["next.txt".to_string()],
                    operation_id: "op-stage-next".to_string(),
                    expected_state_version: snap_next.state_version,
                    expected_index_version: snap_next.index_version,
                },
                None,
            )
            .await
            .expect("stage next.txt");

            let streamed_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let sink_capture = Arc::clone(&streamed_lines);
            let sink: HookOutputSink = Arc::new(move |line: &str| {
                sink_capture
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });

            let hook_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: trigger hook".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-c-hook-fail".to_string(),
                    expected_state_version: snap_next_staged.state_version,
                    expected_index_version: snap_next_staged.index_version,
                },
                Some(sink),
                None,
            )
            .await
            .expect_err("failing pre-commit hook must return HookFailed");

            assert_eq!(hook_err.code, AppErrorCode::HookFailed);
            assert!(hook_err.latest_state_version.unwrap_or(0) > snap_next_staged.state_version);
            assert!(hook_err.latest_index_version.unwrap_or(0) > snap_next_staged.index_version);
            assert!(!hook_err.message.contains("secret_hook_tok_123"));
            let captured = streamed_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            assert!(captured.iter().any(|l| l.contains("hook-stdout: scanning")));
            assert!(captured
                .iter()
                .all(|l| !l.contains("secret_hook_tok_123")));
            assert!(handle
                .latest_snapshot()
                .files
                .iter()
                .any(|f| f.repo_path == "hook_added.txt"));

            // 5. no_verify 跳过 pre-commit 与 commit-msg 并如实记录跳过范围说明
            let cur_snap = handle.latest_snapshot();
            let nv_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: bypass verify hooks".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: true,
                    operation_id: "op-c-no-verify".to_string(),
                    expected_state_version: cur_snap.state_version,
                    expected_index_version: cur_snap.index_version,
                },
                None,
                None,
            )
            .await
            .expect("no_verify should bypass pre-commit hook");
            assert_eq!(
                nv_out.skipped_hooks,
                vec!["pre-commit".to_string(), "commit-msg".to_string()]
            );
            assert!(nv_out
                .skipped_hooks_note
                .as_deref()
                .is_some_and(|n| n.contains("pre-commit") && n.contains("commit-msg")));

            // 6. no_verify 不可绕过签名失败，仍如实返回 GitCliFailed（非 HookFailed）
            repo.git_ok(&["config", "--local", "commit.gpgsign", "true"]);
            repo.git_ok(&[
                "config",
                "--local",
                "gpg.program",
                "nonexistent-turret-gpg-bin-404",
            ]);
            repo.write_file("signed.txt", b"signed\n");
            let s_pre = handle.refresh_snapshot(None).await.expect("refresh signed");
            let s_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["signed.txt".to_string()],
                    operation_id: "op-stage-signed".to_string(),
                    expected_state_version: s_pre.state_version,
                    expected_index_version: s_pre.index_version,
                },
                None,
            )
            .await
            .expect("stage signed.txt");

            let sign_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: signing must fail".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: true,
                    operation_id: "op-c-sign-fail".to_string(),
                    expected_state_version: s_staged.state_version,
                    expected_index_version: s_staged.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("signing failure must not be skipped by no_verify");
            assert_eq!(sign_err.code, AppErrorCode::GitCliFailed);
        });
    }

    #[test]
    fn create_branch_at_head_keeps_detached_head_and_validates_names() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-branch", true);
            let head_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            repo.git_ok(&["checkout", "--detach", &head_oid]);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open detached repo");
            assert_eq!(snap.head_kind, HeadKind::Detached);

            for bad_name in [
                "", "   ", "-bad", "HEAD", "@", "a..b", "foo.lock", "foo@{1}", "a b",
            ] {
                let err = match create_branch_at_head(
                    &handle,
                    CreateBranchAtHeadRequest::new(bad_name, "op-bad-branch"),
                    None,
                )
                .await
                {
                    Ok(_) => panic!("invalid branch name '{bad_name}' must fail"),
                    Err(err) => err,
                };
                assert_eq!(err.code, AppErrorCode::InvalidInput);
            }

            let created = create_branch_at_head(
                &handle,
                CreateBranchAtHeadRequest::new("feature/keep-detached", "op-good-branch"),
                None,
            )
            .await
            .expect("create branch at detached HEAD should succeed");
            assert_eq!(created.branch_name, "feature/keep-detached");
            assert_eq!(created.target_oid, head_oid);
            assert_eq!(created.snapshot.head_kind, HeadKind::Detached);
            assert_eq!(
                created.snapshot.head_oid.as_deref(),
                Some(head_oid.as_str())
            );
            assert_eq!(
                repo.git_stdout(&["rev-parse", "refs/heads/feature/keep-detached"])
                    .trim(),
                head_oid
            );
        });
    }

    #[test]
    fn execute_operation_exit_handles_merge_rebase_cherry_pick_revert_and_forbids_merge_skip() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-op-exit", true);
            repo.git_ok(&["checkout", "-b", "topic"]);
            repo.write_file("tracked.txt", b"topic line\n");
            repo.git_ok(&["add", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "feat: topic change"]);

            repo.git_ok(&["checkout", "main"]);
            repo.write_file("tracked.txt", b"main line\n");
            repo.git_ok(&["add", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "feat: main change"]);

            // 1. 触发 Merge 冲突
            let merge_out = repo.git_raw(&["merge", "topic"]);
            assert!(!merge_out.status.success());

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap_merge) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open merging repo");
            assert_eq!(snap_merge.operation_kind, RepoOperationKind::Merging);
            assert_eq!(snap_merge.conflict_count, 1);

            // Merge 绝不伪造 Skip
            let skip_err = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Skip, "op-merge-skip"),
                None,
            )
            .await
            .expect_err("merge skip must be rejected");
            assert_eq!(skip_err.code, AppErrorCode::InvalidInput);

            // 未解决冲突 Continue 返回 RepoConflict 且保留 Merging 状态
            let cont_err = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-merge-cont-conflict"),
                None,
            )
            .await
            .expect_err("merge continue with conflict must return RepoConflict");
            assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                handle.latest_snapshot().operation_kind,
                RepoOperationKind::Merging
            );

            // 解决冲突并暂存后 Continue 正常完成（不阻塞编辑器）
            repo.write_file("tracked.txt", b"resolved line\n");
            let s_res = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh resolved");
            let _ = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["tracked.txt".to_string()],
                    operation_id: "op-stage-resolved".to_string(),
                    expected_state_version: s_res.state_version,
                    expected_index_version: s_res.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved conflict");

            let after_cont = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-merge-cont-ok"),
                None,
            )
            .await
            .expect("merge continue after resolving conflict should succeed");
            assert_eq!(after_cont.operation_kind, RepoOperationKind::None);
            assert_eq!(after_cont.conflict_count, 0);

            // 无进行中操作时返回 InvalidInput
            let none_err = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-none-abort"),
                None,
            )
            .await
            .expect_err("abort when no operation active must fail");
            assert_eq!(none_err.code, AppErrorCode::InvalidInput);

            // 2. Rebase 冲突 -> Skip 与 Abort 验证
            let rb_repo = TempGitRepo::new("turret-writer-op-rebase", true);
            rb_repo.git_ok(&["checkout", "-b", "rb-topic"]);
            rb_repo.write_file("tracked.txt", b"rb topic\n");
            rb_repo.git_ok(&["add", "tracked.txt"]);
            rb_repo.git_ok(&["commit", "-m", "feat: rb topic"]);
            rb_repo.git_ok(&["checkout", "main"]);
            rb_repo.write_file("tracked.txt", b"rb main\n");
            rb_repo.git_ok(&["add", "tracked.txt"]);
            rb_repo.git_ok(&["commit", "-m", "feat: rb main"]);
            rb_repo.git_ok(&["checkout", "rb-topic"]);
            let rb_out = rb_repo.git_raw(&["rebase", "main"]);
            assert!(!rb_out.status.success());

            let (rb_handle, rb_snap) = manager
                .open_repo_handle(rb_repo.path(), None)
                .await
                .expect("open rebasing repo");
            assert_eq!(rb_snap.operation_kind, RepoOperationKind::Rebasing);

            let after_skip = execute_operation_exit(
                &rb_handle,
                OperationExitRequest::new(OperationExitAction::Skip, "op-rb-skip"),
                None,
            )
            .await
            .expect("rebase skip should succeed");
            assert_eq!(after_skip.operation_kind, RepoOperationKind::None);

            // 3. CherryPick 冲突 -> Abort 验证
            let cp_repo = TempGitRepo::new("turret-writer-op-cp", true);
            cp_repo.git_ok(&["checkout", "-b", "cp-topic"]);
            cp_repo.write_file("tracked.txt", b"cp topic\n");
            cp_repo.git_ok(&["add", "tracked.txt"]);
            cp_repo.git_ok(&["commit", "-m", "feat: cp topic"]);
            let cp_oid = cp_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            cp_repo.git_ok(&["checkout", "main"]);
            cp_repo.write_file("tracked.txt", b"cp main\n");
            cp_repo.git_ok(&["add", "tracked.txt"]);
            cp_repo.git_ok(&["commit", "-m", "feat: cp main"]);
            let cp_out = cp_repo.git_raw(&["cherry-pick", &cp_oid]);
            assert!(!cp_out.status.success());

            let (cp_handle, cp_snap) = manager
                .open_repo_handle(cp_repo.path(), None)
                .await
                .expect("open cherry-picking repo");
            assert_eq!(cp_snap.operation_kind, RepoOperationKind::CherryPicking);

            let after_cp_abort = execute_operation_exit(
                &cp_handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-cp-abort"),
                None,
            )
            .await
            .expect("cherry-pick abort should succeed");
            assert_eq!(after_cp_abort.operation_kind, RepoOperationKind::None);

            // 4. Revert 冲突 -> Abort 验证
            let rv_repo = TempGitRepo::new("turret-writer-op-revert", true);
            rv_repo.write_file("tracked.txt", b"v2\n");
            rv_repo.git_ok(&["add", "tracked.txt"]);
            rv_repo.git_ok(&["commit", "-m", "feat: v2"]);
            let v2_oid = rv_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            rv_repo.write_file("tracked.txt", b"v3\n");
            rv_repo.git_ok(&["add", "tracked.txt"]);
            rv_repo.git_ok(&["commit", "-m", "feat: v3"]);
            let rv_out = rv_repo.git_raw(&["revert", "--no-edit", &v2_oid]);
            assert!(!rv_out.status.success());

            let (rv_handle, rv_snap) = manager
                .open_repo_handle(rv_repo.path(), None)
                .await
                .expect("open reverting repo");
            assert_eq!(rv_snap.operation_kind, RepoOperationKind::Reverting);

            let after_rv_abort = execute_operation_exit(
                &rv_handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-rv-abort"),
                None,
            )
            .await
            .expect("revert abort should succeed");
            assert_eq!(after_rv_abort.operation_kind, RepoOperationKind::None);
        });
    }

    #[test]
    fn classify_error_helpers_distinguish_locks_signing_and_hooks() {
        let fake_git_dir = PathBuf::from("/tmp/fake-repo/.git");
        let lock_output = CommandOutput {
            status_code: Some(128),
            success: false,
            stdout: Vec::new(),
            stderr: b"fatal: Unable to create '/tmp/fake-repo/.git/index.lock': File exists.\n"
                .to_vec(),
            cancelled: false,
            timed_out: false,
            stream_drain_timed_out: false,
        };
        let lock_err = classify_commit_error(
            &lock_output,
            &fake_git_dir,
            "op-lock",
            &HookFailureEvidence::Trace2NoHookFailure,
        );
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert!(lock_err.retryable);

        let sign_output = CommandOutput {
            status_code: Some(128),
            success: false,
            stdout: Vec::new(),
            stderr: b"error: gpg failed to sign the data\nfatal: failed to write commit object\n"
                .to_vec(),
            cancelled: false,
            timed_out: false,
            stream_drain_timed_out: false,
        };
        let sign_err = classify_commit_error(
            &sign_output,
            &fake_git_dir,
            "op-sign",
            &HookFailureEvidence::Trace2NoHookFailure,
        );
        assert_eq!(sign_err.code, AppErrorCode::GitCliFailed);

        // 未知或本地化 Git 错误即使曾执行过成功的 Hook，也绝不误报为 HookFailed
        let unknown_localized_output = CommandOutput {
            status_code: Some(128),
            success: false,
            stdout: Vec::new(),
            stderr: "致命错误：无法写入对象库 https://alice:topsecret@example.com/r.git\n"
                .as_bytes()
                .to_vec(),
            cancelled: false,
            timed_out: false,
            stream_drain_timed_out: false,
        };
        let unknown_no_hook_err = classify_commit_error(
            &unknown_localized_output,
            &fake_git_dir,
            "op-unknown-1",
            &HookFailureEvidence::Trace2NoHookFailure,
        );
        assert_eq!(unknown_no_hook_err.code, AppErrorCode::GitCliFailed);
        assert!(!unknown_no_hook_err.message.contains("topsecret"));

        let unknown_unavailable_err = classify_commit_error(
            &unknown_localized_output,
            &fake_git_dir,
            "op-unknown-2",
            &HookFailureEvidence::Unavailable,
        );
        assert_eq!(unknown_unavailable_err.code, AppErrorCode::GitCliFailed);
        assert!(!unknown_unavailable_err.message.contains("topsecret"));

        // 仅当存在可验证的 Hook 失败证据时才归类为 HookFailed 并脱敏诊断
        let hook_output = CommandOutput {
            status_code: Some(1),
            success: false,
            stdout: Vec::new(),
            stderr: b"lint error https://alice:topsecret@example.com/r.git\n".to_vec(),
            cancelled: false,
            timed_out: false,
            stream_drain_timed_out: false,
        };
        let hook_err = classify_commit_error(
            &hook_output,
            &fake_git_dir,
            "op-hook",
            &HookFailureEvidence::VerifiedTrace2 {
                hook_name: Some("pre-commit".to_string()),
                exit_code: Some(1),
            },
        );
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);
        assert!(!hook_err.message.contains("topsecret"));

        // 验证 trace2 NDJSON 解析器区分顶层 Hook 失败、Hook 成功后普通失败以及嵌套子进程
        let trace_hook_fail = concat!(
            "{\"event\":\"version\",\"sid\":\"root-1\"}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-1\",\"child_id\":0,\"child_class\":\"hook\",\"argv\":[\".git/hooks/pre-commit\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-1\",\"child_id\":0,\"code\":1}\n"
        );
        assert_eq!(
            parse_trace2_hook_failure_evidence(trace_hook_fail.as_bytes()),
            HookFailureEvidence::VerifiedTrace2 {
                hook_name: Some("pre-commit".to_string()),
                exit_code: Some(1),
            }
        );

        let trace_hook_ok_then_gpg_fail = concat!(
            "{\"event\":\"version\",\"sid\":\"root-2\"}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-2\",\"child_id\":0,\"child_class\":\"hook\",\"argv\":[\".git/hooks/pre-commit\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-2\",\"child_id\":0,\"code\":0}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-2\",\"child_id\":1,\"argv\":[\"gpg\",\"--status-fd=2\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-2\",\"child_id\":1,\"code\":2}\n"
        );
        assert_eq!(
            parse_trace2_hook_failure_evidence(trace_hook_ok_then_gpg_fail.as_bytes()),
            HookFailureEvidence::Trace2NoHookFailure
        );
    }

    #[test]
    fn stage_and_unstage_forbid_directory_recursion_and_handle_file_replaced_by_dir() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p1-01-dir-guard", true);
            repo.write_file("d", b"original tracked file d\n");
            repo.write_file("nested/keep.txt", b"tracked inside nested\n");
            repo.git_ok(&["add", "d", "nested/keep.txt"]);
            repo.git_ok(&["commit", "-m", "chore: add file d and nested dir"]);

            // 1. 已追踪文件 `d` 被删除且工作区被同名目录 `d/private.txt` 取代
            fs::remove_file(repo.path().join("d")).expect("remove tracked file d");
            repo.write_file("d/private.txt", b"private secret must never be staged\n");
            // 2. 新建普通未追踪目录 `untracked_dir/secret.txt` 以及修改已追踪目录内文件
            repo.write_file("untracked_dir/secret.txt", b"untracked secret\n");
            repo.write_file("nested/keep.txt", b"modified inside nested\n");

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open p1-01 repo");

            // 直接 stage 未追踪目录或已追踪子目录必须立即拒绝
            for bad_dir in ["untracked_dir", "nested"] {
                let latest = handle.latest_snapshot();
                let err = stage_paths(
                    &handle,
                    StagePathsRequest {
                        repo_id: handle.repo_id().to_string(),
                        paths: vec![bad_dir.to_string()],
                        operation_id: format!("op-stage-dir-{bad_dir}"),
                        expected_state_version: latest.state_version,
                        expected_index_version: latest.index_version,
                    },
                    None,
                )
                .await
                .expect_err("staging a directory path must be rejected");
                assert_eq!(err.code, AppErrorCode::InvalidInput);
            }
            let cur_snap = handle.latest_snapshot();
            assert!(!cur_snap.allowed_actions.has_staged_changes);

            // 仅选择删除项 `d`：必须走精确索引移除，绝不可递归暂存 `d/private.txt`
            let snap1 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["d".to_string()],
                    operation_id: "op-stage-df-delete".to_string(),
                    expected_state_version: cur_snap.state_version,
                    expected_index_version: cur_snap.index_version,
                },
                None,
            )
            .await
            .expect("staging deleted tracked file replaced by directory must succeed");

            let staged_paths: Vec<String> = repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .lines()
                .map(ToString::to_string)
                .collect();
            assert_eq!(staged_paths, vec!["d".to_string()]);
            assert_eq!(
                repo.read_file("d/private.txt"),
                b"private secret must never be staged\n"
            );
            let d_entry = snap1
                .files
                .iter()
                .find(|f| f.repo_path == "d")
                .expect("d entry present");
            assert_eq!(d_entry.index_status, FileChangeStatus::Deleted);
            let private_entry = snap1
                .files
                .iter()
                .find(|f| f.repo_path == "d/private.txt")
                .expect("d/private.txt must remain untracked");
            assert_eq!(private_entry.index_status, FileChangeStatus::Untracked);
            assert_eq!(private_entry.worktree_status, FileChangeStatus::Untracked);

            // `d` 已从 Index 移除后，再次对同名目录 `d` 执行 stage 必须被拒（绝不回退到递归 git add）
            let second_stage_err = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["d".to_string()],
                    operation_id: "op-stage-df-second".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect_err("staging directory d once no longer tracked in index must fail");
            assert_eq!(second_stage_err.code, AppErrorCode::InvalidInput);

            // 暂存 `nested/keep.txt` 后，对目录 `nested` 执行 unstage 必须被拒（绝不递归撤销目录）
            let cur_snap2 = handle.latest_snapshot();
            let snap2 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["nested/keep.txt".to_string()],
                    operation_id: "op-stage-nested-file".to_string(),
                    expected_state_version: cur_snap2.state_version,
                    expected_index_version: cur_snap2.index_version,
                },
                None,
            )
            .await
            .expect("stage nested/keep.txt");

            let unstage_dir_err = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["nested".to_string()],
                    operation_id: "op-unstage-nested-dir".to_string(),
                    expected_state_version: snap2.state_version,
                    expected_index_version: snap2.index_version,
                },
                None,
            )
            .await
            .expect_err("unstaging a directory path must be rejected");
            assert_eq!(unstage_dir_err.code, AppErrorCode::InvalidInput);

            // Unborn 仓库同样禁止对目录执行 unstage（无 `git rm -r`）
            let unborn = TempGitRepo::new("turret-writer-p1-01-unborn-dir", false);
            unborn.write_file("pkg/a.txt", b"a\n");
            unborn.write_file("pkg/b.txt", b"b\n");
            let (u_handle, u_snap0) = manager
                .open_repo_handle(unborn.path(), None)
                .await
                .expect("open unborn dir repo");
            let u_snap1 = stage_paths(
                &u_handle,
                StagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["pkg/a.txt".to_string(), "pkg/b.txt".to_string()],
                    operation_id: "op-unborn-stage-pkg".to_string(),
                    expected_state_version: u_snap0.state_version,
                    expected_index_version: u_snap0.index_version,
                },
                None,
            )
            .await
            .expect("stage pkg files");

            let u_dir_err = unstage_paths(
                &u_handle,
                UnstagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["pkg".to_string()],
                    operation_id: "op-unborn-unstage-dir".to_string(),
                    expected_state_version: u_snap1.state_version,
                    expected_index_version: u_snap1.index_version,
                },
                None,
            )
            .await
            .expect_err("unstaging directory on unborn repo must be rejected");
            assert_eq!(u_dir_err.code, AppErrorCode::InvalidInput);
        });
    }

    #[test]
    fn unborn_half_staged_file_unstages_preserving_worktree_bytes_and_empty_index() {
        let rt = build_test_rt();
        rt.block_on(async {
            let unborn = TempGitRepo::new("turret-writer-p1-02-unborn-partial", false);
            let manager = RepoManager::new(unborn.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(unborn.path(), None)
                .await
                .expect("open unborn repo");

            // 写入 A 并暂存，再将工作区修改为 B（Index 内容同时不同于工作区与空 HEAD）
            unborn.write_file("a.txt", b"version A staged\n");
            let snap1 = handle.refresh_snapshot(None).await.expect("refresh A");
            assert!(snap1.state_version >= snap0.state_version);

            let _snap2 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["a.txt".to_string()],
                    operation_id: "op-p1-02-stage-a".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage version A in unborn repo");

            unborn.write_file("a.txt", b"version B modified in worktree\n");
            let snap3 = handle.refresh_snapshot(None).await.expect("refresh B");

            let snap4 = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["a.txt".to_string()],
                    operation_id: "op-p1-02-unstage-partial".to_string(),
                    expected_state_version: snap3.state_version,
                    expected_index_version: snap3.index_version,
                },
                None,
            )
            .await
            .expect("unstage half-staged file on unborn HEAD must succeed");

            assert_eq!(snap4.head_kind, HeadKind::Unborn);
            assert!(snap4.head_oid.is_none());
            assert!(!snap4.allowed_actions.has_staged_changes);
            assert_eq!(
                unborn.read_file("a.txt"),
                b"version B modified in worktree\n"
            );
            assert!(unborn.git_stdout(&["ls-files"]).trim().is_empty());
            let a_entry = snap4
                .files
                .iter()
                .find(|f| f.repo_path == "a.txt")
                .expect("a.txt entry present");
            assert_eq!(a_entry.index_status, FileChangeStatus::Untracked);
            assert_eq!(a_entry.worktree_status, FileChangeStatus::Untracked);
        });
    }

    #[test]
    fn unstage_renamed_old_and_new_paths_atomically_clears_staged_index() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p1-03-rename", true);
            repo.write_file("old_dir/old.ts", b"export const answer = 42;\n");
            repo.git_ok(&["add", "old_dir/old.ts"]);
            repo.git_ok(&["commit", "-m", "feat: add old.ts"]);

            // 执行真实 git mv 触发暂存区重命名（old_dir/old.ts 在工作区不存在但存于 HEAD，new_dir/new.ts 存于 Index/工作区）
            fs::create_dir_all(repo.path().join("new_dir")).expect("create new_dir");
            repo.git_ok(&["mv", "old_dir/old.ts", "new_dir/new.ts"]);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open rename repo");
            let rename_entry = snap0
                .files
                .iter()
                .find(|f| f.repo_path == "new_dir/new.ts")
                .expect("renamed entry present");
            assert_eq!(rename_entry.index_status, FileChangeStatus::Renamed);
            assert_eq!(rename_entry.old_path.as_deref(), Some("old_dir/old.ts"));

            // 传入新旧双路径并携带重复项，验证去重并原子恢复干净 Index
            let snap1 = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec![
                        "old_dir/old.ts".to_string(),
                        "new_dir/new.ts".to_string(),
                        "old_dir/old.ts".to_string(),
                    ],
                    operation_id: "op-p1-03-unstage-rename".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect("unstaging renamed old+new paths should succeed");

            assert!(!snap1.allowed_actions.has_staged_changes);
            assert!(repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .trim()
                .is_empty());
            assert_eq!(
                repo.read_file("new_dir/new.ts"),
                b"export const answer = 42;\n"
            );
            let old_entry = snap1
                .files
                .iter()
                .find(|f| f.repo_path == "old_dir/old.ts")
                .expect("old path restored in index as worktree-deleted");
            assert_eq!(old_entry.index_status, FileChangeStatus::Unmodified);
            assert_eq!(old_entry.worktree_status, FileChangeStatus::Deleted);
            let new_entry = snap1
                .files
                .iter()
                .find(|f| f.repo_path == "new_dir/new.ts")
                .expect("new path now untracked");
            assert_eq!(new_entry.index_status, FileChangeStatus::Untracked);
            assert_eq!(new_entry.worktree_status, FileChangeStatus::Untracked);
        });
    }

    #[test]
    fn write_entry_rejects_mismatched_repo_id_and_binds_git_identity_env() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p1-04-repo-id", true);
            repo.write_file("candidate.txt", b"payload\n");
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            for bad_id in ["", "   ", "repo-mismatched-other-id"] {
                let stage_err = stage_paths(
                    &handle,
                    StagePathsRequest {
                        repo_id: bad_id.to_string(),
                        paths: vec!["candidate.txt".to_string()],
                        operation_id: "op-p1-04-stage".to_string(),
                        expected_state_version: snap0.state_version,
                        expected_index_version: snap0.index_version,
                    },
                    None,
                )
                .await
                .expect_err("stage_paths with mismatched repo_id must fail immediately");
                assert_eq!(stage_err.code, AppErrorCode::InvalidInput);

                let unstage_err = unstage_paths(
                    &handle,
                    UnstagePathsRequest {
                        repo_id: bad_id.to_string(),
                        paths: vec!["candidate.txt".to_string()],
                        operation_id: "op-p1-04-unstage".to_string(),
                        expected_state_version: snap0.state_version,
                        expected_index_version: snap0.index_version,
                    },
                    None,
                )
                .await
                .expect_err("unstage_paths with mismatched repo_id must fail immediately");
                assert_eq!(unstage_err.code, AppErrorCode::InvalidInput);

                let commit_err = commit(
                    &handle,
                    CommitRequest {
                        repo_id: bad_id.to_string(),
                        subject: "feat: wrong repo".to_string(),
                        body: String::new(),
                        amend: false,
                        no_verify: false,
                        operation_id: "op-p1-04-commit".to_string(),
                        expected_state_version: snap0.state_version,
                        expected_index_version: snap0.index_version,
                    },
                    None,
                    None,
                )
                .await
                .expect_err("commit with mismatched repo_id must fail immediately");
                assert_eq!(commit_err.code, AppErrorCode::InvalidInput);
            }

            // 验证 build_write_git_command 显式绑定 GIT_DIR / GIT_WORK_TREE 及 linked worktree 的 GIT_COMMON_DIR
            let runner = ProcessRunner::new(repo.env_state.clone());
            let normal_ctx = WriteContext {
                repo_id: handle.repo_id().to_string(),
                operation_id: "op-env-normal".to_string(),
                worktree_root: handle.worktree_root().to_path_buf(),
                git_dir: handle.git_dir().to_path_buf(),
                common_dir: handle.common_dir().to_path_buf(),
                is_linked_worktree: false,
                env_state: repo.env_state.clone(),
                cancel: None,
                base_state_version: snap0.state_version,
                base_index_version: snap0.index_version,
            };
            let normal_cmd =
                build_write_git_command(&runner, &normal_ctx, &[OsString::from("status")], false);
            let expected_gd = path_for_git_env(&normal_ctx.git_dir);
            let expected_wt = path_for_git_env(&normal_ctx.worktree_root);
            assert!(normal_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("GIT_DIR") && v == Some(expected_gd.as_os_str())));
            assert!(normal_cmd.get_envs().any(
                |(k, v)| k == OsStr::new("GIT_WORK_TREE") && v == Some(expected_wt.as_os_str())
            ));
            assert!(normal_cmd
                .get_envs()
                .all(|(k, v)| k != OsStr::new("GIT_COMMON_DIR") || v.is_none()));

            let linked_ctx = WriteContext {
                repo_id: "repo-linked".to_string(),
                operation_id: "op-env-linked".to_string(),
                worktree_root: handle.worktree_root().to_path_buf(),
                git_dir: handle.git_dir().join("worktrees").join("wt1"),
                common_dir: handle.common_dir().to_path_buf(),
                is_linked_worktree: true,
                env_state: repo.env_state.clone(),
                cancel: None,
                base_state_version: 1,
                base_index_version: 1,
            };
            let linked_cmd =
                build_write_git_command(&runner, &linked_ctx, &[OsString::from("status")], false);
            let expected_common = path_for_git_env(&linked_ctx.common_dir);
            assert!(linked_cmd.get_envs().any(|(k, v)| {
                k == OsStr::new("GIT_COMMON_DIR") && v == Some(expected_common.as_os_str())
            }));
        });
    }

    #[test]
    fn commit_rejects_external_index_change_right_before_spawn_with_stale_state() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p1-05-race", true);
            repo.write_file("selected_a.txt", b"A payload\n");
            repo.write_file("external_b.txt", b"B external payload\n");
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open race repo");
            let head_before = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

            let snap_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["selected_a.txt".to_string()],
                    operation_id: "op-p1-05-stage-a".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect("stage selected_a.txt");

            // 在临时消息文件写完之后、`git commit` 启动前的最后复核前注入外部 `git add external_b.txt`
            let repo_dir_for_hook = repo.path().to_path_buf();
            let empty_cfg_for_hook = repo.empty_gitconfig.clone();
            let git_bin_for_hook = repo.env_state.resolve_git_program(None);
            let race_err = commit_internal(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: must reject external index race".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p1-05-commit-race".to_string(),
                    expected_state_version: snap_staged.state_version,
                    expected_index_version: snap_staged.index_version,
                },
                None,
                None,
                Some(Box::new(move || {
                    let mut cmd = std::process::Command::new(&git_bin_for_hook);
                    platform::strip_inherited_git_env(&mut cmd);
                    let out = cmd
                        .current_dir(&repo_dir_for_hook)
                        .env("GIT_CONFIG_GLOBAL", &empty_cfg_for_hook)
                        .env("GIT_CONFIG_SYSTEM", &empty_cfg_for_hook)
                        .env("GIT_CONFIG_NOSYSTEM", "1")
                        .args(["add", "external_b.txt"])
                        .output()
                        .expect("external git add");
                    assert!(out.status.success(), "external git add must succeed");
                })),
            )
            .await
            .expect_err("external index mutation before git commit spawn must return StaleState");

            assert_eq!(race_err.code, AppErrorCode::StaleState);
            assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), head_before);
            assert!(handle
                .latest_snapshot()
                .files
                .iter()
                .any(|f| f.repo_path == "external_b.txt"
                    && f.index_status == FileChangeStatus::Added));
        });
    }

    #[test]
    fn stage_and_unstage_handle_large_batch_over_500_paths_via_pathspec_file() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p1-06-large-batch", true);
            const BATCH_COUNT: usize = 520;
            let mut batch_paths = Vec::with_capacity(BATCH_COUNT);
            let mut total_chars = 0usize;
            for i in 0..BATCH_COUNT {
                let rel = format!(
                    "batch_paths/group_{:02}/file_{:04}_long_segment_for_windows_cmdline_limit_test.txt",
                    i / 50,
                    i
                );
                total_chars += rel.len() + 1;
                repo.write_file(&rel, b"batch payload\n");
                batch_paths.push(rel);
            }
            // 确保若直接拼接命令行参数将远超 Windows CreateProcessW 32,767 字符上限
            assert!(total_chars > 40_000);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open large batch repo");

            let snap_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: batch_paths.clone(),
                    operation_id: "op-p1-06-stage-520".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect("staging 520 paths via --pathspec-from-file should succeed");

            let staged_count = repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .lines()
                .count();
            assert_eq!(staged_count, BATCH_COUNT);

            let snap_unstaged = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: batch_paths,
                    operation_id: "op-p1-06-unstage-520".to_string(),
                    expected_state_version: snap_staged.state_version,
                    expected_index_version: snap_staged.index_version,
                },
                None,
            )
            .await
            .expect("unstaging 520 paths via --pathspec-from-file should succeed");

            assert!(!snap_unstaged.allowed_actions.has_staged_changes);
            assert!(repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .trim()
                .is_empty());
        });
    }

    #[test]
    fn commit_distinguishes_created_oid_from_post_commit_moved_head_and_tightens_hook_error() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p2-02-04", true);
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            // 验证 P2-16 夹具已隔离本地 core.hooksPath
            assert_eq!(
                repo.git_stdout(&["config", "--local", "--get", "core.hooksPath"])
                    .trim(),
                ".git/hooks"
            );

            // 1. P2-02: 存在执行成功的 pre-commit Hook 时，后续 GPG 签名失败必须归类为 GitCliFailed 而非 HookFailed
            let pre_hook = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");
            fs::write(&pre_hook, "#!/bin/sh\nexit 0\n").expect("write succeeding pre-commit");
            platform::set_executable_permissions(&pre_hook).expect("chmod pre-commit");

            repo.git_ok(&["config", "--local", "commit.gpgsign", "true"]);
            repo.git_ok(&[
                "config",
                "--local",
                "gpg.program",
                "nonexistent-turret-gpg-p2-02",
            ]);
            repo.write_file("p2_02.txt", b"payload\n");
            let s0 = handle.refresh_snapshot(None).await.expect("refresh");
            let s1 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["p2_02.txt".to_string()],
                    operation_id: "op-p2-02-stage".to_string(),
                    expected_state_version: s0.state_version,
                    expected_index_version: s0.index_version,
                },
                None,
            )
            .await
            .expect("stage p2_02.txt");

            let gpg_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: pre-commit ok but gpg fails".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p2-02-gpg-fail".to_string(),
                    expected_state_version: s1.state_version,
                    expected_index_version: s1.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("gpg failure after succeeding pre-commit must fail");
            assert_eq!(gpg_err.code, AppErrorCode::GitCliFailed);

            // 2. P2-04: post-commit Hook 创建新提交移动 HEAD 时，commit_oid 仍必须指向本次新建提交，
            //    而 snapshot.head_oid 如实反映重扫时的当前 HEAD
            repo.git_ok(&["config", "--local", "commit.gpgsign", "false"]);
            let post_hook = handle.common_dir().join("hooks").join("post-commit");
            fs::write(
                &post_hook,
                "#!/bin/sh\nif [ -n \"$TURRET_POST_COMMIT_MOVED\" ]; then exit 0; fi\nTURRET_POST_COMMIT_MOVED=1 git commit --allow-empty --no-verify -m \"post-commit moved HEAD\" >/dev/null 2>&1\n",
            )
            .expect("write post-commit hook");
            platform::set_executable_permissions(&post_hook).expect("chmod post-commit");

            let s2 = handle.latest_snapshot();
            let out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: primary commit before post-commit move".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p2-04-post-move".to_string(),
                    expected_state_version: s2.state_version,
                    expected_index_version: s2.index_version,
                },
                None,
                None,
            )
            .await
            .expect("commit with post-commit hook should succeed");

            let current_head = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            assert_eq!(out.snapshot.head_oid.as_deref(), Some(current_head.as_str()));
            assert_ne!(out.commit_oid, current_head);
            assert_eq!(
                repo.git_stdout(&["log", "-1", "--format=%s", &out.commit_oid])
                    .trim(),
                "feat: primary commit before post-commit move"
            );
            assert_eq!(
                repo.git_stdout(&["log", "-1", "--format=%s", "HEAD"]).trim(),
                "post-commit moved HEAD"
            );
            assert_eq!(
                repo.git_stdout(&["rev-parse", "HEAD^"]).trim(),
                out.commit_oid
            );
        });
    }

    #[test]
    fn hook_line_sink_timeout_aborts_forwarder_and_blocks_late_callbacks() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread tokio runtime");

        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p2-03-sink-timeout", true);
            for idx in 0..25usize {
                repo.write_file(&format!("f_{idx:02}.txt"), b"x\n");
            }
            repo.git_ok(&["add", "-A"]);

            let runner = ProcessRunner::new(repo.env_state.clone());
            let cmd = runner.build_git_std_command(
                None,
                &[OsStr::new("ls-files")],
                Some(repo.path()),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );

            let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
            let after_return = Arc::new(AtomicBool::new(false));
            let late_callbacks = Arc::new(AtomicUsize::new(0));

            let seen_cb = Arc::clone(&seen);
            let after_cb = Arc::clone(&after_return);
            let late_cb = Arc::clone(&late_callbacks);
            let slow_sink: HookOutputSink = Arc::new(move |line: &str| {
                if after_cb.load(Ordering::SeqCst) {
                    late_cb.fetch_add(1, Ordering::SeqCst);
                }
                seen_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
                std::thread::sleep(Duration::from_millis(20));
            });

            let outcome = run_command_with_line_sink_with_drain_timeout(
                &repo.env_state,
                cmd,
                slow_sink,
                None,
                Some(Duration::from_secs(10)),
                Duration::from_millis(30),
            )
            .await
            .expect("bounded line sink command should return cleanly");

            after_return.store(true, Ordering::SeqCst);
            let count_at_return = seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();

            tokio::time::sleep(Duration::from_millis(120)).await;

            let count_after_wait = seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len();

            assert!(outcome.forward_timed_out);
            assert!(outcome.output.success);
            assert_eq!(outcome.output.stdout_lossy().lines().count(), 27);
            assert!(count_at_return < 27);
            assert_eq!(count_after_wait, count_at_return);
            assert_eq!(late_callbacks.load(Ordering::SeqCst), 0);
        });
    }

    #[test]
    fn stage_paths_rejects_bidirectional_file_directory_ancestor_conflicts_without_mutating_index()
    {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-10c-p101-df-conflict", true);
            repo.write_file("d", b"tracked file d\n");
            repo.write_file("dir_item/file.txt", b"tracked child 1\n");
            repo.write_file("dir_item/sub/other.txt", b"tracked child 2\n");
            repo.git_ok(&["add", "d", "dir_item/file.txt", "dir_item/sub/other.txt"]);
            repo.git_ok(&["commit", "-m", "chore: seed bidirectional d/f fixtures"]);

            // 方向 A：Index/HEAD 中已有文件 `d`，工作区替换为目录 `d/private.txt`
            fs::remove_file(repo.path().join("d")).expect("remove file d");
            repo.write_file("d/private.txt", b"new child under dir d\n");

            // 方向 B：Index/HEAD 中已有目录内文件 `dir_item/*`，工作区替换为普通文件 `dir_item`
            fs::remove_dir_all(repo.path().join("dir_item")).expect("remove dir_item");
            repo.write_file("dir_item", b"replacement regular file\n");

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open bidirectional df conflict repo");

            // 1. 仅请求暂存 `d/private.txt`（未选中祖先文件 `d`）必须被拒且绝不改写 Index
            let err_a = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["d/private.txt".to_string()],
                    operation_id: "op-df-dir-a-reject".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect_err(
                "staging child under tracked index file without selecting parent must fail",
            );
            assert_eq!(err_a.code, AppErrorCode::RepoConflict);
            let details_a = err_a.details.as_ref().expect("dir-a conflict details");
            assert_eq!(
                details_a.get("reason").and_then(serde_json::Value::as_str),
                Some("file_directory_ancestor_conflict")
            );
            assert_eq!(
                details_a
                    .get("direction")
                    .and_then(serde_json::Value::as_str),
                Some("ancestor_file_in_index")
            );
            assert_eq!(
                details_a.get("inHead").and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert!(repo
                .git_stdout(&["ls-files", "--", "d"])
                .lines()
                .any(|l| l == "d"));
            assert!(repo
                .git_stdout(&["ls-files", "--", "d/private.txt"])
                .trim()
                .is_empty());

            // 2. 仅请求暂存普通文件 `dir_item`（未选中 Index 子项 `dir_item/*`）必须被拒且绝不改写 Index
            let snap_cur = handle.latest_snapshot();
            let err_b = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["dir_item".to_string()],
                    operation_id: "op-df-dir-b-reject".to_string(),
                    expected_state_version: snap_cur.state_version,
                    expected_index_version: snap_cur.index_version,
                },
                None,
            )
            .await
            .expect_err(
                "staging file replacing tracked directory without selecting children must fail",
            );
            assert_eq!(err_b.code, AppErrorCode::RepoConflict);
            let details_b = err_b.details.as_ref().expect("dir-b conflict details");
            assert_eq!(
                details_b.get("reason").and_then(serde_json::Value::as_str),
                Some("file_directory_ancestor_conflict")
            );
            assert_eq!(
                details_b
                    .get("direction")
                    .and_then(serde_json::Value::as_str),
                Some("descendant_files_in_index")
            );
            assert_eq!(
                details_b
                    .get("totalConflictingCount")
                    .and_then(serde_json::Value::as_u64),
                Some(2)
            );
            assert!(repo
                .git_stdout(&["ls-files", "--", "dir_item/file.txt"])
                .lines()
                .any(|l| l == "dir_item/file.txt"));

            // 3. 显式同时选中冲突双方（`["d", "d/private.txt"]` 与 `["dir_item", "dir_item/file.txt", "dir_item/sub/other.txt"]`）允许正常暂存
            let snap_cur2 = handle.latest_snapshot();
            let snap_after_a = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["d".to_string(), "d/private.txt".to_string()],
                    operation_id: "op-df-dir-a-joint".to_string(),
                    expected_state_version: snap_cur2.state_version,
                    expected_index_version: snap_cur2.index_version,
                },
                None,
            )
            .await
            .expect("explicit joint staging of parent delete and child add must succeed");
            assert!(repo
                .git_stdout(&["ls-files", "--", "d/private.txt"])
                .lines()
                .any(|l| l == "d/private.txt"));

            let _snap_after_b = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec![
                        "dir_item".to_string(),
                        "dir_item/file.txt".to_string(),
                        "dir_item/sub/other.txt".to_string(),
                    ],
                    operation_id: "op-df-dir-b-joint".to_string(),
                    expected_state_version: snap_after_a.state_version,
                    expected_index_version: snap_after_a.index_version,
                },
                None,
            )
            .await
            .expect("explicit joint staging of file add and all child deletes must succeed");
            let index_dir_item = repo.git_stdout(&["ls-files", "--", "dir_item"]);
            assert_eq!(index_dir_item.trim(), "dir_item");
        });
    }

    #[test]
    fn unstage_paths_auto_pairs_renamed_entry_when_only_new_or_old_path_is_provided() {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-10f-p0n01-rename-pair", true);
            repo.write_file(
                "src/old_name.rs",
                b"pub fn greet() -> &'static str {\n    \"turret rename pair test\"\n}\n",
            );
            repo.git_ok(&["add", "src/old_name.rs"]);
            repo.git_ok(&["commit", "-m", "chore: add src/old_name.rs"]);

            // 暂存重命名 `src/old_name.rs` -> `src/new_name.rs`
            repo.git_ok(&["mv", "src/old_name.rs", "src/new_name.rs"]);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap1) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open rename pair repo");
            let renamed_entry = snap1
                .files
                .iter()
                .find(|f| f.repo_path == "src/new_name.rs")
                .expect("renamed entry must appear in snapshot");
            assert_eq!(renamed_entry.index_status, FileChangeStatus::Renamed);
            assert_eq!(renamed_entry.old_path.as_deref(), Some("src/old_name.rs"));

            // 1. 仅传入新路径：后端自动补全 `[old_path, new_path]` 撤销，绝不遗留孤立已暂存删除
            let snap_after_new_only = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["src/new_name.rs".to_string()],
                    operation_id: "op-unstage-rename-new-only".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect("unstaging rename by new path only must auto-pair old path");
            assert!(!snap_after_new_only.allowed_actions.has_staged_changes);
            assert!(repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .trim()
                .is_empty());
            assert!(repo.path().join("src/new_name.rs").is_file());

            // 2. 重新暂存重命名后仅传入旧路径：后端自动补全 `[old_path, new_path]` 撤销，绝不遗留孤立已暂存新增
            repo.git_ok(&["rm", "--cached", "src/old_name.rs"]);
            repo.git_ok(&["add", "src/new_name.rs"]);
            let snap2 = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh re-staged rename");
            let snap_after_old_only = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["src/old_name.rs".to_string()],
                    operation_id: "op-unstage-rename-old-only".to_string(),
                    expected_state_version: snap2.state_version,
                    expected_index_version: snap2.index_version,
                },
                None,
            )
            .await
            .expect("unstaging rename by old path only must auto-pair new path");
            assert!(!snap_after_old_only.allowed_actions.has_staged_changes);
            assert!(repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .trim()
                .is_empty());

            // 3. 校验去重保序辅助函数
            let pairs = vec![(b"a/old.rs".to_vec(), b"b/new.rs".to_vec())];
            let expanded = expand_unstage_paths_with_rename_pairs(
                vec![
                    b"keep.txt".to_vec(),
                    b"b/new.rs".to_vec(),
                    b"a/old.rs".to_vec(),
                    b"tail.txt".to_vec(),
                ],
                &pairs,
            );
            assert_eq!(
                expanded,
                vec![
                    b"keep.txt".to_vec(),
                    b"a/old.rs".to_vec(),
                    b"b/new.rs".to_vec(),
                    b"tail.txt".to_vec(),
                ]
            );
        });
    }

    #[test]
    fn commit_hook_output_sink_and_diagnostics_sanitize_env_and_header_secrets_on_success_and_failure(
    ) {
        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-10d-hook-sanitize", true);
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open hook sanitize repo");

            let pre_hook = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");

            // 1. 成功路径：Hook 向 stdout 与 stderr 输出环境变量与连字符头凭据，全部路径均必须脱敏
            fs::write(
                &pre_hook,
                "#!/bin/sh\necho \"OPENAI_API_KEY=sk-live-secret-11111\"\necho \"X-Api-Key: hdr-secret-22222\" >&2\nexit 0\n",
            )
            .expect("write succeeding secret-emitting pre-commit");
            platform::set_executable_permissions(&pre_hook).expect("chmod pre-commit");

            repo.write_file("hook_ok.txt", b"ok\n");
            let s0 = handle.refresh_snapshot(None).await.expect("refresh");
            let s1 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["hook_ok.txt".to_string()],
                    operation_id: "op-hook-san-stage-1".to_string(),
                    expected_state_version: s0.state_version,
                    expected_index_version: s0.index_version,
                },
                None,
            )
            .await
            .expect("stage hook_ok.txt");

            let ok_sink_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let ok_sink_cb = Arc::clone(&ok_sink_lines);
            let sink1: HookOutputSink = Arc::new(move |line: &str| {
                ok_sink_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });
            let ok_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject:
                        "chore: verify hook stdout sanitization OPENAI_API_KEY=sk-subj-secret-99999"
                            .to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-hook-san-commit-1".to_string(),
                    expected_state_version: s1.state_version,
                    expected_index_version: s1.index_version,
                },
                Some(sink1),
                None,
            )
            .await
            .expect("commit with succeeding hook should succeed");

            let ok_joined_sink = ok_sink_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            for text in [&ok_joined_sink, &ok_out.hook_stdout, &ok_out.hook_stderr] {
                assert!(!text.contains("sk-live-secret-11111"));
                assert!(!text.contains("hdr-secret-22222"));
                assert!(!text.contains("sk-subj-secret-99999"));
            }
            assert!(ok_out.hook_stdout.contains("[REDACTED]"));
            assert!(ok_out.hook_stderr.contains("[REDACTED]"));
            assert!(ok_joined_sink.contains("[REDACTED]"));

            // 直接校验仅 stdout 输出凭据时的失败诊断组装同样经过统一脱敏
            let stdout_only_detail = assemble_sanitized_hook_failure_detail(
                "",
                "OPENAI_API_KEY=sk-stdout-only-55555\nX-Api-Key: hdr-stdout-only-66666\n",
            )
            .expect("stdout-only hook diagnostic must be preserved after sanitization");
            assert!(!stdout_only_detail.contains("sk-stdout-only-55555"));
            assert!(!stdout_only_detail.contains("hdr-stdout-only-66666"));
            assert!(stdout_only_detail.contains("[REDACTED]"));

            // 2. 失败路径：Hook 输出敏感环境变量与连字符认证头后非零退出，实时回调与 AppError 均必须脱敏
            fs::write(
                &pre_hook,
                "#!/bin/sh\necho \"OPENAI_API_KEY_PROD=sk-fail-secret-33333\" >&2\necho \"X-Api-Key: hdr-fail-secret-44444\" >&2\nexit 1\n",
            )
            .expect("write failing secret-emitting pre-commit");
            platform::set_executable_permissions(&pre_hook).expect("chmod failing pre-commit");

            repo.write_file("hook_fail.txt", b"fail\n");
            let s2 = handle.refresh_snapshot(None).await.expect("refresh 2");
            let s3 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["hook_fail.txt".to_string()],
                    operation_id: "op-hook-san-stage-2".to_string(),
                    expected_state_version: s2.state_version,
                    expected_index_version: s2.index_version,
                },
                None,
            )
            .await
            .expect("stage hook_fail.txt");

            let fail_sink_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let fail_sink_cb = Arc::clone(&fail_sink_lines);
            let sink2: HookOutputSink = Arc::new(move |line: &str| {
                fail_sink_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });
            let fail_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "chore: verify hook output sanitization on failure".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-hook-san-commit-2".to_string(),
                    expected_state_version: s3.state_version,
                    expected_index_version: s3.index_version,
                },
                Some(sink2),
                None,
            )
            .await
            .expect_err("commit with failing hook must return HookFailed");

            assert_eq!(fail_err.code, AppErrorCode::HookFailed);
            let fail_joined_sink = fail_sink_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            let err_stderr = fail_err
                .details
                .as_ref()
                .and_then(|d| d.get("stderr"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            for text in [&fail_joined_sink, fail_err.message.as_str(), err_stderr] {
                assert!(!text.contains("sk-fail-secret-33333"));
                assert!(!text.contains("hdr-fail-secret-44444"));
            }
            assert!(fail_err.message.contains("[REDACTED]"));
            assert!(err_stderr.contains("[REDACTED]"));
            assert!(fail_joined_sink.contains("[REDACTED]"));
        });
    }

    #[test]
    fn commit_hook_stream_and_diagnostics_redact_shared_key_colon_headers_idempotently() {
        // 1. 直接验证 Hook 脱敏入口对 SharedKey 含冒号多词元值及自定义连字符敏感头的 1/2/3 轮严格幂等性
        let direct_samples = [
            (
                "X-Auth-Token: SharedKey demo:YWJjZA==",
                "X-Auth-Token: [REDACTED]",
            ),
            (
                "Authorization: SharedKey account:YWJjZA==",
                "Authorization: [REDACTED]",
            ),
            (
                "X-Custom-Secret: CustomScheme svc:c2VjcmV0PQ==",
                "X-Custom-Secret: [REDACTED]",
            ),
            (
                "X-Service-Credential: SharedKeyLite acct:YWJjZA== extra_part",
                "X-Service-Credential: [REDACTED]",
            ),
            (
                "X-Custom-Key: MyScheme kid:a2V5X3ZhbA==",
                "X-Custom-Key: [REDACTED]",
            ),
            (
                "X-Service-Auth: SharedKey tenant:YXV0aF92YWw=",
                "X-Service-Auth: [REDACTED]",
            ),
        ];
        for (raw, expected) in direct_samples {
            let p1 = sanitize_hook_diagnostic(raw);
            let p2 = sanitize_hook_diagnostic(&p1);
            let p3 = sanitize_hook_diagnostic(&p2);
            assert_eq!(
                p1, expected,
                "hook diagnostic redaction mismatch for {raw:?}"
            );
            assert_eq!(
                p2, p1,
                "hook diagnostic 2nd pass must be idempotent for {raw:?}"
            );
            assert_eq!(
                p3, p1,
                "hook diagnostic 3rd pass must be idempotent for {raw:?}"
            );
        }

        let rt = build_test_rt();
        rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p0-06-sharedkey-hook", true);
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open sharedkey hook repo");

            let pre_hook = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");

            let leaked_fragments = [
                "demo:YWJjZA==",
                "account:YWJjZA==",
                "YWJjZA==",
                "demo:",
                "account:",
                "c2VjcmV0PQ==",
                "extra_part",
                "a2V5X3ZhbA==",
            ];

            // 2. 成功路径（含分片写入与无末尾换行尾行）：实时 Hook 输出流与 CommitOutcome 均完整脱敏且 1/2/3 轮幂等
            fs::write(
                &pre_hook,
                concat!(
                    "#!/bin/sh\n",
                    "printf 'X-Auth-Token: SharedKey '\n",
                    "printf 'demo:YWJjZA==\\n'\n",
                    "echo 'Authorization: SharedKey account:YWJjZA==' >&2\n",
                    "echo 'X-Custom-Secret: CustomScheme svc:c2VjcmV0PQ==' >&2\n",
                    "printf 'X-Service-Credential: SharedKeyLite acct:YWJjZA== extra_part' >&2\n",
                    "exit 0\n",
                ),
            )
            .expect("write succeeding sharedkey pre-commit hook");
            platform::set_executable_permissions(&pre_hook).expect("chmod pre-commit");

            repo.write_file("sharedkey_ok.txt", b"ok\n");
            let s0 = handle.refresh_snapshot(None).await.expect("refresh ok");
            let s1 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["sharedkey_ok.txt".to_string()],
                    operation_id: "op-p0-06-stage-ok".to_string(),
                    expected_state_version: s0.state_version,
                    expected_index_version: s0.index_version,
                },
                None,
            )
            .await
            .expect("stage sharedkey_ok.txt");

            let ok_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let ok_lines_cb = Arc::clone(&ok_lines);
            let ok_sink: HookOutputSink = Arc::new(move |line: &str| {
                ok_lines_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });

            let ok_outcome = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "chore: verify colon-header hook stream redaction".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p0-06-commit-ok".to_string(),
                    expected_state_version: s1.state_version,
                    expected_index_version: s1.index_version,
                },
                Some(ok_sink),
                None,
            )
            .await
            .expect("commit with succeeding sharedkey hook must succeed");

            let ok_stream_joined = ok_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            for surface in [
                ok_stream_joined.as_str(),
                ok_outcome.hook_stdout.as_str(),
                ok_outcome.hook_stderr.as_str(),
            ] {
                for secret in leaked_fragments {
                    assert!(
                        !surface.contains(secret),
                        "SharedKey secret fragment {secret:?} leaked in success surface: {surface:?}"
                    );
                }
                let r2 = sanitize_hook_diagnostic(surface);
                let r3 = sanitize_hook_diagnostic(&r2);
                assert_eq!(r2, surface, "2nd pass must be idempotent on success surface");
                assert_eq!(r3, surface, "3rd pass must be idempotent on success surface");
            }
            assert!(ok_stream_joined.contains("X-Auth-Token: [REDACTED]"));
            assert!(ok_stream_joined.contains("Authorization: [REDACTED]"));
            assert!(ok_stream_joined.contains("X-Custom-Secret: [REDACTED]"));
            assert!(ok_stream_joined.contains("X-Service-Credential: [REDACTED]"));

            // 3. 失败路径：实时回调、AppError.message 与 AppError.details.stderr 全部完整脱敏且 1/2/3 轮幂等
            fs::write(
                &pre_hook,
                concat!(
                    "#!/bin/sh\n",
                    "echo 'X-Auth-Token: SharedKey demo:YWJjZA==' >&2\n",
                    "echo 'Authorization: SharedKey account:YWJjZA==' >&2\n",
                    "echo 'X-Custom-Key: MyScheme kid:a2V5X3ZhbA==' >&2\n",
                    "exit 1\n",
                ),
            )
            .expect("write failing sharedkey pre-commit hook");
            platform::set_executable_permissions(&pre_hook).expect("chmod failing pre-commit");

            repo.write_file("sharedkey_fail.txt", b"fail\n");
            let s2 = handle.refresh_snapshot(None).await.expect("refresh fail");
            let s3 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["sharedkey_fail.txt".to_string()],
                    operation_id: "op-p0-06-stage-fail".to_string(),
                    expected_state_version: s2.state_version,
                    expected_index_version: s2.index_version,
                },
                None,
            )
            .await
            .expect("stage sharedkey_fail.txt");

            let fail_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let fail_lines_cb = Arc::clone(&fail_lines);
            let fail_sink: HookOutputSink = Arc::new(move |line: &str| {
                fail_lines_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });

            let fail_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "chore: verify colon-header hook failure redaction".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p0-06-commit-fail".to_string(),
                    expected_state_version: s3.state_version,
                    expected_index_version: s3.index_version,
                },
                Some(fail_sink),
                None,
            )
            .await
            .expect_err("failing sharedkey hook must return HookFailed");

            assert_eq!(fail_err.code, AppErrorCode::HookFailed);
            let fail_stream_joined = fail_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            let fail_err_stderr = fail_err
                .details
                .as_ref()
                .and_then(|d| d.get("stderr"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            for surface in [
                fail_stream_joined.as_str(),
                fail_err.message.as_str(),
                fail_err_stderr,
            ] {
                for secret in leaked_fragments {
                    assert!(
                        !surface.contains(secret),
                        "SharedKey secret fragment {secret:?} leaked in failure surface: {surface:?}"
                    );
                }
                let r2 = sanitize_hook_diagnostic(surface);
                let r3 = sanitize_hook_diagnostic(&r2);
                assert_eq!(r2, surface, "2nd pass must be idempotent on failure surface");
                assert_eq!(r3, surface, "3rd pass must be idempotent on failure surface");
            }
            assert!(fail_stream_joined.contains("X-Auth-Token: [REDACTED]"));
            assert!(fail_stream_joined.contains("Authorization: [REDACTED]"));
            assert!(fail_stream_joined.contains("X-Custom-Key: [REDACTED]"));
            assert!(fail_err_stderr.contains("X-Auth-Token: [REDACTED]"));
            assert!(fail_err_stderr.contains("Authorization: [REDACTED]"));
            assert!(fail_err_stderr.contains("X-Custom-Key: [REDACTED]"));
        });
    }

    #[test]
    fn run_command_with_stdin_file_terminates_early_exit_orphan_and_protects_post_reap_pgid_member()
    {
        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        async fn wait_pid_file_async(path: &Path, label: &str) -> u32 {
            for _ in 0..200 {
                if let Ok(text) = fs::read_to_string(path) {
                    if let Ok(parsed) = text.trim().parse::<u32>() {
                        if parsed > 1 {
                            return parsed;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            panic!("{label} pid file not written in time: {}", path.display());
        }

        async fn wait_process_exited_async(pid: u32, label: &str) {
            for _ in 0..200 {
                if !platform::is_process_alive(pid) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{label} pid {pid} did not exit in time");
        }

        async fn cleanup_pgid_and_wait_async(pgid: u32, target_pid: u32) {
            let _ = platform::terminate_process_tree_step(pgid, true);
            for _ in 0..60 {
                if !platform::is_process_alive(target_pid) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }

        let rt = build_test_rt();
        rt.block_on(async {
            let tmp_dir = ExclusiveTempDir::new_or_panic("turret-cli-writer-prereap-p002");
            let env_state = EnvFixState::new();
            let stdin_path = tmp_dir.path().join("stdin.txt");
            fs::write(&stdin_path, b"stdin-payload\n").expect("write stdin payload");

            // 1. 正例：run_command_with_stdin_file 根进程派生孤儿（持管）并提前退出 ->
            //    wait_tokio_child 精确锁定回收前上界 -> 取消/排流终止时可靠清理孤儿（不再漏杀或返回 ExitUnconfirmed）
            let owned_root_file = tmp_dir.path().join("owned_root.pid");
            let owned_orphan_file = tmp_dir.path().join("owned_orphan.pid");
            let owned_root_str = owned_root_file.to_string_lossy().into_owned();
            let owned_orphan_str = owned_orphan_file.to_string_lossy().into_owned();
            let mut owned_cmd = std::process::Command::new("/bin/sh");
            owned_cmd.args([
                "-c",
                "printf '%s\\n' \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 sleep 15 & pid=$!; \
                 printf '%s\\n' \"$pid\" > \"$2.tmp\"; mv \"$2.tmp\" \"$2\"; \
                 sleep 0.03; exit 0",
                "_",
                &owned_root_str,
                &owned_orphan_str,
            ]);
            let owned_stdin = fs::File::open(&stdin_path).expect("open owned stdin");
            let owned_cancel = CancellationToken::new();
            let owned_cancel_task = owned_cancel.clone();
            let owned_env = env_state.clone();
            let owned_task = tokio::spawn(async move {
                run_command_with_stdin_file(
                    &owned_env,
                    owned_cmd,
                    owned_stdin,
                    Some(&owned_cancel_task),
                    Some(Duration::from_secs(10)),
                )
                .await
            });

            let owned_root_pid = wait_pid_file_async(&owned_root_file, "writer owned root").await;
            let owned_orphan_pid =
                wait_pid_file_async(&owned_orphan_file, "writer owned orphan").await;
            wait_process_exited_async(owned_root_pid, "writer owned root").await;
            assert!(
                platform::is_process_alive(owned_orphan_pid),
                "early-exit orphan pid {owned_orphan_pid} should still hold pipes before cancel"
            );

            owned_cancel.cancel();
            let owned_res = owned_task.await.expect("join owned cli_writer task");
            if platform::is_process_alive(owned_orphan_pid) {
                cleanup_pgid_and_wait_async(owned_root_pid, owned_orphan_pid).await;
                panic!(
                    "early-exit orphan pid {owned_orphan_pid} leaked after run_command_with_stdin_file cancellation: {owned_res:?}"
                );
            }
            let owned_out = owned_res
                .expect("early-exit orphan must be cleaned cleanly without ExitUnconfirmed");
            assert!(
                owned_out.cancelled || owned_out.timed_out,
                "expected cancelled or timed_out output after early-exit orphan cleanup"
            );

            // 2. 反例：根进程提前退出并经 wait_tokio_child 锁定回收前上界 T_reap 后，
            //    新成员严格晚于 T_reap 以同 PGID 无令牌启动 -> 取消进入终止流程时绝不可误杀新成员
            let post_root_file = tmp_dir.path().join("post_root.pid");
            let post_trigger_file = tmp_dir.path().join("post_late.trigger");
            let post_late_file = tmp_dir.path().join("post_late.pid");
            let post_relay_file = tmp_dir.path().join("post_relay.pid");
            let post_root_str = post_root_file.to_string_lossy().into_owned();
            let post_trigger_str = post_trigger_file.to_string_lossy().into_owned();
            let post_late_str = post_late_file.to_string_lossy().into_owned();
            let post_relay_str = post_relay_file.to_string_lossy().into_owned();

            let mut post_cmd = std::process::Command::new("/bin/sh");
            post_cmd.args([
                "-c",
                "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
                 printf '%s\\n' \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
                 (while [ ! -f \"$2\" ]; do sleep 0.01; done; \
                  sleep 15 & lpid=$!; \
                  printf '%s\\n' \"$lpid\" > \"$3.tmp\"; mv \"$3.tmp\" \"$3\") & \
                 rpid=$!; \
                 printf '%s\\n' \"$rpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\"; \
                 sleep 0.03; exit 0",
                "_",
                &post_root_str,
                &post_trigger_str,
                &post_late_str,
                &post_relay_str,
            ]);
            let post_stdin = fs::File::open(&stdin_path).expect("open post-reap stdin");
            let post_cancel = CancellationToken::new();
            let post_cancel_task = post_cancel.clone();
            let post_env = env_state.clone();
            let post_task = tokio::spawn(async move {
                run_command_with_stdin_file(
                    &post_env,
                    post_cmd,
                    post_stdin,
                    Some(&post_cancel_task),
                    Some(Duration::from_secs(10)),
                )
                .await
            });

            let post_root_pid = wait_pid_file_async(&post_root_file, "writer post root").await;
            let post_relay_pid = wait_pid_file_async(&post_relay_file, "writer post relay").await;
            wait_process_exited_async(post_root_pid, "writer post root").await;

            // 严格跨越回收时刻 T_reap 后再派生同 PGID 新成员
            tokio::time::sleep(Duration::from_millis(60)).await;
            fs::write(&post_trigger_file, b"go\n").expect("trigger late member");
            let late_pid = wait_pid_file_async(&post_late_file, "writer post late member").await;
            wait_process_exited_async(post_relay_pid, "writer post relay").await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                platform::is_process_alive(late_pid),
                "post-reap late member pid {late_pid} should be alive before cancellation"
            );

            post_cancel.cancel();
            let post_res = post_task.await.expect("join post-reap cli_writer task");
            let still_alive = platform::is_process_alive(late_pid);
            cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
            assert!(
                still_alive,
                "post-reap same-PGID member pid {late_pid} must NOT be killed by run_command_with_stdin_file"
            );
            let err = post_res.expect_err(
                "run_command_with_stdin_file must fail with ExitUnconfirmed when post-reap PGID member remains alive",
            );
            assert!(
                err.message.contains("Failed to terminate process tree"),
                "unexpected error message: {}",
                err.message
            );
        });
    }
}
