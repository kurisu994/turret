//! Git CLI 串行写引擎：路径安全校验、暂存/撤暂存、提交（含 Amend 与 Hook 实时输出脱敏）、仓库初始化、克隆流式进度与取消清理、头部建分支与状态机退出操作

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{mpsc, watch, Notify};

use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState, ProcessRunner};
use crate::git::reader::{self, IndexFingerprint};
use crate::git::state::{self, OperationExitAction, RepoStateProbe, StateAction};
use crate::ipc::{
    sanitize_diagnostic, validate_clone_request, validate_clone_stream_frame, AppError,
    CloneCancelRequest, CloneCancelResponse, CloneCleanupStatus, ClonePhase,
    CloneProgressStreamAccumulator, CloneRepoRequest, CloneRepoResponse, CloneStreamFrame,
    CloneTerminalKind, CommitRequest, FileChangeStatus, HeadKind, InitRepoRequest,
    InitRepoResponse, RepoOperationKind, RepoSnapshot, StagePathsRequest, SyncAuthMode,
    UnstagePathsRequest, MAX_JS_SAFE_INT,
};
use crate::platform::{self, AuthMode, ExclusiveTempDir, PathResolutionMode, PlatformTarget};
use crate::repo_manager::{
    derive_repo_id, resolve_canonical_repo_paths, RepoHandle, RepoManager, WriteContext,
    WriteOpRequest,
};

/// 常规本地 Git 写命令超时上限（30 秒）
const WRITE_GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// `git commit`（可能运行本地 pre-commit / commit-msg Hook）超时上限（120 秒）
const COMMIT_GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// 引用名格式校验与只读辅助查询超时上限（10 秒）
const AUX_GIT_TIMEOUT: Duration = Duration::from_secs(10);

/// `git clone` 远端传输超时上限（30 分钟，防止失控任务永久占用目标路径锁）
const CLONE_GIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 进程树优雅退出宽限期与强杀确认超时（与 `env_fix` 保持一致）
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);
const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Hook 实时输出轮询间隔、有界队列容量与超时强停回收窗口
const HOOK_STREAM_POLL_INTERVAL: Duration = Duration::from_millis(10);
const HOOK_LINE_QUEUE_CAPACITY: usize = 1_024;
const FORWARD_ABORT_RECLAIM_TIMEOUT: Duration = Duration::from_millis(100);

/// 克隆子进程 stderr/stdout 有界诊断尾部容量上限（64 KiB，彻底消除长克隆无限内存增长）
const MAX_CLONE_DIAGNOSTIC_TAIL_BYTES: usize = 64 * 1024;

/// 克隆进度解析未断行单行分片安全上限（16 KiB，防止无 `\r`/`\n` 超长输出撑爆内存）
const MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES: usize = 16 * 1024;

/// 克隆独占暂存目录归属标记文件名（仅存在于暂存包装目录顶层，绝不进入目标仓库工作区）
const CLONE_OWNER_MARKER_FILE: &str = ".turret-clone-owner";

/// 克隆终态记录与提前取消记录有界记忆表容量上限及提前取消存活期
const MAX_BOUNDED_CLONE_TERMINAL_RECORDS: usize = 512;
const MAX_BOUNDED_EARLY_CLONE_CANCELS: usize = 512;
const EARLY_CLONE_CANCEL_TTL: Duration = Duration::from_secs(60);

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

            // 提交（含 --amend）属于用户主动前台写操作，使用 ForegroundInteractive 完整继承仓库 GPG/SSH 签名与系统 Askpass，
            // 同时通过 `-F` 与 `core.editor=true` 禁止拉起交互式编辑器挂起
            let mut cmd = build_write_git_command_with_auth(
                &runner,
                &ctx,
                &args,
                true,
                AuthMode::ForegroundInteractive,
            );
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
        // 统一复用 git::reader 的 Amend 禁止态判定，确保 cherry-pick/revert/rebase/merge/bisect 与冲突态和 get_amend_baseline 100% 一致
        return reader::check_amend_allowed(
            &probe.paths.git_dir,
            probe.head_kind,
            probe.head_oid.as_deref(),
            probe.operation_kind,
            probe.conflict_count > 0,
        )
        .map_err(reader::AmendBlockReason::into_app_error);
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

/// 构造绑定已验证仓库规范身份（`GIT_DIR`、`GIT_WORK_TREE` 与适用时的 `GIT_COMMON_DIR`）的写引擎 Git 命令（后台非交互默认策略）
fn build_write_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
) -> std::process::Command {
    build_write_git_command_with_auth(
        runner,
        ctx,
        args,
        non_interactive_editor,
        AuthMode::BackgroundNonInteractive,
    )
}

/// 构造绑定已验证仓库规范身份且可显式指定前后台认证/签名策略的写引擎 Git 命令
fn build_write_git_command_with_auth(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    non_interactive_editor: bool,
    auth_mode: AuthMode,
) -> std::process::Command {
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        auth_mode,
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

// ============================================================================
// M1.1（11A.3）：仓库初始化（init_repo）、流式克隆（clone_repo）与整树取消清理（cancel_clone）
// ============================================================================

static NEXT_CLONE_STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

fn lock_std_mutex<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 剥离 Windows 扩展长度前缀 `\\?\` / `\\?\UNC\`（纯字符串处理，零平台条件编译）
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc_rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// 将路径规范化为跨平台可比对的正斜杠路径字符串
fn normalize_canonical_path_string(path: &Path) -> String {
    let cleaned = strip_windows_verbatim_prefix(path);
    platform::normalize_os_path(&cleaned.to_string_lossy(), platform::current_platform()).git_path
}

/// 判断给定目录是否形如裸 Git 仓库或 Git 管理区（同时包含 `HEAD` 文件、`objects` 目录及 `refs`/`reftable` 目录）
fn is_bare_git_repo_dir(dir: &Path) -> bool {
    let head_path = dir.join("HEAD");
    if !head_path.is_file() || !dir.join("objects").is_dir() {
        return false;
    }
    if !(dir.join("refs").is_dir() || dir.join("reftable").is_dir()) {
        return false;
    }
    if dir.join("config").is_file() {
        return true;
    }
    fs::read(&head_path).is_ok_and(|raw| {
        let trimmed = raw.trim_ascii();
        trimmed.starts_with(b"ref:")
            || ((trimmed.len() == 40 || trimmed.len() == 64)
                && trimmed.iter().all(u8::is_ascii_hexdigit))
    })
}

/// 校验最近存在的规范祖先及其全部父级均不位于任何裸仓库或 `.git` 管理目录内（任何建目录动作之前必检）
fn ensure_no_bare_repo_or_git_metadata_in_ancestors(
    existing_canonical_dir: &Path,
) -> Result<(), AppError> {
    for ancestor in existing_canonical_dir.ancestors() {
        for comp in ancestor.components() {
            if let Component::Normal(seg) = comp {
                if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                    return Err(AppError::invalid_input(
                        "Target parent directory resolves inside a .git metadata directory",
                    ));
                }
            }
        }
        if is_bare_git_repo_dir(ancestor) {
            return Err(AppError::invalid_input(format!(
                "Target path resides inside a bare Git repository or Git metadata directory '{}'",
                ancestor.display()
            )));
        }
    }
    Ok(())
}

/// 按实际文件系统大小写语义构造目标路径互斥键（不区分大小写卷统一折叠大小写，大小写敏感卷保持精确区分）
fn build_target_mutex_key(
    canonical_parent: &Path,
    leaf_name: &str,
    case_sensitive: bool,
) -> String {
    let parent_norm = normalize_canonical_path_string(canonical_parent);
    let raw_key = format!("{parent_norm}\0{leaf_name}");
    if case_sensitive {
        raw_key
    } else {
        raw_key.to_lowercase()
    }
}

/// 规范化目标路径全局互斥表（按规范父目录 + 叶子名键防并发初始化/克隆同一目标）
fn shared_target_path_locks() -> &'static StdMutex<HashMap<String, String>> {
    static LOCKS: OnceLock<StdMutex<HashMap<String, String>>> = OnceLock::new();
    LOCKS.get_or_init(|| StdMutex::new(HashMap::new()))
}

#[derive(Debug)]
struct TargetPathMutexGuard {
    key: String,
    operation_id: String,
}

impl TargetPathMutexGuard {
    fn try_acquire(
        key: String,
        operation_id: &str,
        display_target: &Path,
    ) -> Result<Self, AppError> {
        let mut locks = lock_std_mutex(shared_target_path_locks());
        if let Some(holder_op) = locks.get(&key) {
            return Err(AppError::repo_conflict(
                format!(
                    "Target path '{}' is already locked by active operation '{holder_op}'",
                    display_target.display()
                ),
                Some(operation_id.to_string()),
                None,
                None,
            ));
        }
        locks.insert(key.clone(), operation_id.to_string());
        Ok(Self {
            key,
            operation_id: operation_id.to_string(),
        })
    }
}

impl Drop for TargetPathMutexGuard {
    fn drop(&mut self) {
        let mut locks = lock_std_mutex(shared_target_path_locks());
        if locks.get(&self.key).map(String::as_str) == Some(self.operation_id.as_str()) {
            locks.remove(&self.key);
        }
    }
}

/// 克隆操作结束后的清理终态摘要（供活跃取消与重复取消幂等查询共享）
#[derive(Debug, Clone, PartialEq, Eq)]
struct CloneTerminalOutcome {
    cleanup_status: CloneCleanupStatus,
    retained_temp_path: Option<String>,
}

/// 克隆任务在全局注册表中的状态机阶段（保证取消、失败与交付严格互斥）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloneSessionPhase {
    /// 可取消阶段（Preparing / 传输 / Verifying）
    Cancellable,
    /// 已在注册表锁内锁定唯一终态为 Cancelled，正在终止进程树并执行半成品安全清理
    Cancelling,
    /// 已在注册表锁内锁定唯一终态为 Failed，正在终止进程树并清理半成品（禁止继续受理取消）
    Failing,
    /// 已进入不可逆交付阶段（原子无覆盖 rename 与仓库登记），后续取消一律返回 `already_terminal: true`
    Delivering,
}

/// 清理阶段前在注册表锁内锁定的唯一终态裁决
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloneFailureOrCancelAdjudication {
    /// 已锁定唯一终态为 Failed（后续 `cancel_clone` 一律拒收）
    LockedFailed,
    /// 在锁定 Failed 前已被受理取消，唯一终态必须为 Cancelled
    AlreadyCancelled,
}

struct CloneActiveEntry {
    generation: u64,
    phase: CloneSessionPhase,
    cancel_token: CancellationToken,
    terminal_tx: watch::Sender<Option<CloneTerminalOutcome>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CloneTerminalRecord {
    generation: u64,
    outcome: CloneTerminalOutcome,
}

#[derive(Default)]
struct CloneRegistryState {
    next_generation: u64,
    active: HashMap<String, CloneActiveEntry>,
    terminal_order: VecDeque<(String, u64)>,
    terminal_records: HashMap<String, CloneTerminalRecord>,
    early_cancel_order: VecDeque<String>,
    early_cancelled: HashMap<String, Instant>,
}

impl CloneRegistryState {
    fn prune_expired_early_cancels(&mut self, now: Instant) {
        while let Some(front) = self.early_cancel_order.front() {
            let expired = self
                .early_cancelled
                .get(front)
                .is_none_or(|ts| now.saturating_duration_since(*ts) >= EARLY_CLONE_CANCEL_TTL);
            if expired {
                if let Some(id) = self.early_cancel_order.pop_front() {
                    self.early_cancelled.remove(&id);
                }
            } else {
                break;
            }
        }
    }

    fn record_early_cancel(&mut self, operation_id: &str) {
        let now = Instant::now();
        self.prune_expired_early_cancels(now);
        if self.early_cancelled.contains_key(operation_id) {
            self.early_cancel_order.retain(|id| id != operation_id);
        } else {
            while self.early_cancelled.len() >= MAX_BOUNDED_EARLY_CLONE_CANCELS {
                if let Some(oldest) = self.early_cancel_order.pop_front() {
                    self.early_cancelled.remove(&oldest);
                } else {
                    break;
                }
            }
        }
        self.early_cancel_order.push_back(operation_id.to_string());
        self.early_cancelled.insert(operation_id.to_string(), now);
    }

    fn take_early_cancel(&mut self, operation_id: &str) -> bool {
        let now = Instant::now();
        self.prune_expired_early_cancels(now);
        if self.early_cancelled.remove(operation_id).is_some() {
            self.early_cancel_order.retain(|id| id != operation_id);
            true
        } else {
            false
        }
    }

    fn record_terminal(
        &mut self,
        operation_id: &str,
        generation: u64,
        outcome: CloneTerminalOutcome,
    ) {
        if self
            .active
            .get(operation_id)
            .is_some_and(|entry| entry.generation == generation)
        {
            if let Some(entry) = self.active.remove(operation_id) {
                let _ = entry.terminal_tx.send(Some(outcome.clone()));
            }
        }
        // 同步移除该 operation_id 的旧 FIFO 队列项，彻底消除复用 ID 时新终态被旧队列项提前淘汰的缺陷
        self.terminal_order.retain(|(id, _)| id != operation_id);
        while self.terminal_records.len() >= MAX_BOUNDED_CLONE_TERMINAL_RECORDS
            && !self.terminal_records.contains_key(operation_id)
        {
            if let Some((oldest_id, oldest_gen)) = self.terminal_order.pop_front() {
                if self
                    .terminal_records
                    .get(&oldest_id)
                    .is_some_and(|rec| rec.generation == oldest_gen)
                {
                    self.terminal_records.remove(&oldest_id);
                }
            } else {
                break;
            }
        }
        self.terminal_order
            .push_back((operation_id.to_string(), generation));
        self.terminal_records.insert(
            operation_id.to_string(),
            CloneTerminalRecord {
                generation,
                outcome,
            },
        );
    }
}

fn shared_clone_registry() -> &'static StdMutex<CloneRegistryState> {
    static REGISTRY: OnceLock<StdMutex<CloneRegistryState>> = OnceLock::new();
    REGISTRY.get_or_init(|| StdMutex::new(CloneRegistryState::default()))
}

struct CloneSessionRegistrationGuard {
    operation_id: String,
    generation: u64,
    retained_path_fallback: Option<String>,
    finalized: bool,
}

impl CloneSessionRegistrationGuard {
    /// 在首次异步等待之前同步登记克隆会话，并消费可能先到达的有界提前取消记录
    fn register(operation_id: &str) -> Result<(Self, CancellationToken, bool), AppError> {
        let mut reg = lock_std_mutex(shared_clone_registry());
        if reg.active.contains_key(operation_id) {
            return Err(AppError::invalid_input(format!(
                "Clone operation_id '{operation_id}' is already active"
            )));
        }
        // 复用既有 operation_id 时同步移除旧终态与旧 FIFO 项，避免新代次被旧 FIFO 提前淘汰
        reg.terminal_records.remove(operation_id);
        reg.terminal_order.retain(|(id, _)| id != operation_id);

        reg.next_generation = reg.next_generation.saturating_add(1);
        let generation = reg.next_generation;
        let pre_cancelled = reg.take_early_cancel(operation_id);
        let cancel_token = CancellationToken::new();
        let phase = if pre_cancelled {
            cancel_token.cancel();
            CloneSessionPhase::Cancelling
        } else {
            CloneSessionPhase::Cancellable
        };
        let (terminal_tx, _rx) = watch::channel(None);
        reg.active.insert(
            operation_id.to_string(),
            CloneActiveEntry {
                generation,
                phase,
                cancel_token: cancel_token.clone(),
                terminal_tx,
            },
        );
        Ok((
            Self {
                operation_id: operation_id.to_string(),
                generation,
                retained_path_fallback: None,
                finalized: false,
            },
            cancel_token,
            pre_cancelled,
        ))
    }

    fn set_retained_path_fallback(&mut self, path: Option<String>) {
        self.retained_path_fallback = path;
    }

    /// 原子尝试从 `Cancellable` 切换至 `Delivering`：仅未收到取消请求时返回 `true`
    fn try_enter_delivering(&self) -> bool {
        let mut reg = lock_std_mutex(shared_clone_registry());
        let Some(entry) = reg.active.get_mut(&self.operation_id) else {
            return false;
        };
        if entry.generation == self.generation
            && entry.phase == CloneSessionPhase::Cancellable
            && !entry.cancel_token.is_cancelled()
        {
            entry.phase = CloneSessionPhase::Delivering;
            true
        } else {
            false
        }
    }

    /// 在同一注册表锁内原子裁决进入 `Failing` 还是遵循已受理的 `Cancelling`，
    /// 彻底消除失败清理期间 `cancel_clone` 误返回 `accepted=true` 的竞态。
    fn lock_failed_or_cancelled(
        &self,
        git_reported_cancelled: bool,
    ) -> CloneFailureOrCancelAdjudication {
        let mut reg = lock_std_mutex(shared_clone_registry());
        let Some(entry) = reg.active.get_mut(&self.operation_id) else {
            return if git_reported_cancelled {
                CloneFailureOrCancelAdjudication::AlreadyCancelled
            } else {
                CloneFailureOrCancelAdjudication::LockedFailed
            };
        };
        if entry.generation != self.generation {
            return CloneFailureOrCancelAdjudication::LockedFailed;
        }
        match entry.phase {
            CloneSessionPhase::Cancelling => CloneFailureOrCancelAdjudication::AlreadyCancelled,
            CloneSessionPhase::Cancellable => {
                if git_reported_cancelled || entry.cancel_token.is_cancelled() {
                    entry.phase = CloneSessionPhase::Cancelling;
                    CloneFailureOrCancelAdjudication::AlreadyCancelled
                } else {
                    entry.phase = CloneSessionPhase::Failing;
                    CloneFailureOrCancelAdjudication::LockedFailed
                }
            }
            CloneSessionPhase::Failing => CloneFailureOrCancelAdjudication::LockedFailed,
            CloneSessionPhase::Delivering => {
                entry.phase = CloneSessionPhase::Failing;
                CloneFailureOrCancelAdjudication::LockedFailed
            }
        }
    }

    fn is_cancelling_or_cancelled(&self) -> bool {
        let reg = lock_std_mutex(shared_clone_registry());
        reg.active.get(&self.operation_id).is_some_and(|entry| {
            entry.generation == self.generation
                && (entry.phase == CloneSessionPhase::Cancelling
                    || entry.cancel_token.is_cancelled())
        })
    }

    fn finish(&mut self, outcome: CloneTerminalOutcome) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        let mut reg = lock_std_mutex(shared_clone_registry());
        reg.record_terminal(&self.operation_id, self.generation, outcome);
    }
}

impl Drop for CloneSessionRegistrationGuard {
    fn drop(&mut self) {
        if !self.finalized {
            self.finalized = true;
            let fallback_status = if self.retained_path_fallback.is_some() {
                CloneCleanupStatus::RetainedUncertain
            } else {
                CloneCleanupStatus::NotNeeded
            };
            let mut reg = lock_std_mutex(shared_clone_registry());
            reg.record_terminal(
                &self.operation_id,
                self.generation,
                CloneTerminalOutcome {
                    cleanup_status: fallback_status,
                    retained_temp_path: self.retained_path_fallback.clone(),
                },
            );
        }
    }
}

/// 解析并校验后的初始化/克隆目标路径结构
#[derive(Debug, Clone)]
struct ResolvedRepoTarget {
    target_path: PathBuf,
    canonical_parent: PathBuf,
    canonical_existing_ancestor: PathBuf,
    parent_exists: bool,
    leaf_name: String,
    mutex_key: String,
}

/// 校验并规范化仓库初始化/克隆目标路径：
/// - 非空校验使用 `trim()`，真正的路径解析、互斥键与磁盘操作原样保留原始路径（不静默裁剪前后空格）；
/// - 拒绝空路径、控制字符、`..` 上级目录穿越、`.git` 路径段与根路径；
/// - 拒绝目标路径自身为符号链接或中间路径穿越损坏符号链接；
/// - 对最近存在的规范祖先及其全部父级执行裸仓库/Git 管理区边界检查；
/// - 按实际文件系统大小写语义建立目标互斥键；
/// - `allow_existing_empty_dir == false` 时拒绝任何既有文件/目录；`true` 时仅允许已存在的空普通目录且非 Git 仓库。
fn resolve_and_validate_repo_target_path(
    raw_target_path: &str,
    allow_existing_empty_dir: bool,
) -> Result<ResolvedRepoTarget, AppError> {
    if raw_target_path.trim().is_empty() {
        return Err(AppError::invalid_input("Target path must not be empty"));
    }
    if raw_target_path.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "Target path must not contain control characters",
        ));
    }

    // 保留原始路径（含合法前导/尾随空格），绝不静默裁剪
    let raw_path = Path::new(raw_target_path);
    for comp in raw_path.components() {
        match comp {
            Component::ParentDir => {
                return Err(AppError::invalid_input(
                    "Target path must not contain parent-directory traversal ('..')",
                ));
            }
            Component::Normal(seg) => {
                if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                    return Err(AppError::invalid_input(
                        "Target path must not target or reside inside a .git directory",
                    ));
                }
                // Windows Win32 路径 API 会静默吞掉路径段尾随空格，无法忠实保留时明确拒绝
                if platform::current_platform() == PlatformTarget::Windows
                    && seg.to_str().is_some_and(|s| s.ends_with(' '))
                {
                    return Err(AppError::invalid_input(
                        "Windows target path components must not end with trailing spaces",
                    ));
                }
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }

    let abs_raw = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|err| {
            AppError::io_error(format!(
                "Failed resolving current working directory for target path: {err}"
            ))
        })?;
        cwd.join(raw_path)
    };

    // 去除冗余 `.` 分段，保持精确路径结构
    let mut cleaned_abs = PathBuf::new();
    for comp in abs_raw.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(AppError::invalid_input(
                    "Target path must not contain parent-directory traversal ('..')",
                ));
            }
            other => cleaned_abs.push(other.as_os_str()),
        }
    }

    let leaf_os = match cleaned_abs.components().next_back() {
        Some(Component::Normal(seg)) if !seg.is_empty() => seg.to_os_string(),
        _ => {
            return Err(AppError::invalid_input(
                "Target path must specify a valid directory name",
            ));
        }
    };
    if leaf_os.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
        return Err(AppError::invalid_input(
            "Target path leaf directory must not be '.git'",
        ));
    }

    let parent_raw = cleaned_abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| AppError::invalid_input("Target path must have a valid parent directory"))?;

    // 首先基于未跟随的原始路径检查目标自身是否为符号链接或非法既有路径
    inspect_target_path_entry(&cleaned_abs, allow_existing_empty_dir)?;

    // 向上定位最近已存在的祖先目录并规范化，拒绝路径中存在损坏符号链接或非目录父路径
    let mut cursor = parent_raw.to_path_buf();
    let mut uncreated_suffix: Vec<OsString> = Vec::new();
    while !cursor.exists() {
        if let Ok(meta) = fs::symlink_metadata(&cursor) {
            if meta.file_type().is_symlink() {
                return Err(AppError::invalid_input(format!(
                    "Target path traverses a broken symbolic link at '{}'",
                    cursor.display()
                )));
            }
        }
        let Some(name) = cursor.file_name() else {
            return Err(AppError::io_error(format!(
                "Target path parent root is inaccessible: '{}'",
                parent_raw.display()
            )));
        };
        uncreated_suffix.push(name.to_os_string());
        let Some(next_parent) = cursor.parent() else {
            return Err(AppError::io_error(format!(
                "Target path has no accessible ancestor directory: '{}'",
                parent_raw.display()
            )));
        };
        cursor = next_parent.to_path_buf();
    }

    let existing_meta = fs::metadata(&cursor).map_err(|err| {
        AppError::io_error(format!(
            "Failed inspecting target ancestor directory '{}': {err}",
            cursor.display()
        ))
    })?;
    if !existing_meta.is_dir() {
        return Err(AppError::invalid_input(format!(
            "Target parent path '{}' is not a directory",
            cursor.display()
        )));
    }

    let canonical_existing_ancestor = fs::canonicalize(&cursor).map_err(|err| {
        AppError::io_error(format!(
            "Failed canonicalizing target parent directory '{}': {err}",
            cursor.display()
        ))
    })?;

    // 在任何建目录操作前，对最近存在规范祖先及其全部父级执行完整裸仓库与 `.git` 管理区边界检查
    ensure_no_bare_repo_or_git_metadata_in_ancestors(&canonical_existing_ancestor)?;

    let mut canonical_parent = canonical_existing_ancestor.clone();
    let parent_exists = uncreated_suffix.is_empty();
    for seg in uncreated_suffix.into_iter().rev() {
        canonical_parent.push(seg);
    }

    // 复核完整父路径不含 `.git` 路径段
    for comp in canonical_parent.components() {
        if let Component::Normal(seg) = comp {
            if seg.as_encoded_bytes().eq_ignore_ascii_case(b".git") {
                return Err(AppError::invalid_input(
                    "Target parent directory resolves inside a .git metadata directory",
                ));
            }
        }
    }

    let target_path = canonical_parent.join(&leaf_os);
    // 对规范化后的目标路径再次复核存在性与符号链接，防止经由父目录别名指向已有非空目录或符号链接
    inspect_target_path_entry(&target_path, allow_existing_empty_dir)?;

    let leaf_name = leaf_os.to_string_lossy().into_owned();
    let case_sensitive = platform::is_dir_case_sensitive(&canonical_existing_ancestor);
    let mutex_key = build_target_mutex_key(&canonical_parent, &leaf_name, case_sensitive);

    Ok(ResolvedRepoTarget {
        target_path,
        canonical_parent,
        canonical_existing_ancestor,
        parent_exists,
        leaf_name,
        mutex_key,
    })
}

fn inspect_target_path_entry(
    target_path: &Path,
    allow_existing_empty_dir: bool,
) -> Result<(), AppError> {
    match fs::symlink_metadata(target_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AppError::invalid_input(format!(
                    "Refusing to operate on symbolic link target path '{}'",
                    target_path.display()
                )));
            }
            if !allow_existing_empty_dir {
                return Err(AppError::invalid_input(format!(
                    "Target path '{}' already exists; refusing to overwrite or delete existing directory",
                    target_path.display()
                )));
            }
            if !meta.is_dir() {
                return Err(AppError::invalid_input(format!(
                    "Target path '{}' already exists and is not a directory",
                    target_path.display()
                )));
            }
            if fs::symlink_metadata(target_path.join(".git")).is_ok()
                || is_bare_git_repo_dir(target_path)
            {
                return Err(AppError::invalid_input(format!(
                    "Target path '{}' is already a Git repository",
                    target_path.display()
                )));
            }
            let mut entries = fs::read_dir(target_path).map_err(|err| {
                AppError::io_error(format!(
                    "Failed inspecting target directory '{}': {err}",
                    target_path.display()
                ))
            })?;
            if entries.next().is_some() {
                return Err(AppError::invalid_input(format!(
                    "Target directory '{}' is not empty",
                    target_path.display()
                )));
            }
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AppError::io_error(format!(
            "Failed inspecting target path '{}': {err}",
            target_path.display()
        ))),
    }
}

/// 校验可选默认分支名（词法规则 + 原生 `git check-ref-format --branch`）
async fn validate_default_branch_name(
    env_state: &EnvFixState,
    branch_name: &str,
) -> Result<String, AppError> {
    if branch_name.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Default branch name must not be empty when specified",
        ));
    }
    if branch_name
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(AppError::invalid_input(
            "Default branch name must not contain whitespace or control characters",
        ));
    }
    validate_branch_name_lexical(branch_name)?;

    let runner = ProcessRunner::new(env_state.clone());
    let args = [
        OsString::from("check-ref-format"),
        OsString::from("--branch"),
        OsString::from(branch_name),
    ];
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("LC_ALL", "C").env("LANG", "C");
    let out = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if !out.success {
        let detail = out.sanitized_stderr();
        let msg = if detail.trim().is_empty() {
            format!("Invalid default branch name '{branch_name}'")
        } else {
            format!(
                "Invalid default branch name '{branch_name}': {}",
                detail.trim()
            )
        };
        return Err(AppError::invalid_input(msg));
    }
    Ok(branch_name.to_string())
}

/// Init 失败时对本次新建目录的安全回收结果（严禁无条件 `remove_dir_all`）
#[derive(Debug, Clone, PartialEq, Eq)]
enum InitCleanupResult {
    Removed,
    AlreadyGone,
    Retained { reason: &'static str, path: String },
}

/// 仅对节点身份与本次新建一致且确认仍为空的目录执行非递归 `fs::remove_dir`；
/// 若目录已被替换、变为符号链接或包含半成品/外来文件，完整保留现场并明确回报残留路径。
fn recover_init_created_dir_sync(
    target: &Path,
    expected_identity: platform::FileIdentity,
) -> InitCleanupResult {
    let retained_path = sanitize_diagnostic(&normalize_canonical_path_string(target));
    let meta = match fs::symlink_metadata(target) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return InitCleanupResult::AlreadyGone,
        Err(_) => {
            return InitCleanupResult::Retained {
                reason: "failed to inspect created target directory",
                path: retained_path,
            };
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return InitCleanupResult::Retained {
            reason: "target path is no longer a regular directory",
            path: retained_path,
        };
    }
    match platform::symlink_file_identity(target) {
        Ok(actual_id) if actual_id == expected_identity => {}
        Ok(_) => {
            return InitCleanupResult::Retained {
                reason: "target directory was replaced by a different directory",
                path: retained_path,
            };
        }
        Err(_) => {
            return InitCleanupResult::Retained {
                reason: "failed to verify target directory filesystem identity",
                path: retained_path,
            };
        }
    }
    match fs::read_dir(target) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                return InitCleanupResult::Retained {
                    reason: "target directory is not empty (contains partial artifacts or foreign files)",
                    path: retained_path,
                };
            }
        }
        Err(_) => {
            return InitCleanupResult::Retained {
                reason: "failed reading target directory entries",
                path: retained_path,
            };
        }
    }
    match fs::remove_dir(target) {
        Ok(()) => InitCleanupResult::Removed,
        Err(err) if err.kind() == ErrorKind::NotFound => InitCleanupResult::AlreadyGone,
        Err(_) => InitCleanupResult::Retained {
            reason: "target directory could not be safely removed as an empty directory",
            path: retained_path,
        },
    }
}

#[derive(Default)]
struct InitInternalOptions {
    env_state: Option<EnvFixState>,
    extra_init_args: Vec<OsString>,
    before_fail_cleanup_hook: Option<ClonePathHook>,
}

/// 在目标路径初始化全新本地 Git 仓库并通过 `RepoManager` 打开登记，返回真实初始快照
pub async fn init_repo(
    manager: &RepoManager,
    request: InitRepoRequest,
) -> Result<InitRepoResponse, AppError> {
    init_repo_internal(manager, request, InitInternalOptions::default()).await
}

async fn init_repo_internal(
    manager: &RepoManager,
    request: InitRepoRequest,
    mut options: InitInternalOptions,
) -> Result<InitRepoResponse, AppError> {
    if request.operation_id.trim().is_empty() || request.operation_id.chars().any(char::is_control)
    {
        return Err(AppError::invalid_input(
            "Init operation_id must be non-empty without control characters",
        ));
    }
    let operation_id = request.operation_id.trim().to_string();
    let env_state = options
        .env_state
        .take()
        .unwrap_or_else(|| EnvFixState::shared().clone());

    let requested_branch = match request.default_branch.as_deref() {
        Some(branch) => Some(validate_default_branch_name(&env_state, branch).await?),
        None => None,
    };

    let raw_target = request.target_path.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        resolve_and_validate_repo_target_path(&raw_target, true)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining init_repo target path validation: {err}"
        ))
    })??;

    let _target_guard = TargetPathMutexGuard::try_acquire(
        resolved.mutex_key.clone(),
        &operation_id,
        &resolved.target_path,
    )?;

    // 在持有目标路径互斥锁的前提下准备目标目录并记录本次新建目录的底层节点身份，绝不删除已有目录、绝不跟随符号链接
    let target_for_prepare = resolved.target_path.clone();
    let parent_for_prepare = resolved.canonical_parent.clone();
    let ancestor_for_prepare = resolved.canonical_existing_ancestor.clone();
    let parent_exists = resolved.parent_exists;
    let created_target_identity = tokio::task::spawn_blocking(
        move || -> Result<Option<platform::FileIdentity>, AppError> {
            ensure_no_bare_repo_or_git_metadata_in_ancestors(&ancestor_for_prepare)?;
            if !parent_exists {
                fs::create_dir_all(&parent_for_prepare).map_err(|err| {
                    AppError::io_error(format!(
                        "Failed creating parent directory '{}': {err}",
                        parent_for_prepare.display()
                    ))
                })?;
            }
            inspect_target_path_entry(&target_for_prepare, true)?;
            let created_id = match fs::symlink_metadata(&target_for_prepare) {
                Ok(_) => None,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    fs::create_dir(&target_for_prepare).map_err(|err| {
                        AppError::io_error(format!(
                            "Failed creating target directory '{}': {err}",
                            target_for_prepare.display()
                        ))
                    })?;
                    let identity =
                        platform::symlink_file_identity(&target_for_prepare).map_err(|err| {
                            AppError::io_error(format!(
                                "Failed querying created target directory identity '{}': {err}",
                                target_for_prepare.display()
                            ))
                        })?;
                    Some(identity)
                }
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed inspecting target directory '{}': {err}",
                        target_for_prepare.display()
                    )));
                }
            };
            Ok(created_id)
        },
    )
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining init_repo directory setup: {err}"))
    })??;

    let runner = ProcessRunner::new(env_state.clone());
    let mut init_args = vec![
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("init"),
    ];
    if let Some(ref branch) = requested_branch {
        init_args.push(OsString::from("-b"));
        init_args.push(OsString::from(branch));
    }
    for extra in &options.extra_init_args {
        init_args.push(extra.clone());
    }
    init_args.push(OsString::from("--"));
    init_args.push(path_for_git_env(&resolved.target_path));

    let init_arg_refs: Vec<&OsStr> = init_args.iter().map(OsString::as_os_str).collect();
    let mut init_cmd = runner.build_git_std_command(
        None,
        &init_arg_refs,
        Some(&resolved.canonical_parent),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    init_cmd.env("LC_ALL", "C").env("LANG", "C");

    let mut init_out = runner
        .run_command(init_cmd, None, Some(WRITE_GIT_TIMEOUT))
        .await?;

    // 兼容不支持 `git init -b` 的极旧 Git 版本：降级为 `git init` + `symbolic-ref HEAD`
    if !init_out.success && requested_branch.is_some() && options.extra_init_args.is_empty() {
        let stderr_lower = init_out.stderr_lossy().to_ascii_lowercase();
        let unsupported_b_flag = stderr_lower.contains("unknown switch")
            || stderr_lower.contains("unknown option")
            || stderr_lower.contains("usage: git init");
        if unsupported_b_flag {
            let fallback_args = [
                OsString::from("-c"),
                OsString::from("color.ui=false"),
                OsString::from("-c"),
                OsString::from("core.quotePath=false"),
                OsString::from("init"),
                OsString::from("--"),
                path_for_git_env(&resolved.target_path),
            ];
            let fb_refs: Vec<&OsStr> = fallback_args.iter().map(OsString::as_os_str).collect();
            let mut fb_cmd = runner.build_git_std_command(
                None,
                &fb_refs,
                Some(&resolved.canonical_parent),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            fb_cmd.env("LC_ALL", "C").env("LANG", "C");
            init_out = runner
                .run_command(fb_cmd, None, Some(WRITE_GIT_TIMEOUT))
                .await?;
            if init_out.success {
                if let Some(ref branch) = requested_branch {
                    let sym_ref = format!("refs/heads/{branch}");
                    let sym_args = [
                        OsString::from("-C"),
                        path_for_git_env(&resolved.target_path),
                        OsString::from("symbolic-ref"),
                        OsString::from("HEAD"),
                        OsString::from(sym_ref),
                    ];
                    let sym_refs: Vec<&OsStr> = sym_args.iter().map(OsString::as_os_str).collect();
                    let mut sym_cmd = runner.build_git_std_command(
                        None,
                        &sym_refs,
                        Some(&resolved.canonical_parent),
                        AuthMode::BackgroundNonInteractive,
                        PathResolutionMode::BuiltinFastPaths,
                    );
                    sym_cmd.env("LC_ALL", "C").env("LANG", "C");
                    init_out = runner
                        .run_command(sym_cmd, None, Some(WRITE_GIT_TIMEOUT))
                        .await?;
                }
            }
        }
    }

    if !init_out.success {
        if let Some(hook) = options.before_fail_cleanup_hook.take() {
            let target_for_hook = resolved.target_path.clone();
            let _ = tokio::task::spawn_blocking(move || hook(&target_for_hook)).await;
        }
        let mut err = init_out.to_git_error("git init failed", Some(operation_id));
        // 仅对本次新建且底层身份未变、确认仍为空的目录执行非递归 `fs::remove_dir`；
        // 目录已被替换或存在半成品/外来文件时保留现场并明确报告残留路径
        if let Some(expected_identity) = created_target_identity {
            let cleanup_target = resolved.target_path.clone();
            let cleanup_res = tokio::task::spawn_blocking(move || {
                recover_init_created_dir_sync(&cleanup_target, expected_identity)
            })
            .await
            .unwrap_or_else(|_| InitCleanupResult::Retained {
                reason: "failed joining init cleanup task",
                path: sanitize_diagnostic(&normalize_canonical_path_string(&resolved.target_path)),
            });
            match cleanup_res {
                InitCleanupResult::Removed | InitCleanupResult::AlreadyGone => {}
                InitCleanupResult::Retained { reason, path } => {
                    err.message = format!(
                        "{}; retained directory at '{}' ({reason})",
                        err.message, path
                    );
                    err = err.with_sanitized_details(serde_json::json!({
                        "retainedPath": path,
                        "cleanupReason": reason,
                    }));
                }
            }
        }
        return Err(err);
    }

    let verify_target = resolved.target_path.clone();
    let canonical_target = tokio::task::spawn_blocking(move || -> Result<PathBuf, AppError> {
        let meta = fs::symlink_metadata(&verify_target).map_err(|err| {
            AppError::io_error(format!(
                "Failed verifying initialized repository '{}': {err}",
                verify_target.display()
            ))
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(AppError::io_error(format!(
                "Initialized repository path '{}' is not a regular directory",
                verify_target.display()
            )));
        }
        let dot_git = verify_target.join(".git");
        let git_meta = fs::symlink_metadata(&dot_git).map_err(|err| {
            AppError::io_error(format!(
                "Initialized repository missing .git directory at '{}': {err}",
                dot_git.display()
            ))
        })?;
        if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
            return Err(AppError::io_error(format!(
                "Initialized repository .git entry at '{}' is not a regular directory",
                dot_git.display()
            )));
        }
        fs::canonicalize(&verify_target).map_err(|err| {
            AppError::io_error(format!(
                "Failed canonicalizing initialized repository '{}': {err}",
                verify_target.display()
            ))
        })
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining post-init repository verification: {err}"
        ))
    })??;

    let (handle, snapshot) = manager.open_repo_handle(&canonical_target, None).await?;
    let default_branch = snapshot
        .head_branch
        .clone()
        .or(requested_branch)
        .unwrap_or_else(|| "main".to_string());

    Ok(InitRepoResponse {
        repo_id: handle.repo_id().to_string(),
        worktree_path: snapshot.worktree_path.clone(),
        git_dir_path: snapshot.git_dir_path.clone(),
        default_branch,
        snapshot,
    })
}

/// 克隆流式帧有序发射器（保证 `seq` 严格递增、每帧通过契约校验、终态严格互斥且终态后零晚到帧）
struct CloneFrameEmitterState {
    next_seq: u64,
    terminal_emitted: bool,
}

/// 对保留的临时暂存目录路径执行脱敏与控制字符清洗，确保满足 `validate_clone_stream_frame` 约束
fn sanitize_retained_temp_path(path: Option<String>) -> Option<String> {
    path.map(|raw| {
        sanitize_diagnostic(&raw)
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>()
    })
    .filter(|clean| !clean.trim().is_empty())
}

struct CloneFrameEmitter {
    operation_id: String,
    on_frame: Arc<dyn Fn(CloneStreamFrame) + Send + Sync + 'static>,
    state: StdMutex<CloneFrameEmitterState>,
}

impl CloneFrameEmitter {
    fn new<F>(operation_id: String, on_frame: F) -> Self
    where
        F: Fn(CloneStreamFrame) + Send + Sync + 'static,
    {
        Self {
            operation_id,
            on_frame: Arc::new(on_frame),
            state: StdMutex::new(CloneFrameEmitterState {
                next_seq: 1,
                terminal_emitted: false,
            }),
        }
    }

    fn emit_progress(
        &self,
        phase: ClonePhase,
        percent: Option<u8>,
        received: Option<u64>,
        total: Option<u64>,
        message: Option<String>,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted || guard.next_seq >= MAX_JS_SAFE_INT {
            return;
        }
        let seq = guard.next_seq;
        let frame = CloneStreamFrame::Progress {
            operation_id: self.operation_id.clone(),
            seq,
            phase,
            percent,
            received,
            total,
            message: message.map(|m| sanitize_diagnostic(&m)),
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            (self.on_frame)(frame);
        }
    }

    fn emit_completed(
        &self,
        repo_id: String,
        worktree_path: String,
        canonical_git_dir_path: String,
        state_version: u64,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let frame = CloneStreamFrame::Completed {
            operation_id: self.operation_id.clone(),
            seq,
            repo_id,
            worktree_path,
            canonical_git_dir_path,
            state_version: state_version.max(1),
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }

    fn emit_failed(
        &self,
        error: AppError,
        cleanup_status: CloneCleanupStatus,
        retained_temp_path: Option<String>,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let mut clean_error = error.sanitize();
        if clean_error.message.trim().is_empty() {
            clean_error.message = "Clone operation failed".to_string();
        }
        let clean_retained = sanitize_retained_temp_path(retained_temp_path);
        let frame = CloneStreamFrame::Failed {
            operation_id: self.operation_id.clone(),
            seq,
            error: clean_error,
            cleanup_status,
            retained_temp_path: clean_retained,
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }

    fn emit_cancelled(
        &self,
        cleanup_status: CloneCleanupStatus,
        retained_temp_path: Option<String>,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let clean_retained = sanitize_retained_temp_path(retained_temp_path);
        let frame = CloneStreamFrame::Cancelled {
            operation_id: self.operation_id.clone(),
            seq,
            cleanup_status,
            retained_temp_path: clean_retained,
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }
}

/// 克隆独占暂存目录归属标记文件内容（写入暂存包装目录内，交付前与清理前严格核验）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloneStagingOwnerMarker {
    operation_id: String,
    target_leaf: String,
    canonical_parent_dir: String,
    canonical_staging_dir: String,
    owner_pid: u32,
}

#[derive(Debug, Clone)]
struct CloneStagingContext {
    staging_dir: PathBuf,
    canonical_staging_dir: PathBuf,
    canonical_parent: PathBuf,
    clone_work_dir: PathBuf,
    target_leaf: String,
    operation_id: String,
    marker_bytes: Vec<u8>,
    staging_identity: platform::FileIdentity,
    marker_identity: platform::FileIdentity,
}

impl CloneStagingContext {
    fn display_staging_path(&self) -> String {
        normalize_canonical_path_string(&self.staging_dir)
    }
}

type ClonePathHook = Box<dyn FnOnce(&Path) + Send>;
type CloneStagingAndTargetHook = Box<dyn FnOnce(&Path, &Path) + Send>;

/// 仅供集成测试验证克隆取消与交付竞态的受控测试钩子（不改变生产 `clone_repo` 行为）
#[doc(hidden)]
#[derive(Default)]
pub struct CloneTestHooks {
    pub env_state: Option<EnvFixState>,
    pub extra_clone_args: Vec<OsString>,
    pub extra_envs: Vec<(OsString, OsString)>,
    pub before_deliver_hook: Option<ClonePathHook>,
    pub before_cleanup_hook: Option<ClonePathHook>,
}

#[derive(Default)]
struct CloneInternalOptions {
    env_state: Option<EnvFixState>,
    extra_clone_args: Vec<OsString>,
    extra_envs: Vec<(OsString, OsString)>,
    before_cleanup_hook: Option<ClonePathHook>,
    before_deliver_hook: Option<ClonePathHook>,
    before_deliver_staging_hook: Option<CloneStagingAndTargetHook>,
    after_final_existence_check_before_rename_hook: Option<ClonePathHook>,
    after_verify_start_hook: Option<Box<dyn FnOnce() + Send>>,
    fail_marker_write_hook: Option<ClonePathHook>,
    timeout_override: Option<Duration>,
}

/// 暂存目录创建期间发生故障时的结构化错误（携带 RAII 守卫的实际安全回收结果，绝不误报 `NotNeeded`）
struct StagingAllocationError {
    error: AppError,
    cleanup_status: CloneCleanupStatus,
    retained_temp_path: Option<String>,
}

/// 暂存目录创建后第一时间挂载的 RAII 回收守卫：
/// 即使后续规范化或归属标记写入/落盘失败也执行非递归安全回收；
/// 无法安全确认身份或出现外来文件时保留现场并返回 `RetainedUncertain` 与实际路径。
struct StagingDirCreationGuard {
    staging_dir: PathBuf,
    staging_identity: Option<platform::FileIdentity>,
    marker_path: PathBuf,
    marker_identity: Option<platform::FileIdentity>,
    disarmed: bool,
}

impl StagingDirCreationGuard {
    fn new(staging_dir: PathBuf, staging_identity: Option<platform::FileIdentity>) -> Self {
        let marker_path = staging_dir.join(CLONE_OWNER_MARKER_FILE);
        Self {
            staging_dir,
            staging_identity,
            marker_path,
            marker_identity: None,
            disarmed: false,
        }
    }

    fn record_marker_identity(&mut self, identity: Option<platform::FileIdentity>) {
        self.marker_identity = identity;
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }

    fn perform_safe_cleanup(&self) -> (CloneCleanupStatus, Option<String>) {
        let retained_display =
            sanitize_retained_temp_path(Some(normalize_canonical_path_string(&self.staging_dir)));
        let dir_meta = match fs::symlink_metadata(&self.staging_dir) {
            Ok(m) => m,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return (CloneCleanupStatus::NotNeeded, None);
            }
            Err(_) => return (CloneCleanupStatus::RetainedUncertain, retained_display),
        };
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        }
        let Some(expected_dir_id) = self.staging_identity else {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        };
        if platform::symlink_file_identity(&self.staging_dir).ok() != Some(expected_dir_id) {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        }

        let Ok(entries) = fs::read_dir(&self.staging_dir) else {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        };
        let mut saw_marker = false;
        for entry_res in entries {
            let Ok(entry) = entry_res else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            let name = entry.file_name();
            if name != OsStr::new(CLONE_OWNER_MARKER_FILE) {
                // 暂存目录内出现任何非我们创建的归属标记条目 -> 立即保留
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }
            let Some(expected_marker_id) = self.marker_identity else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            if platform::symlink_file_identity(&path).ok() != Some(expected_marker_id) {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }
            saw_marker = true;
        }

        if saw_marker && fs::remove_file(&self.marker_path).is_err() {
            return (CloneCleanupStatus::CleanupFailed, retained_display);
        }
        // 严格采用非递归 fs::remove_dir，防止审计至删除期间外插条目被误删
        match fs::remove_dir(&self.staging_dir) {
            Ok(()) => (CloneCleanupStatus::Cleaned, None),
            Err(err) if err.kind() == ErrorKind::NotFound => (CloneCleanupStatus::NotNeeded, None),
            Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => {
                (CloneCleanupStatus::RetainedUncertain, retained_display)
            }
            Err(_) => (CloneCleanupStatus::CleanupFailed, retained_display),
        }
    }

    fn cleanup_now(mut self) -> (CloneCleanupStatus, Option<String>) {
        self.disarmed = true;
        self.perform_safe_cleanup()
    }
}

impl Drop for StagingDirCreationGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.disarmed = true;
            let _ = self.perform_safe_cleanup();
        }
    }
}

/// 递归校验目录树内不含任何符号链接（全程仅使用 `symlink_metadata`，绝不跟随符号链接）
fn tree_contains_no_symlinks(dir: &Path) -> Result<bool, String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("Failed reading directory '{}': {err}", dir.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| {
            format!(
                "Failed reading directory entry in '{}': {err}",
                dir.display()
            )
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)
            .map_err(|err| format!("Failed stat '{}': {err}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Ok(false);
        }
        if meta.is_dir() && !tree_contains_no_symlinks(&path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// 在目标同父目录下原子独占创建暂存包装目录并写入归属标记文件（创建成功第一时间挂载 RAII 回收守卫）
fn create_owned_clone_staging_dir_sync(
    resolved: &ResolvedRepoTarget,
    operation_id: &str,
    fail_marker_write_hook: Option<ClonePathHook>,
) -> Result<CloneStagingContext, Box<StagingAllocationError>> {
    let no_dir_err = |error: AppError| {
        Box::new(StagingAllocationError {
            error,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        })
    };

    ensure_no_bare_repo_or_git_metadata_in_ancestors(&resolved.canonical_existing_ancestor)
        .map_err(no_dir_err)?;

    if !resolved.parent_exists {
        fs::create_dir_all(&resolved.canonical_parent)
            .map_err(|err| {
                AppError::io_error(format!(
                    "Failed creating clone parent directory '{}': {err}",
                    resolved.canonical_parent.display()
                ))
            })
            .map_err(no_dir_err)?;
    }

    let actual_parent = fs::canonicalize(&resolved.canonical_parent)
        .map_err(|err| {
            AppError::io_error(format!(
                "Failed canonicalizing clone parent directory '{}': {err}",
                resolved.canonical_parent.display()
            ))
        })
        .map_err(no_dir_err)?;
    if normalize_canonical_path_string(&actual_parent)
        != normalize_canonical_path_string(&resolved.canonical_parent)
    {
        return Err(no_dir_err(AppError::repo_conflict(
            "Clone parent directory changed unexpectedly before staging allocation",
            Some(operation_id.to_string()),
            None,
            None,
        )));
    }
    ensure_no_bare_repo_or_git_metadata_in_ancestors(&actual_parent).map_err(no_dir_err)?;

    inspect_target_path_entry(&resolved.target_path, false).map_err(no_dir_err)?;

    let pid = std::process::id();
    let staging_dir = loop {
        let seq = NEXT_CLONE_STAGING_SEQ.fetch_add(1, Ordering::SeqCst);
        let nonce = uuid::Uuid::new_v4().simple();
        let candidate = actual_parent.join(format!(".turret-clone-tmp-{pid}-{seq}-{nonce}"));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(no_dir_err(AppError::io_error(format!(
                    "Failed creating exclusive clone staging directory '{}': {err}",
                    candidate.display()
                ))));
            }
        }
    };

    // 暂存目录创建成功后第一时间采集节点身份并挂载 RAII 回收守卫
    let staging_identity_res = platform::symlink_file_identity(&staging_dir);
    let mut creation_guard = StagingDirCreationGuard::new(
        staging_dir.clone(),
        staging_identity_res.as_ref().ok().copied(),
    );

    let fail_with_guard = |guard: StagingDirCreationGuard, error: AppError| {
        let (cleanup_status, retained_temp_path) = guard.cleanup_now();
        Box::new(StagingAllocationError {
            error,
            cleanup_status,
            retained_temp_path,
        })
    };

    let staging_identity = match staging_identity_res {
        Ok(id) => id,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed querying clone staging directory identity '{}': {err}",
                    staging_dir.display()
                )),
            ));
        }
    };

    let staging_meta = match fs::symlink_metadata(&staging_dir) {
        Ok(m) => m,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed verifying clone staging directory '{}': {err}",
                    staging_dir.display()
                )),
            ));
        }
    };
    if staging_meta.file_type().is_symlink() || !staging_meta.is_dir() {
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error("Created clone staging path is not a regular directory"),
        ));
    }

    let canonical_staging_dir = match fs::canonicalize(&staging_dir) {
        Ok(p) => p,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed canonicalizing clone staging directory '{}': {err}",
                    staging_dir.display()
                )),
            ));
        }
    };
    if canonical_staging_dir.parent() != Some(actual_parent.as_path())
        || canonical_staging_dir == actual_parent
    {
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error("Clone staging directory escaped target parent directory boundary"),
        ));
    }

    let marker = CloneStagingOwnerMarker {
        operation_id: operation_id.to_string(),
        target_leaf: resolved.leaf_name.clone(),
        canonical_parent_dir: normalize_canonical_path_string(&actual_parent),
        canonical_staging_dir: normalize_canonical_path_string(&canonical_staging_dir),
        owner_pid: pid,
    };
    let marker_bytes = match serde_json::to_vec_pretty(&marker) {
        Ok(b) => b,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::serialization_error(format!(
                    "Failed serializing clone owner marker: {err}"
                )),
            ));
        }
    };

    let marker_path = staging_dir.join(CLONE_OWNER_MARKER_FILE);
    let mut marker_file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker_path)
    {
        Ok(f) => f,
        Err(err) => {
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed creating clone owner marker '{}': {err}",
                    marker_path.display()
                )),
            ));
        }
    };
    let marker_identity_res = platform::symlink_file_identity(&marker_path);
    creation_guard.record_marker_identity(marker_identity_res.as_ref().ok().copied());
    let marker_identity = match marker_identity_res {
        Ok(id) => id,
        Err(err) => {
            drop(marker_file);
            return Err(fail_with_guard(
                creation_guard,
                AppError::io_error(format!(
                    "Failed querying clone owner marker identity '{}': {err}",
                    marker_path.display()
                )),
            ));
        }
    };

    if let Some(hook) = fail_marker_write_hook {
        drop(marker_file);
        hook(&staging_dir);
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error("Simulated clone owner marker write/sync failure"),
        ));
    }

    if let Err(err) = marker_file.write_all(&marker_bytes) {
        drop(marker_file);
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error(format!(
                "Failed writing clone owner marker '{}': {err}",
                marker_path.display()
            )),
        ));
    }
    if let Err(err) = marker_file.sync_all() {
        drop(marker_file);
        return Err(fail_with_guard(
            creation_guard,
            AppError::io_error(format!(
                "Failed syncing clone owner marker '{}': {err}",
                marker_path.display()
            )),
        ));
    }
    drop(marker_file);

    creation_guard.disarm();
    Ok(CloneStagingContext {
        clone_work_dir: staging_dir.join("repo"),
        staging_dir,
        canonical_staging_dir,
        canonical_parent: actual_parent,
        target_leaf: resolved.leaf_name.clone(),
        operation_id: operation_id.to_string(),
        marker_bytes,
        staging_identity,
        marker_identity,
    })
}

/// 严格核验暂存目录非符号链接、底层节点身份一致、规范路径一致且归属标记文件完整未被篡改
fn verify_clone_staging_ownership_sync(ctx: &CloneStagingContext) -> bool {
    let Ok(dir_meta) = fs::symlink_metadata(&ctx.staging_dir) else {
        return false;
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return false;
    }
    if platform::symlink_file_identity(&ctx.staging_dir).ok() != Some(ctx.staging_identity) {
        return false;
    }

    let Ok(actual_canonical) = fs::canonicalize(&ctx.staging_dir) else {
        return false;
    };
    if actual_canonical != ctx.canonical_staging_dir
        || actual_canonical.parent() != Some(ctx.canonical_parent.as_path())
        || actual_canonical == ctx.canonical_parent
    {
        return false;
    }

    let marker_path = ctx.staging_dir.join(CLONE_OWNER_MARKER_FILE);
    let Ok(marker_meta) = fs::symlink_metadata(&marker_path) else {
        return false;
    };
    if marker_meta.file_type().is_symlink() || !marker_meta.is_file() {
        return false;
    }
    if platform::symlink_file_identity(&marker_path).ok() != Some(ctx.marker_identity) {
        return false;
    }

    let Ok(raw_bytes) = fs::read(&marker_path) else {
        return false;
    };
    if raw_bytes != ctx.marker_bytes {
        return false;
    }

    let Ok(marker) = serde_json::from_slice::<CloneStagingOwnerMarker>(&raw_bytes) else {
        return false;
    };
    marker.operation_id == ctx.operation_id
        && marker.target_leaf == ctx.target_leaf
        && marker.canonical_parent_dir == normalize_canonical_path_string(&ctx.canonical_parent)
        && marker.canonical_staging_dir
            == normalize_canonical_path_string(&ctx.canonical_staging_dir)
        && marker.owner_pid == std::process::id()
}

// ----------------------------------------------------------------------------
// 纯 Rust 流式 SHA-1 / SHA-256 哈希与克隆半成品内容/元数据完整性核验（P0-02）
// ----------------------------------------------------------------------------

/// 纯 Rust 流式 RFC 3174 SHA-1 哈希器（零外部 crate 依赖，O(1) 内存校验 Git blob OID）
struct Sha1Hasher {
    state: [u32; 5],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Sha1Hasher {
    fn new() -> Self {
        Self {
            state: [
                0x6745_2301,
                0xEFCD_AB89,
                0x98BA_DCFE,
                0x1032_5476,
                0xC3D2_E1F0,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 5], block: &[u8; 64]) {
        let mut w = [0u32; 80];
        for (i, word) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                Self::compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut chunk = [0u8; 64];
            chunk.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &chunk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            Self::compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        Self::compress(&mut self.state, &self.block);

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(40);
        for word in self.state {
            for b in word.to_be_bytes() {
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }
}

/// 纯 Rust 流式 FIPS 180-4 SHA-256 哈希器（零外部 crate 依赖，O(1) 内存校验文件内容与 SHA-256 Git blob OID）
struct Sha256Hasher {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_len: u64,
}

impl Sha256Hasher {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09_e667,
                0xbb67_ae85,
                0x3c6e_f372,
                0xa54f_f53a,
                0x510e_527f,
                0x9b05_688c,
                0x1f83_d9ab,
                0x5be0_cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *word = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (k_i, w_i) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(*k_i)
                .wrapping_add(*w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                Self::compress(&mut self.state, &self.block);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut chunk = [0u8; 64];
            chunk.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &chunk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_len.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;
        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            Self::compress(&mut self.state, &self.block);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        Self::compress(&mut self.state, &self.block);

        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(64);
        for word in self.state {
            for b in word.to_be_bytes() {
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
        out
    }
}

/// 流式计算普通文件的 SHA-256 摘要及读取字节数（校验读取过程中文件尺寸未变化）
fn sha256_file_stream(path: &Path, expected_len: u64) -> std::io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 8192];
    let mut total_read = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_read = total_read.saturating_add(n as u64);
    }
    if total_read != expected_len {
        return Err(std::io::Error::other(
            "File size changed while computing content digest",
        ));
    }
    Ok(hasher.finalize_hex())
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

/// 基于原始字节计算 Git blob OID（支持 40 位 SHA-1 与 64 位 SHA-256）
fn compute_git_blob_oid_from_bytes(bytes: &[u8], expected_hex_len: usize) -> Option<String> {
    let header = format!("blob {}\0", bytes.len());
    match expected_hex_len {
        40 => {
            let mut h = Sha1Hasher::new();
            h.update(header.as_bytes());
            h.update(bytes);
            Some(h.finalize_hex())
        }
        64 => {
            let mut h = Sha256Hasher::new();
            h.update(header.as_bytes());
            h.update(bytes);
            Some(h.finalize_hex())
        }
        _ => None,
    }
}

/// 流式计算磁盘普通文件的精确 Git blob OID（同时返回精确读取长度并校验未并发改写）
fn compute_git_blob_oid_from_file(
    path: &Path,
    expected_len: u64,
    expected_hex_len: usize,
) -> std::io::Result<Option<String>> {
    let header = format!("blob {expected_len}\0");
    let mut file = fs::File::open(path)?;
    let mut buf = [0u8; 8192];
    let mut total_read = 0u64;
    match expected_hex_len {
        40 => {
            let mut h = Sha1Hasher::new();
            h.update(header.as_bytes());
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            if total_read != expected_len {
                return Err(std::io::Error::other(
                    "File size changed while computing Git blob OID",
                ));
            }
            Ok(Some(h.finalize_hex()))
        }
        64 => {
            let mut h = Sha256Hasher::new();
            h.update(header.as_bytes());
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            if total_read != expected_len {
                return Err(std::io::Error::other(
                    "File size changed while computing Git blob OID",
                ));
            }
            Ok(Some(h.finalize_hex()))
        }
        _ => Ok(None),
    }
}

/// 当仓库显式开启 `core.autocrlf=true` 时，将 CRLF 归一化为 LF 后计算 Git blob OID（双遍流式、零整文件缓存）
fn compute_git_blob_oid_crlf_to_lf(
    path: &Path,
    expected_hex_len: usize,
) -> std::io::Result<Option<String>> {
    // 第一遍：统计 CRLF -> LF 后的准确字节数
    let mut file1 = fs::File::open(path)?;
    let mut buf = [0u8; 8192];
    let mut pending_cr = false;
    let mut norm_len = 0u64;
    loop {
        let n = file1.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if pending_cr {
                if b == b'\n' {
                    norm_len += 1;
                    pending_cr = false;
                    continue;
                } else {
                    norm_len += 1;
                    pending_cr = false;
                }
            }
            if b == b'\r' {
                pending_cr = true;
            } else {
                norm_len += 1;
            }
        }
    }
    if pending_cr {
        norm_len += 1;
    }

    let header = format!("blob {norm_len}\0");
    let mut file2 = fs::File::open(path)?;
    let mut pending_cr2 = false;
    let mut out_chunk = Vec::with_capacity(8192);
    let mut actual_norm_len = 0u64;

    enum AnyHasher {
        Sha1(Sha1Hasher),
        Sha256(Sha256Hasher),
    }
    let mut hasher = match expected_hex_len {
        40 => {
            let mut h = Sha1Hasher::new();
            h.update(header.as_bytes());
            AnyHasher::Sha1(h)
        }
        64 => {
            let mut h = Sha256Hasher::new();
            h.update(header.as_bytes());
            AnyHasher::Sha256(h)
        }
        _ => return Ok(None),
    };

    let feed = |hasher: &mut AnyHasher, data: &[u8]| match hasher {
        AnyHasher::Sha1(h) => h.update(data),
        AnyHasher::Sha256(h) => h.update(data),
    };

    loop {
        let n = file2.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out_chunk.clear();
        for &b in &buf[..n] {
            if pending_cr2 {
                if b == b'\n' {
                    out_chunk.push(b'\n');
                    pending_cr2 = false;
                    continue;
                } else {
                    out_chunk.push(b'\r');
                    pending_cr2 = false;
                }
            }
            if b == b'\r' {
                pending_cr2 = true;
            } else {
                out_chunk.push(b);
            }
        }
        actual_norm_len += out_chunk.len() as u64;
        feed(&mut hasher, &out_chunk);
    }
    if pending_cr2 {
        actual_norm_len += 1;
        feed(&mut hasher, b"\r");
    }
    if actual_norm_len != norm_len {
        return Err(std::io::Error::other(
            "File changed while computing CRLF-normalized Git blob OID",
        ));
    }
    Ok(Some(match hasher {
        AnyHasher::Sha1(h) => h.finalize_hex(),
        AnyHasher::Sha256(h) => h.finalize_hex(),
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManifestEntryKind {
    Dir,
    File,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestEntrySnapshot {
    kind: ManifestEntryKind,
    identity: platform::FileIdentity,
    len: u64,
    sha256: Option<String>,
}

/// 克隆完成/验证阶段采集的暂存目录全量基线清单（防止交付前或清理前任何文件改写、替换或 `.git` 外插）
#[derive(Debug, Clone, Default)]
struct StagingContentManifest {
    entries: HashMap<PathBuf, ManifestEntrySnapshot>,
}

fn capture_staging_manifest_recursive(
    root: &Path,
    dir: &Path,
    in_git_dir: bool,
    out: &mut HashMap<PathBuf, ManifestEntrySnapshot>,
) -> Result<(), AppError> {
    let entries = fs::read_dir(dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed reading staging directory '{}' for manifest: {err}",
            dir.display()
        ))
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| {
            AppError::io_error(format!(
                "Failed reading staging entry in '{}': {err}",
                dir.display()
            ))
        })?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|_| AppError::io_error("Staging manifest path escaped staging root"))?
            .to_path_buf();
        let meta = fs::symlink_metadata(&path).map_err(|err| {
            AppError::io_error(format!(
                "Failed inspecting staging entry '{}': {err}",
                path.display()
            ))
        })?;
        let identity = platform::symlink_file_identity(&path).map_err(|err| {
            AppError::io_error(format!(
                "Failed querying staging entry identity '{}': {err}",
                path.display()
            ))
        })?;

        if meta.file_type().is_symlink() {
            if in_git_dir || rel.components().count() <= 1 {
                return Err(AppError::io_error(
                    "Unexpected symbolic link inside clone staging wrapper or .git metadata",
                ));
            }
            let target = fs::read_link(&path).map_err(|err| {
                AppError::io_error(format!(
                    "Failed reading worktree symlink '{}': {err}",
                    path.display()
                ))
            })?;
            let digest = sha256_bytes_hex(target.as_os_str().as_encoded_bytes());
            out.insert(
                rel,
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::Symlink,
                    identity,
                    len: target.as_os_str().as_encoded_bytes().len() as u64,
                    sha256: Some(digest),
                },
            );
        } else if meta.is_dir() {
            let child_in_git = in_git_dir
                || (rel.components().count() == 2
                    && rel.file_name() == Some(OsStr::new(".git"))
                    && rel.parent() == Some(Path::new("repo")));
            out.insert(
                rel,
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::Dir,
                    identity,
                    len: 0,
                    sha256: None,
                },
            );
            capture_staging_manifest_recursive(root, &path, child_in_git, out)?;
        } else if meta.is_file() {
            let len = meta.len();
            let digest = sha256_file_stream(&path, len).map_err(|err| {
                AppError::io_error(format!(
                    "Failed hashing staging file '{}': {err}",
                    path.display()
                ))
            })?;
            out.insert(
                rel,
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::File,
                    identity,
                    len,
                    sha256: Some(digest),
                },
            );
        } else {
            return Err(AppError::io_error(format!(
                "Unsupported special file type in staging directory '{}'",
                path.display()
            )));
        }
    }
    Ok(())
}

fn capture_staging_content_manifest_sync(
    ctx: &CloneStagingContext,
) -> Result<StagingContentManifest, AppError> {
    let mut entries = HashMap::new();
    capture_staging_manifest_recursive(&ctx.staging_dir, &ctx.staging_dir, false, &mut entries)?;
    Ok(StagingContentManifest { entries })
}

#[derive(Debug, Clone)]
struct TrackedIndexBlob {
    mode: u32,
    oid: String,
}

#[derive(Debug, Clone)]
struct AuditedStagingFile {
    path: PathBuf,
    identity: platform::FileIdentity,
    expected_len: u64,
    is_symlink: bool,
}

#[derive(Debug, Clone)]
struct AuditedStagingDir {
    path: PathBuf,
    identity: platform::FileIdentity,
    depth: usize,
}

#[derive(Debug, Default)]
struct AuditedStagingDeletePlan {
    files: Vec<AuditedStagingFile>,
    dirs: Vec<AuditedStagingDir>,
}

fn is_lowercase_hex_str(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 校验 `.git/refs/**` 普通文件内容是否为合法 Git 引用（OID 或 `ref:` 符号引用），防止伪装普通文本文件藏入 `refs/`
fn is_valid_git_ref_file_content(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > 512 {
        return false;
    }
    let Ok(raw) = fs::read(path) else {
        return false;
    };
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with(b"ref:") {
        return trimmed.len() > 4 && !trimmed.contains(&0);
    }
    (trimmed.len() == 40 || trimmed.len() == 64) && trimmed.iter().all(u8::is_ascii_hexdigit)
}

/// 严格白名单校验全新 `git clone`（含中途取消半成品）允许出现在 `repo/.git` 内的目录与文件；
/// 任何外来新增文件（如 `repo/.git/notes.private`）一律返回 `false` 并保留现场。
fn is_allowed_fresh_clone_git_metadata_entry(
    rel_components: &[&str],
    is_dir: bool,
    full_path: &Path,
) -> bool {
    if rel_components.is_empty() {
        return false;
    }
    if is_dir {
        return match rel_components {
            ["branches"]
            | ["hooks"]
            | ["info"]
            | ["objects"]
            | ["refs"]
            | ["logs"]
            | ["reftable"]
            | ["objects", "info"]
            | ["objects", "pack"]
            | ["objects", "info", "commit-graphs"] => true,
            ["objects", shard] => {
                (shard.len() == 2 && is_lowercase_hex_str(shard)) || shard.starts_with("incoming-")
            }
            ["objects", incoming, sub] if incoming.starts_with("incoming-") => {
                *sub == "pack" || *sub == "info" || (sub.len() == 2 && is_lowercase_hex_str(sub))
            }
            ["refs", ns, ..] => matches!(*ns, "heads" | "remotes" | "tags"),
            ["logs", "refs", ..] => {
                rel_components.len() == 2
                    || matches!(rel_components[2], "heads" | "remotes" | "tags")
            }
            _ => false,
        };
    }

    match rel_components {
        [name] => matches!(
            *name,
            "HEAD"
                | "HEAD.lock"
                | "config"
                | "config.lock"
                | "description"
                | "index"
                | "index.lock"
                | "packed-refs"
                | "packed-refs.lock"
                | "FETCH_HEAD"
                | "shallow"
                | "shallow.lock"
        ),
        ["hooks", name] => name.ends_with(".sample"),
        ["info", name] => matches!(*name, "exclude" | "refs" | "attributes"),
        ["objects", "info", name] | ["objects", "info", "commit-graphs", name] => {
            matches!(*name, "packs" | "commit-graph" | "commit-graph-chain")
                || name.starts_with("graph-")
        }
        ["objects", "pack", name] => {
            name.starts_with("pack-")
                || name.starts_with("tmp_pack_")
                || name.starts_with("tmp_idx_")
                || name.starts_with("tmp_rev_")
                || name.starts_with("multi-pack-index")
        }
        ["objects", name] => {
            name.starts_with("tmp_pack_")
                || name.starts_with("tmp_idx_")
                || name.starts_with("tmp_obj_")
        }
        ["objects", shard, name] if shard.len() == 2 && is_lowercase_hex_str(shard) => {
            ((name.len() == 38 || name.len() == 62) && is_lowercase_hex_str(name))
                || name.starts_with("tmp_obj_")
        }
        ["objects", incoming, "pack", name] if incoming.starts_with("incoming-") => {
            name.starts_with("pack-")
                || name.starts_with("tmp_pack_")
                || name.starts_with("tmp_idx_")
                || name.starts_with("tmp_rev_")
        }
        ["objects", incoming, shard, name]
            if incoming.starts_with("incoming-")
                && shard.len() == 2
                && is_lowercase_hex_str(shard) =>
        {
            ((name.len() == 38 || name.len() == 62) && is_lowercase_hex_str(name))
                || name.starts_with("tmp_obj_")
        }
        ["refs", ns, rest @ ..]
            if !rest.is_empty() && matches!(*ns, "heads" | "remotes" | "tags") =>
        {
            let leaf = rest[rest.len() - 1];
            leaf.ends_with(".lock") || is_valid_git_ref_file_content(full_path)
        }
        ["reftable", name] => {
            matches!(*name, "tables.list" | "tables.list.lock")
                || name.ends_with(".ref")
                || name.ends_with(".ref.lock")
        }
        ["logs", "HEAD"] | ["logs", "HEAD.lock"] => true,
        ["logs", "refs", ns, rest @ ..]
            if !rest.is_empty() && matches!(*ns, "heads" | "remotes" | "tags") =>
        {
            true
        }
        _ => false,
    }
}

/// 核验单个暂存条目是否精确匹配克隆完成基线清单（若存在基线，禁止任何新增、替换或内容篡改）
fn verify_entry_against_manifest(
    staging_root: &Path,
    path: &Path,
    kind: ManifestEntryKind,
    identity: platform::FileIdentity,
    len: u64,
    manifest: Option<&StagingContentManifest>,
) -> bool {
    let Some(manifest) = manifest else {
        return true;
    };
    let Ok(rel) = path.strip_prefix(staging_root) else {
        return false;
    };
    let Some(expected) = manifest.entries.get(rel) else {
        return false;
    };
    if expected.kind != kind || expected.identity != identity || expected.len != len {
        return false;
    }
    match kind {
        ManifestEntryKind::Dir => true,
        ManifestEntryKind::File => {
            let Ok(actual_sha256) = sha256_file_stream(path, len) else {
                return false;
            };
            expected.sha256.as_deref() == Some(actual_sha256.as_str())
        }
        ManifestEntryKind::Symlink => {
            let Ok(target) = fs::read_link(path) else {
                return false;
            };
            let actual_sha256 = sha256_bytes_hex(target.as_os_str().as_encoded_bytes());
            expected.sha256.as_deref() == Some(actual_sha256.as_str())
        }
    }
}

/// 递归审计 `repo/.git` 管理目录：核验无符号链接、全部条目符合克隆白名单且匹配可选基线清单，并记录精确待删列表
fn audit_clone_git_dir_recursive_sync(
    staging_root: &Path,
    dir: &Path,
    rel_components: &mut Vec<String>,
    depth: usize,
    manifest: Option<&StagingContentManifest>,
    plan: &mut AuditedStagingDeletePlan,
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            return false;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
        let Some(name_str) = entry.file_name().to_str().map(ToString::to_string) else {
            return false;
        };
        let Ok(identity) = platform::symlink_file_identity(&path) else {
            return false;
        };

        rel_components.push(name_str);
        let rel_refs: Vec<&str> = rel_components.iter().map(String::as_str).collect();
        let ok = if meta.is_dir() {
            is_allowed_fresh_clone_git_metadata_entry(&rel_refs, true, &path)
                && verify_entry_against_manifest(
                    staging_root,
                    &path,
                    ManifestEntryKind::Dir,
                    identity,
                    0,
                    manifest,
                )
                && {
                    plan.dirs.push(AuditedStagingDir {
                        path: path.clone(),
                        identity,
                        depth,
                    });
                    audit_clone_git_dir_recursive_sync(
                        staging_root,
                        &path,
                        rel_components,
                        depth + 1,
                        manifest,
                        plan,
                    )
                }
        } else if meta.is_file() {
            let len = meta.len();
            let valid = is_allowed_fresh_clone_git_metadata_entry(&rel_refs, false, &path)
                && verify_entry_against_manifest(
                    staging_root,
                    &path,
                    ManifestEntryKind::File,
                    identity,
                    len,
                    manifest,
                );
            if valid {
                plan.files.push(AuditedStagingFile {
                    path: path.clone(),
                    identity,
                    expected_len: len,
                    is_symlink: false,
                });
            }
            valid
        } else {
            false
        };
        rel_components.pop();

        if !ok {
            return false;
        }
    }
    true
}

/// 解析 `git ls-files -s -z` 输出为精确索引 `(mode, oid)` 映射（拒绝任何冲突 stage != 0 或 gitlink）
// git ls-files -s -z 解析结果：精确索引 (mode, oid) 映射与已跟踪目录前缀集合
type CloneTrackedIndexBlobs = (HashMap<Vec<u8>, TrackedIndexBlob>, HashSet<Vec<u8>>);

fn parse_clone_tracked_index_blobs_z(stdout: &[u8]) -> Option<CloneTrackedIndexBlobs> {
    let mut tracked_files: HashMap<Vec<u8>, TrackedIndexBlob> = HashMap::new();
    let mut tracked_dir_prefixes: HashSet<Vec<u8>> = HashSet::new();

    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab_idx = record.iter().position(|&b| b == b'\t')?;
        let meta = &record[..tab_idx];
        let raw_path = &record[tab_idx + 1..];
        if raw_path.is_empty() {
            return None;
        }
        let mut meta_parts = meta.split(|&b| b == b' ');
        let mode_bytes = meta_parts.next()?;
        let oid_bytes = meta_parts.next()?;
        let stage_bytes = meta_parts.next()?;
        if meta_parts.next().is_some() || stage_bytes != b"0" {
            return None;
        }
        let mode_str = std::str::from_utf8(mode_bytes).ok()?;
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        if mode == 0o160000 {
            return None;
        }
        let oid_str = std::str::from_utf8(oid_bytes).ok()?;
        if !matches!(oid_str.len(), 40 | 64) || !oid_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        insert_parent_dir_prefixes(raw_path, &mut tracked_dir_prefixes);
        tracked_files.insert(
            raw_path.to_vec(),
            TrackedIndexBlob {
                mode,
                oid: oid_str.to_ascii_lowercase(),
            },
        );
    }

    Some((tracked_files, tracked_dir_prefixes))
}

/// 检查暂存目录顶层与 `repo/.git` 是否存在符号链接或未授权外来条目
enum StagingPreCleanupAudit {
    NotFound,
    CleanReadyToDelete(AuditedStagingDeletePlan),
    NeedsTrackedWorktreeCheck(AuditedStagingDeletePlan),
    Uncertain,
}

fn inspect_staging_dir_before_cleanup_sync(
    ctx: &CloneStagingContext,
    manifest: Option<&StagingContentManifest>,
) -> StagingPreCleanupAudit {
    match fs::symlink_metadata(&ctx.staging_dir) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return StagingPreCleanupAudit::NotFound,
        Err(_) => return StagingPreCleanupAudit::Uncertain,
    }

    if !verify_clone_staging_ownership_sync(ctx) {
        return StagingPreCleanupAudit::Uncertain;
    }

    let Ok(top_entries) = fs::read_dir(&ctx.staging_dir) else {
        return StagingPreCleanupAudit::Uncertain;
    };

    let mut has_repo_dir = false;
    let mut plan = AuditedStagingDeletePlan::default();
    for entry_res in top_entries {
        let Ok(entry) = entry_res else {
            return StagingPreCleanupAudit::Uncertain;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return StagingPreCleanupAudit::Uncertain;
        };
        if meta.file_type().is_symlink() {
            return StagingPreCleanupAudit::Uncertain;
        }
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            return StagingPreCleanupAudit::Uncertain;
        };
        if name == CLONE_OWNER_MARKER_FILE {
            if !meta.is_file() {
                return StagingPreCleanupAudit::Uncertain;
            }
            continue;
        }
        if name == "repo" {
            if !meta.is_dir() {
                return StagingPreCleanupAudit::Uncertain;
            }
            let Ok(repo_id) = platform::symlink_file_identity(&path) else {
                return StagingPreCleanupAudit::Uncertain;
            };
            if !verify_entry_against_manifest(
                &ctx.staging_dir,
                &path,
                ManifestEntryKind::Dir,
                repo_id,
                0,
                manifest,
            ) {
                return StagingPreCleanupAudit::Uncertain;
            }
            plan.dirs.push(AuditedStagingDir {
                path: path.clone(),
                identity: repo_id,
                depth: 0,
            });
            has_repo_dir = true;
            continue;
        }
        // 暂存包装目录顶层出现任何未授权外来文件或目录 -> 保留并上报 RetainedUncertain
        return StagingPreCleanupAudit::Uncertain;
    }

    if !has_repo_dir {
        return StagingPreCleanupAudit::CleanReadyToDelete(plan);
    }

    let Ok(repo_entries) = fs::read_dir(&ctx.clone_work_dir) else {
        return StagingPreCleanupAudit::Uncertain;
    };

    let mut has_non_git_entries = false;
    let mut has_git_dir = false;
    for entry_res in repo_entries {
        let Ok(entry) = entry_res else {
            return StagingPreCleanupAudit::Uncertain;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return StagingPreCleanupAudit::Uncertain;
        };
        if entry.file_name() == OsStr::new(".git") {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return StagingPreCleanupAudit::Uncertain;
            }
            let Ok(git_id) = platform::symlink_file_identity(&path) else {
                return StagingPreCleanupAudit::Uncertain;
            };
            if !verify_entry_against_manifest(
                &ctx.staging_dir,
                &path,
                ManifestEntryKind::Dir,
                git_id,
                0,
                manifest,
            ) {
                return StagingPreCleanupAudit::Uncertain;
            }
            plan.dirs.push(AuditedStagingDir {
                path: path.clone(),
                identity: git_id,
                depth: 1,
            });
            let mut rel_components = Vec::new();
            if !audit_clone_git_dir_recursive_sync(
                &ctx.staging_dir,
                &path,
                &mut rel_components,
                2,
                manifest,
                &mut plan,
            ) {
                return StagingPreCleanupAudit::Uncertain;
            }
            has_git_dir = true;
        } else {
            has_non_git_entries = true;
        }
    }

    if !has_non_git_entries {
        return StagingPreCleanupAudit::CleanReadyToDelete(plan);
    }

    // 工作树中出现非 `.git` 条目：必须存在真实 `.git/index` 文件才能逐项核验类型与内容哈希
    let index_path = ctx.clone_work_dir.join(".git").join("index");
    let has_real_index = has_git_dir
        && fs::symlink_metadata(&index_path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file());
    if !has_real_index {
        return StagingPreCleanupAudit::Uncertain;
    }

    StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(plan)
}

/// 递归核验暂存工作树内每个非 `.git` 条目的文件类型、精确 Git blob 内容哈希与基线清单，
/// 彻底拦截任何已跟踪文件改写、未跟踪外来文件、外来空目录或类型替换攻击。
#[allow(clippy::too_many_arguments)]
fn audit_worktree_matches_tracked_index_sync(
    staging_root: &Path,
    dir: &Path,
    rel_prefix: &[u8],
    is_repo_root: bool,
    depth: usize,
    tracked_files: &HashMap<Vec<u8>, TrackedIndexBlob>,
    tracked_dir_prefixes: &HashSet<Vec<u8>>,
    autocrlf_true: bool,
    manifest: Option<&StagingContentManifest>,
    plan: &mut AuditedStagingDeletePlan,
) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            return false;
        };
        let name_os = entry.file_name();
        if is_repo_root && name_os == OsStr::new(".git") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        let Ok(identity) = platform::symlink_file_identity(&path) else {
            return false;
        };
        let name_bytes = name_os.as_encoded_bytes();
        let rel_path = if rel_prefix.is_empty() {
            name_bytes.to_vec()
        } else {
            let mut joined = Vec::with_capacity(rel_prefix.len() + 1 + name_bytes.len());
            joined.extend_from_slice(rel_prefix);
            joined.push(b'/');
            joined.extend_from_slice(name_bytes);
            joined
        };

        if meta.file_type().is_symlink() {
            let Some(expected) = tracked_files.get(&rel_path) else {
                return false;
            };
            if expected.mode != 0o120000 {
                return false;
            }
            let Ok(target) = fs::read_link(&path) else {
                return false;
            };
            let target_bytes = target.as_os_str().as_encoded_bytes();
            let actual_oid = compute_git_blob_oid_from_bytes(target_bytes, expected.oid.len());
            if actual_oid.as_deref() != Some(expected.oid.as_str()) {
                return false;
            }
            if !verify_entry_against_manifest(
                staging_root,
                &path,
                ManifestEntryKind::Symlink,
                identity,
                target_bytes.len() as u64,
                manifest,
            ) {
                return false;
            }
            plan.files.push(AuditedStagingFile {
                path,
                identity,
                expected_len: target_bytes.len() as u64,
                is_symlink: true,
            });
            continue;
        }
        if meta.is_dir() {
            if !tracked_dir_prefixes.contains(&rel_path) {
                return false;
            }
            if !verify_entry_against_manifest(
                staging_root,
                &path,
                ManifestEntryKind::Dir,
                identity,
                0,
                manifest,
            ) {
                return false;
            }
            plan.dirs.push(AuditedStagingDir {
                path: path.clone(),
                identity,
                depth,
            });
            if !audit_worktree_matches_tracked_index_sync(
                staging_root,
                &path,
                &rel_path,
                false,
                depth + 1,
                tracked_files,
                tracked_dir_prefixes,
                autocrlf_true,
                manifest,
                plan,
            ) {
                return false;
            }
            continue;
        }
        if meta.is_file() {
            let Some(expected) = tracked_files.get(&rel_path) else {
                return false;
            };
            if !matches!(expected.mode, 0o100644 | 0o100755) {
                return false;
            }
            let len = meta.len();
            let Ok(raw_oid) = compute_git_blob_oid_from_file(&path, len, expected.oid.len()) else {
                return false;
            };
            let content_matches = if raw_oid.as_deref() == Some(expected.oid.as_str()) {
                true
            } else if autocrlf_true {
                compute_git_blob_oid_crlf_to_lf(&path, expected.oid.len())
                    .ok()
                    .flatten()
                    .as_deref()
                    == Some(expected.oid.as_str())
            } else {
                false
            };
            if !content_matches {
                return false;
            }
            if !verify_entry_against_manifest(
                staging_root,
                &path,
                ManifestEntryKind::File,
                identity,
                len,
                manifest,
            ) {
                return false;
            }
            plan.files.push(AuditedStagingFile {
                path,
                identity,
                expected_len: len,
                is_symlink: false,
            });
            continue;
        }
        return false;
    }
    true
}

/// 严格按已审计文件与目录清单执行自底向上非递归删除（零 `remove_dir_all`）：
/// - 删除每个单文件前复核底层节点身份、类型与长度，不一致立即中止并保留现场；
/// - 目录按深度倒序调用非递归 `fs::remove_dir`，若审计至删除期间出现任何外插条目内核级原子拒删并返回 `RetainedUncertain`。
fn safe_remove_audited_staging_tree_sync(
    ctx: &CloneStagingContext,
    mut plan: AuditedStagingDeletePlan,
) -> CloneCleanupStatus {
    if !verify_clone_staging_ownership_sync(ctx) {
        return CloneCleanupStatus::RetainedUncertain;
    }

    for file in &plan.files {
        let Ok(meta) = fs::symlink_metadata(&file.path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        if meta.file_type().is_symlink() != file.is_symlink {
            return CloneCleanupStatus::RetainedUncertain;
        }
        if !file.is_symlink && (!meta.is_file() || meta.len() != file.expected_len) {
            return CloneCleanupStatus::RetainedUncertain;
        }
        if platform::symlink_file_identity(&file.path).ok() != Some(file.identity) {
            return CloneCleanupStatus::RetainedUncertain;
        }
        if !file.is_symlink && meta.permissions().readonly() {
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            // Windows 删除只读文件前必须清除只读属性；此处仅作用于本次克隆已审计归属的半成品文件
            perms.set_readonly(false);
            let _ = fs::set_permissions(&file.path, perms);
        }
        let removed = if file.is_symlink {
            fs::remove_file(&file.path).or_else(|err| {
                if meta.is_dir() {
                    fs::remove_dir(&file.path)
                } else {
                    Err(err)
                }
            })
        } else {
            fs::remove_file(&file.path)
        };
        if removed.is_err() {
            return CloneCleanupStatus::CleanupFailed;
        }
    }

    plan.dirs.sort_by_key(|d| std::cmp::Reverse(d.depth));
    for dir in &plan.dirs {
        let Ok(meta) = fs::symlink_metadata(&dir.path) else {
            return CloneCleanupStatus::RetainedUncertain;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return CloneCleanupStatus::RetainedUncertain;
        }
        if platform::symlink_file_identity(&dir.path).ok() != Some(dir.identity) {
            return CloneCleanupStatus::RetainedUncertain;
        }
        match fs::remove_dir(&dir.path) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => {
                return CloneCleanupStatus::RetainedUncertain;
            }
            Err(_) => return CloneCleanupStatus::CleanupFailed,
        }
    }

    if !verify_clone_staging_ownership_sync(ctx) {
        return CloneCleanupStatus::RetainedUncertain;
    }
    let marker_path = ctx.staging_dir.join(CLONE_OWNER_MARKER_FILE);
    if fs::remove_file(&marker_path).is_err() {
        return CloneCleanupStatus::CleanupFailed;
    }
    match fs::remove_dir(&ctx.staging_dir) {
        Ok(()) if fs::symlink_metadata(&ctx.staging_dir).is_err() => CloneCleanupStatus::Cleaned,
        Err(err) if err.kind() == ErrorKind::DirectoryNotEmpty => {
            CloneCleanupStatus::RetainedUncertain
        }
        _ => CloneCleanupStatus::CleanupFailed,
    }
}

/// 执行严格受控的克隆半成品暂存目录清理（完整核验归属标记、`.git` 白名单、工作树文件类型与内容哈希及可选基线清单；存疑一律保留并回报 `RetainedUncertain`）
async fn cleanup_clone_staging_dir_async(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
    post_clone_manifest: Option<Arc<StagingContentManifest>>,
) -> (CloneCleanupStatus, Option<String>) {
    let retained_display = sanitize_retained_temp_path(Some(ctx.display_staging_path()));
    let ctx_pre = ctx.clone();
    let manifest_pre = post_clone_manifest.clone();
    let pre_audit = tokio::task::spawn_blocking(move || {
        inspect_staging_dir_before_cleanup_sync(&ctx_pre, manifest_pre.as_deref())
    })
    .await
    .unwrap_or(StagingPreCleanupAudit::Uncertain);

    let audited_plan = match pre_audit {
        StagingPreCleanupAudit::NotFound => return (CloneCleanupStatus::NotNeeded, None),
        StagingPreCleanupAudit::Uncertain => {
            return (CloneCleanupStatus::RetainedUncertain, retained_display);
        }
        StagingPreCleanupAudit::CleanReadyToDelete(plan) => plan,
        StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(mut plan) => {
            // 纯只读查询暂存仓库 `.git/index` 中的全部追踪条目（模式 + 对象 OID）与 `core.autocrlf` 设置
            let runner = ProcessRunner::new(env_state.clone());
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
            let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
            let mut cmd = runner.build_git_std_command(
                None,
                &arg_refs,
                Some(&ctx.clone_work_dir),
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            cmd.env(
                "GIT_DIR",
                path_for_git_env(&ctx.clone_work_dir.join(".git")),
            );
            cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.clone_work_dir));
            cmd.env("LC_ALL", "C").env("LANG", "C");

            let Ok(output) = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };
            if !output.success {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            }

            let Some((tracked_files, tracked_dir_prefixes)) =
                parse_clone_tracked_index_blobs_z(&output.stdout)
            else {
                return (CloneCleanupStatus::RetainedUncertain, retained_display);
            };

            let autocrlf_true = {
                let cfg_args = [
                    OsString::from("--no-optional-locks"),
                    OsString::from("config"),
                    OsString::from("--get"),
                    OsString::from("core.autocrlf"),
                ];
                let cfg_refs: Vec<&OsStr> = cfg_args.iter().map(OsString::as_os_str).collect();
                let mut cfg_cmd = runner.build_git_std_command(
                    None,
                    &cfg_refs,
                    Some(&ctx.clone_work_dir),
                    AuthMode::BackgroundNonInteractive,
                    PathResolutionMode::BuiltinFastPaths,
                );
                cfg_cmd.env(
                    "GIT_DIR",
                    path_for_git_env(&ctx.clone_work_dir.join(".git")),
                );
                cfg_cmd.env("LC_ALL", "C").env("LANG", "C");
                runner
                    .run_command(cfg_cmd, None, Some(AUX_GIT_TIMEOUT))
                    .await
                    .ok()
                    .filter(|o| o.success)
                    .is_some_and(|o| o.stdout_lossy().trim().eq_ignore_ascii_case("true"))
            };

            let ctx_verify = ctx.clone();
            let manifest_verify = post_clone_manifest.clone();
            let audited = tokio::task::spawn_blocking(move || {
                if !verify_clone_staging_ownership_sync(&ctx_verify) {
                    return None;
                }
                if audit_worktree_matches_tracked_index_sync(
                    &ctx_verify.staging_dir,
                    &ctx_verify.clone_work_dir,
                    b"",
                    true,
                    1,
                    &tracked_files,
                    &tracked_dir_prefixes,
                    autocrlf_true,
                    manifest_verify.as_deref(),
                    &mut plan,
                ) {
                    Some(plan)
                } else {
                    None
                }
            })
            .await
            .ok()
            .flatten();

            match audited {
                Some(verified_plan) => verified_plan,
                None => return (CloneCleanupStatus::RetainedUncertain, retained_display),
            }
        }
    };

    let ctx_delete = ctx.clone();
    let delete_outcome = tokio::task::spawn_blocking(move || {
        safe_remove_audited_staging_tree_sync(&ctx_delete, audited_plan)
    })
    .await
    .unwrap_or(CloneCleanupStatus::CleanupFailed);

    match delete_outcome {
        CloneCleanupStatus::Cleaned => (CloneCleanupStatus::Cleaned, None),
        CloneCleanupStatus::NotNeeded => (CloneCleanupStatus::NotNeeded, None),
        CloneCleanupStatus::RetainedUncertain => {
            (CloneCleanupStatus::RetainedUncertain, retained_display)
        }
        CloneCleanupStatus::CleanupFailed => (CloneCleanupStatus::CleanupFailed, retained_display),
    }
}

/// Verifying 阶段通过校验后冻结的克隆产物精确身份（防范交付前或登记前被替换为另一普通仓库）
#[derive(Debug, Clone, PartialEq, Eq)]
struct VerifiedCloneArtifactIdentity {
    work_dir_identity: platform::FileIdentity,
    git_dir_identity: platform::FileIdentity,
    head_file_identity: platform::FileIdentity,
    head_raw_bytes: Vec<u8>,
    config_file_identity: platform::FileIdentity,
    config_raw_bytes: Vec<u8>,
    resolved_head_oid: Option<String>,
}

/// 核验指定仓库目录是否与 Verifying 阶段冻结的工作目录、gitdir、HEAD 与 config 身份精确匹配
fn verify_clone_artifact_identity_sync(
    repo_dir: &Path,
    expected: &VerifiedCloneArtifactIdentity,
    env_state: &EnvFixState,
) -> Result<(), AppError> {
    let work_meta = fs::symlink_metadata(repo_dir).map_err(|err| {
        AppError::io_error(format!(
            "Verified cloned repository missing at '{}': {err}",
            repo_dir.display()
        ))
    })?;
    if work_meta.file_type().is_symlink() || !work_meta.is_dir() {
        return Err(AppError::repo_conflict(
            "Cloned repository worktree path is no longer a regular directory",
            None,
            None,
            None,
        ));
    }
    let actual_work_id = platform::symlink_file_identity(repo_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned worktree identity '{}': {err}",
            repo_dir.display()
        ))
    })?;
    if actual_work_id != expected.work_dir_identity {
        return Err(AppError::repo_conflict(
            "Cloned repository worktree directory identity drifted before delivery; refusing to deliver",
            None,
            None,
            None,
        ));
    }

    let dot_git = repo_dir.join(".git");
    let git_meta = fs::symlink_metadata(&dot_git).map_err(|err| {
        AppError::repo_conflict(
            format!("Cloned repository .git directory missing before delivery: {err}"),
            None,
            None,
            None,
        )
    })?;
    if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
        return Err(AppError::repo_conflict(
            "Cloned repository .git entry is no longer a regular directory",
            None,
            None,
            None,
        ));
    }
    let actual_git_id = platform::symlink_file_identity(&dot_git).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git directory identity '{}': {err}",
            dot_git.display()
        ))
    })?;
    if actual_git_id != expected.git_dir_identity {
        return Err(AppError::repo_conflict(
            "Cloned repository .git directory identity drifted before delivery; refusing to deliver",
            None,
            None,
            None,
        ));
    }

    let head_path = dot_git.join("HEAD");
    let head_meta = fs::symlink_metadata(&head_path).map_err(|err| {
        AppError::repo_conflict(
            format!("Cloned repository .git/HEAD missing before delivery: {err}"),
            None,
            None,
            None,
        )
    })?;
    if head_meta.file_type().is_symlink()
        || !head_meta.is_file()
        || platform::symlink_file_identity(&head_path).ok() != Some(expected.head_file_identity)
        || fs::read(&head_path).ok().as_deref() != Some(expected.head_raw_bytes.as_slice())
    {
        return Err(AppError::repo_conflict(
            "Cloned repository .git/HEAD identity or content drifted before delivery",
            None,
            None,
            None,
        ));
    }

    let config_path = dot_git.join("config");
    let config_meta = fs::symlink_metadata(&config_path).map_err(|err| {
        AppError::repo_conflict(
            format!("Cloned repository .git/config missing before delivery: {err}"),
            None,
            None,
            None,
        )
    })?;
    if config_meta.file_type().is_symlink()
        || !config_meta.is_file()
        || platform::symlink_file_identity(&config_path).ok() != Some(expected.config_file_identity)
        || fs::read(&config_path).ok().as_deref() != Some(expected.config_raw_bytes.as_slice())
    {
        return Err(AppError::repo_conflict(
            "Cloned repository .git/config identity or content drifted before delivery",
            None,
            None,
            None,
        ));
    }

    let probe = state::probe_repo_state_with_env(repo_dir, env_state)?;
    if probe.head_oid != expected.resolved_head_oid {
        return Err(AppError::repo_conflict(
            "Cloned repository HEAD OID drifted before delivery; refusing to deliver",
            None,
            None,
            None,
        ));
    }
    Ok(())
}

/// 校验克隆完成后的暂存仓库 `.git` 结构完整性，冻结工作目录/gitdir/HEAD 身份并采集清理保护基线清单
fn verify_cloned_staging_repo_sync(
    ctx: &CloneStagingContext,
    env_state: &EnvFixState,
) -> Result<(VerifiedCloneArtifactIdentity, StagingContentManifest), AppError> {
    if !verify_clone_staging_ownership_sync(ctx) {
        return Err(AppError::io_error(
            "Clone staging directory ownership verification failed before delivery",
        ));
    }

    let repo_meta = fs::symlink_metadata(&ctx.clone_work_dir).map_err(|err| {
        AppError::io_error(format!(
            "Cloned repository directory missing at '{}': {err}",
            ctx.clone_work_dir.display()
        ))
    })?;
    if repo_meta.file_type().is_symlink() || !repo_meta.is_dir() {
        return Err(AppError::io_error(
            "Cloned repository path is not a regular directory",
        ));
    }
    let work_dir_identity =
        platform::symlink_file_identity(&ctx.clone_work_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed querying cloned worktree identity '{}': {err}",
                ctx.clone_work_dir.display()
            ))
        })?;

    let dot_git = ctx.clone_work_dir.join(".git");
    let git_meta = fs::symlink_metadata(&dot_git).map_err(|err| {
        AppError::io_error(format!(
            "Cloned repository missing .git metadata directory: {err}"
        ))
    })?;
    if git_meta.file_type().is_symlink() || !git_meta.is_dir() {
        return Err(AppError::io_error(
            "Cloned repository .git entry is not a regular directory",
        ));
    }
    if !tree_contains_no_symlinks(&dot_git).unwrap_or(false) {
        return Err(AppError::io_error(
            "Cloned repository .git directory contains unexpected symbolic links",
        ));
    }
    let git_dir_identity = platform::symlink_file_identity(&dot_git).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git identity '{}': {err}",
            dot_git.display()
        ))
    })?;

    let head_path = dot_git.join("HEAD");
    let head_meta = fs::symlink_metadata(&head_path)
        .map_err(|err| AppError::io_error(format!("Cloned repository missing .git/HEAD: {err}")))?;
    if head_meta.file_type().is_symlink() || !head_meta.is_file() || head_meta.len() == 0 {
        return Err(AppError::io_error(
            "Cloned repository .git/HEAD is invalid or empty",
        ));
    }
    let head_file_identity = platform::symlink_file_identity(&head_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git/HEAD identity '{}': {err}",
            head_path.display()
        ))
    })?;
    let head_raw_bytes = fs::read(&head_path)
        .map_err(|err| AppError::io_error(format!("Failed reading cloned .git/HEAD: {err}")))?;

    let objects_meta = fs::symlink_metadata(dot_git.join("objects")).map_err(|err| {
        AppError::io_error(format!("Cloned repository missing .git/objects: {err}"))
    })?;
    if objects_meta.file_type().is_symlink() || !objects_meta.is_dir() {
        return Err(AppError::io_error(
            "Cloned repository .git/objects is not a regular directory",
        ));
    }

    let has_valid_refs = fs::symlink_metadata(dot_git.join("refs"))
        .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        || fs::symlink_metadata(dot_git.join("reftable"))
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir());
    if !has_valid_refs {
        return Err(AppError::io_error(
            "Cloned repository missing valid .git/refs or .git/reftable directory",
        ));
    }

    let config_path = dot_git.join("config");
    let config_meta = fs::symlink_metadata(&config_path).map_err(|err| {
        AppError::io_error(format!("Cloned repository missing .git/config: {err}"))
    })?;
    if config_meta.file_type().is_symlink() || !config_meta.is_file() {
        return Err(AppError::io_error(
            "Cloned repository .git/config is not a regular file",
        ));
    }
    let config_file_identity = platform::symlink_file_identity(&config_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed querying cloned .git/config identity '{}': {err}",
            config_path.display()
        ))
    })?;
    let config_raw_bytes = fs::read(&config_path)
        .map_err(|err| AppError::io_error(format!("Failed reading cloned .git/config: {err}")))?;

    let _ = state::resolve_git_paths(&ctx.clone_work_dir)?;
    let probe = state::probe_repo_state_with_env(&ctx.clone_work_dir, env_state)?;
    let manifest = capture_staging_content_manifest_sync(ctx)?;

    Ok((
        VerifiedCloneArtifactIdentity {
            work_dir_identity,
            git_dir_identity,
            head_file_identity,
            head_raw_bytes,
            config_file_identity,
            config_raw_bytes,
            resolved_head_oid: probe.head_oid,
        },
        manifest,
    ))
}

/// 交付成功后仅安全删除暂存包装目录内我们创建的归属标记文件与空包装目录（非递归，绝不误删外来文件）
fn remove_staging_wrapper_after_delivery_sync(ctx: &CloneStagingContext) {
    if !verify_clone_staging_ownership_sync(ctx) {
        return;
    }
    let marker_path = ctx.staging_dir.join(CLONE_OWNER_MARKER_FILE);
    if let Ok(meta) = fs::symlink_metadata(&marker_path) {
        if !meta.file_type().is_symlink() && meta.is_file() {
            let _ = fs::remove_file(&marker_path);
        }
    }
    let _ = fs::remove_dir(&ctx.staging_dir);
}

/// `git clone --progress` 命令构造参数集合
struct CloneGitCommandParams<'a> {
    remote_url: &'a str,
    branch: Option<&'a str>,
    auth_mode: SyncAuthMode,
    staging_dir: &'a Path,
    clone_work_dir: &'a Path,
    extra_clone_args: &'a [OsString],
    extra_envs: &'a [(OsString, OsString)],
}

/// 构造 `git clone --progress` 命令（强制 `LC_ALL=C`/`LANG=C`，并按 `SyncAuthMode` 精确配置前后台认证策略）
fn build_clone_git_command(
    runner: &ProcessRunner,
    params: &CloneGitCommandParams<'_>,
) -> std::process::Command {
    let platform_auth = match params.auth_mode {
        SyncAuthMode::ForegroundInteractive => AuthMode::ForegroundInteractive,
        SyncAuthMode::NonInteractive => AuthMode::BackgroundNonInteractive,
    };

    let mut args = vec![
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("clone"),
        OsString::from("--progress"),
    ];
    if let Some(branch_name) = params.branch {
        args.push(OsString::from("--branch"));
        args.push(OsString::from(branch_name));
    }
    for extra in params.extra_clone_args {
        args.push(extra.clone());
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(params.remote_url));
    args.push(path_for_git_env(params.clone_work_dir));

    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(params.staging_dir),
        platform_auth,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("LC_ALL", "C").env("LANG", "C");
    for (key, val) in params.extra_envs {
        cmd.env(key, val);
    }
    cmd
}

/// 根据 `git clone` stderr 输出区分认证失败、取消、超时与通用 Git CLI 失败（强制脱敏）
fn classify_clone_error(
    output: &CommandOutput,
    operation_id: &str,
    termination_detail: Option<&str>,
) -> AppError {
    if let Some(detail) = termination_detail {
        let mut err = AppError::io_error(format!(
            "Failed to confirm git clone process tree exit: {detail}"
        ));
        err.operation_id = Some(operation_id.to_string());
        return err;
    }
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            "git clone cancelled",
            None,
            None,
        );
    }
    if !output.timed_out {
        let raw_stderr = output.stderr_lossy();
        let lower = raw_stderr.to_ascii_lowercase();
        let is_auth_failure = lower.contains("authentication failed")
            || lower.contains("could not read username")
            || lower.contains("could not read password")
            || lower.contains("terminal prompts disabled")
            || lower.contains("permission denied (publickey")
            || lower.contains("host key verification failed")
            || lower.contains("http basic: access denied")
            || lower.contains("invalid username or password")
            || lower.contains("invalid username or token");
        if is_auth_failure {
            let clean_stderr = output.sanitized_stderr();
            let msg = if clean_stderr.trim().is_empty() {
                "Remote authentication failed during git clone".to_string()
            } else {
                format!(
                    "Remote authentication failed during git clone: {}",
                    clean_stderr.trim()
                )
            };
            let mut err = AppError::auth_failed(msg, Some(clean_stderr));
            err.operation_id = Some(operation_id.to_string());
            return err;
        }
    }
    output.to_git_error("git clone failed", Some(operation_id.to_string()))
}

// ----------------------------------------------------------------------------
// Clone stderr 增量消费与有界诊断尾部（P2-08）及进程树三态退出确认（P0-04）
// ----------------------------------------------------------------------------

/// 固定容量有界字节尾部缓冲（超出上限立即淘汰最旧字节，保持严格 O(1) 内存占用）
#[derive(Debug, Clone)]
struct BoundedByteTail {
    cap: usize,
    buf: VecDeque<u8>,
    #[allow(dead_code)]
    total_bytes_seen: u64,
    #[allow(dead_code)]
    truncated: bool,
}

impl BoundedByteTail {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            buf: VecDeque::with_capacity(cap.min(4096)),
            total_bytes_seen: 0,
            truncated: false,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.total_bytes_seen = self.total_bytes_seen.saturating_add(bytes.len() as u64);
        if self.cap == 0 {
            self.truncated = true;
            return;
        }
        if bytes.len() >= self.cap {
            self.buf.clear();
            let start = bytes.len() - self.cap;
            self.buf.extend(&bytes[start..]);
            self.truncated = true;
            return;
        }
        let needed = self.buf.len().saturating_add(bytes.len());
        if needed > self.cap {
            let drop_count = needed - self.cap;
            self.buf.drain(..drop_count);
            self.truncated = true;
        }
        self.buf.extend(bytes);
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buf.len()
    }

    #[cfg(test)]
    fn total_bytes_seen(&self) -> u64 {
        self.total_bytes_seen
    }

    #[cfg(test)]
    fn is_truncated(&self) -> bool {
        self.truncated
    }

    fn take_bytes(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.buf.len());
        let (a, b) = self.buf.as_slices();
        out.extend_from_slice(a);
        out.extend_from_slice(b);
        self.buf.clear();
        out
    }
}

/// 克隆 stderr 增量消费者：每次分片即时驱动 `CloneProgressStreamAccumulator` 解析并释放已消费字节，
/// 仅保留受控长度的未完成行分片与 64 KiB 有界诊断尾部，彻底消除长克隆无限内存增长。
struct CloneStderrIncrementalConsumer {
    acc: CloneProgressStreamAccumulator,
    unbroken_line_bytes: usize,
    discarding_oversized_line: bool,
    diagnostic_tail: BoundedByteTail,
    emitter: Arc<CloneFrameEmitter>,
    closed: Arc<AtomicBool>,
}

impl CloneStderrIncrementalConsumer {
    fn new(emitter: Arc<CloneFrameEmitter>, closed: Arc<AtomicBool>, tail_cap: usize) -> Self {
        Self {
            acc: CloneProgressStreamAccumulator::new(),
            unbroken_line_bytes: 0,
            discarding_oversized_line: false,
            diagnostic_tail: BoundedByteTail::new(tail_cap),
            emitter,
            closed,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.diagnostic_tail.push_bytes(bytes);

        if self.closed.load(Ordering::Acquire) {
            self.acc = CloneProgressStreamAccumulator::new();
            self.unbroken_line_bytes = 0;
            self.discarding_oversized_line = false;
            return;
        }

        let mut offset = 0usize;
        while offset < bytes.len() {
            if self.discarding_oversized_line {
                if let Some(rel_sep) = bytes[offset..]
                    .iter()
                    .position(|&b| b == b'\r' || b == b'\n')
                {
                    offset += rel_sep + 1;
                    self.discarding_oversized_line = false;
                    self.unbroken_line_bytes = 0;
                    continue;
                } else {
                    break;
                }
            }

            let slice = &bytes[offset..];
            if let Some(last_sep) = slice.iter().rposition(|&b| b == b'\r' || b == b'\n') {
                let trailing_after_sep = slice.len() - (last_sep + 1);
                if trailing_after_sep > MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES {
                    let ready = &slice[..=last_sep];
                    for parsed in self.acc.push_bytes(ready) {
                        if self.closed.load(Ordering::Acquire) {
                            return;
                        }
                        self.emitter.emit_progress(
                            parsed.phase,
                            parsed.percent,
                            parsed.received,
                            parsed.total,
                            parsed.message,
                        );
                    }
                    self.acc = CloneProgressStreamAccumulator::new();
                    self.unbroken_line_bytes = 0;
                    self.discarding_oversized_line = true;
                    break;
                }
                for parsed in self.acc.push_bytes(slice) {
                    if self.closed.load(Ordering::Acquire) {
                        return;
                    }
                    self.emitter.emit_progress(
                        parsed.phase,
                        parsed.percent,
                        parsed.received,
                        parsed.total,
                        parsed.message,
                    );
                }
                self.unbroken_line_bytes = trailing_after_sep;
                break;
            } else {
                let next_unbroken = self.unbroken_line_bytes.saturating_add(slice.len());
                if next_unbroken > MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES {
                    self.acc = CloneProgressStreamAccumulator::new();
                    self.unbroken_line_bytes = 0;
                    self.discarding_oversized_line = true;
                    break;
                }
                for parsed in self.acc.push_bytes(slice) {
                    if self.closed.load(Ordering::Acquire) {
                        return;
                    }
                    self.emitter.emit_progress(
                        parsed.phase,
                        parsed.percent,
                        parsed.received,
                        parsed.total,
                        parsed.message,
                    );
                }
                self.unbroken_line_bytes = next_unbroken;
                break;
            }
        }
    }

    fn finish_and_take_tail(&mut self) -> Vec<u8> {
        if !self.closed.load(Ordering::Acquire) && !self.discarding_oversized_line {
            for parsed in self.acc.finish() {
                if self.closed.load(Ordering::Acquire) {
                    break;
                }
                self.emitter.emit_progress(
                    parsed.phase,
                    parsed.percent,
                    parsed.received,
                    parsed.total,
                    parsed.message,
                );
            }
        }
        self.acc = CloneProgressStreamAccumulator::new();
        self.unbroken_line_bytes = 0;
        self.discarding_oversized_line = false;
        self.diagnostic_tail.take_bytes()
    }
}

/// 克隆进程树退出确认显式三态（严禁在 `StartedExitUnconfirmed` 状态下进入暂存目录清理）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloneProcessTreeExitState {
    /// 子进程尚未启动（例如 spawn 前取消或 spawn 失败），不存在需确认退出的进程树
    NotStarted,
    /// 子进程已启动，尚未严格证明整棵进程树（含关闭管道的后代）已退出
    StartedExitUnconfirmed,
    /// 已通过平台进程树监管能力严格证明整棵进程树完全退出且无管道读取失败
    ConfirmedTreeExited,
}

impl CloneProcessTreeExitState {
    /// 仅当未启动或已严格确认整树退出时，才允许进入暂存目录安全清理
    fn can_safely_cleanup(self) -> bool {
        matches!(self, Self::NotStarted | Self::ConfirmedTreeExited)
    }
}

/// 克隆受监管进程句柄保留器：当根进程正常退出但仍存在未确认退出的后代进程时保留至最终裁决，
/// 确保 Verifying/Delivering 阶段取消或失败时仍能通过平台监管能力显式终止并核验整棵进程树。
struct CloneRetainedSupervision {
    child: platform::SupervisedAsyncChild,
    pipe_monitor: platform::PipeEofMonitor,
    stdout_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    stderr_task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    guard: WriteProcessTreeGuard,
    status_opt: Option<std::process::ExitStatus>,
}

impl CloneRetainedSupervision {
    async fn terminate_and_confirm_exited(
        &mut self,
        grace: Duration,
        confirm_timeout: Duration,
    ) -> (CloneProcessTreeExitState, Option<String>) {
        if self.status_opt.is_none() {
            if let Ok(Some(exit_status)) = self.child.try_wait() {
                self.status_opt = Some(exit_status);
            }
        }
        let root_exited_early = self.status_opt.is_some();
        let term_outcome = if let Some(tree) = self.guard.tree.as_mut() {
            tree.terminate_tree_async(root_exited_early, grace, confirm_timeout, || {
                if self.status_opt.is_none() {
                    if let Ok(Some(exit_status)) = self.child.try_wait() {
                        self.status_opt = Some(exit_status);
                    }
                }
            })
            .await
        } else {
            return (
                CloneProcessTreeExitState::StartedExitUnconfirmed,
                Some("Missing supervised process tree handle".to_string()),
            );
        };

        match term_outcome {
            platform::TerminationOutcome::ConfirmedExited => {
                if self.status_opt.is_none() {
                    if let Ok(Ok(status)) =
                        tokio::time::timeout(confirm_timeout, self.child.wait()).await
                    {
                        self.status_opt = Some(status);
                    }
                }
                let post_drain = drain_streams_bounded(
                    &mut self.stdout_task,
                    &mut self.stderr_task,
                    &self.pipe_monitor,
                    PIPE_DRAIN_TIMEOUT,
                    true,
                )
                .await;
                self.guard.completed_cleanly = true;
                match post_drain {
                    Ok(out)
                        if !out.timed_out
                            && !self.pipe_monitor.has_read_failure()
                            && self.pipe_monitor.all_pipes_eof() =>
                    {
                        (CloneProcessTreeExitState::ConfirmedTreeExited, None)
                    }
                    Ok(_) => (
                        CloneProcessTreeExitState::StartedExitUnconfirmed,
                        Some(
                            "Post-termination stdout/stderr drain did not confirm EOF".to_string(),
                        ),
                    ),
                    Err(err) => (
                        CloneProcessTreeExitState::StartedExitUnconfirmed,
                        Some(err.message),
                    ),
                }
            }
            platform::TerminationOutcome::TerminationFailed(detail)
            | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                let _ = self.child.start_kill();
                if self.status_opt.is_none() {
                    let _ =
                        tokio::time::timeout(Duration::from_millis(100), self.child.wait()).await;
                }
                if let Some(handle) = self.stdout_task.take() {
                    handle.abort();
                    if !self.pipe_monitor.is_stdout_eof() {
                        self.pipe_monitor.mark_stdout_failed();
                    }
                }
                if let Some(handle) = self.stderr_task.take() {
                    handle.abort();
                    if !self.pipe_monitor.is_stderr_eof() {
                        self.pipe_monitor.mark_stderr_failed();
                    }
                }
                self.guard.completed_cleanly = true;
                (
                    CloneProcessTreeExitState::StartedExitUnconfirmed,
                    Some(detail),
                )
            }
        }
    }

    fn disarm_on_completed(mut self) {
        self.guard.completed_cleanly = true;
    }
}

struct CloneGitExecOutcome {
    output: CommandOutput,
    tree_exit_state: CloneProcessTreeExitState,
    termination_detail: Option<String>,
    retained_supervision: Option<CloneRetainedSupervision>,
}

impl CloneGitExecOutcome {
    /// 进入暂存目录清理前的最终整树退出裁决：
    /// 仅在 `NotStarted` 或通过平台监管能力明确证明 `ConfirmedTreeExited` 后才允许清理，
    /// 否则保持 `StartedExitUnconfirmed`，由上层统一返回 `RetainedUncertain`。
    async fn resolve_tree_exit_before_cleanup(&mut self) -> CloneProcessTreeExitState {
        if self.tree_exit_state.can_safely_cleanup() {
            return self.tree_exit_state;
        }
        if let Some(mut sup) = self.retained_supervision.take() {
            let (state, detail) = sup
                .terminate_and_confirm_exited(PROCESS_TERM_GRACE, POST_KILL_CONFIRM_TIMEOUT)
                .await;
            self.tree_exit_state = state;
            if detail.is_some() && self.termination_detail.is_none() {
                self.termination_detail = detail;
            }
        }
        self.tree_exit_state
    }

    fn disarm_on_completed(mut self) {
        if let Some(sup) = self.retained_supervision.take() {
            sup.disarm_on_completed();
        }
    }
}

/// 在全平台受监管进程树边界内执行 `git clone --progress`，增量消费 stderr 并以显式三态确认整棵进程树退出
async fn run_clone_git_command(
    env_state: &EnvFixState,
    mut cmd: std::process::Command,
    emitter: Arc<CloneFrameEmitter>,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<CloneGitExecOutcome, AppError> {
    if cancel.is_cancelled() {
        return Ok(CloneGitExecOutcome {
            output: CommandOutput {
                status_code: None,
                success: false,
                stdout: Vec::new(),
                stderr: Vec::new(),
                cancelled: true,
                timed_out: false,
                stream_drain_timed_out: false,
            },
            tree_exit_state: CloneProcessTreeExitState::NotStarted,
            termination_detail: None,
            retained_supervision: None,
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

    // 子进程已启动：初始退出状态严格为 `StartedExitUnconfirmed`，绝不预设为已退出
    // 退出状态只能由后续终止裁决写入，绝不预设为已退出
    let mut tree_exit_state;
    let mut termination_detail: Option<String> = None;

    let stdout_tail = Arc::new(StdMutex::new(BoundedByteTail::new(
        MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
    )));
    let extract_closed = Arc::new(AtomicBool::new(false));
    let stderr_consumer = Arc::new(StdMutex::new(CloneStderrIncrementalConsumer::new(
        Arc::clone(&emitter),
        Arc::clone(&extract_closed),
        MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
    )));
    let pipe_monitor = platform::PipeEofMonitor::new(true, true);

    let out_tail_ref = Arc::clone(&stdout_tail);
    let mut stdout_task = child.spawn_stdout_consumer(
        move |chunk| {
            lock_std_mutex(&out_tail_ref).push_bytes(chunk);
        },
        pipe_monitor.clone(),
    );
    if stdout_task.is_none() {
        pipe_monitor.mark_stdout_eof();
    }

    let err_consumer_ref = Arc::clone(&stderr_consumer);
    let mut stderr_task = child.spawn_stderr_consumer(
        move |chunk| {
            lock_std_mutex(&err_consumer_ref).push_bytes(chunk);
        },
        pipe_monitor.clone(),
    );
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
        sink_closed: Some(Arc::clone(&extract_closed)),
        completed_cleanly: false,
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let mut cancelled = false;
    let mut timed_out = false;
    let mut stream_drain_timed_out = false;
    let mut status_opt: Option<std::process::ExitStatus> = None;
    let mut wait_err_detail: Option<String> = None;

    let wait_outcome = {
        let mut cancel_fut = std::pin::pin!(cancel.cancelled());
        let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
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
        // 严禁经 `?` 提前退出跳过进程树终止确认；wait 失败记录错误并转入下方统一终止裁决
        match res {
            Ok(status) => {
                status_opt = Some(status);

                let drain_res = {
                    let mut cancel_fut = std::pin::pin!(cancel.cancelled());
                    let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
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
                            return std::task::Poll::Ready(Ok(StreamDrainOutcome {
                                timed_out: false,
                            }));
                        }
                        if timeout_fut.as_mut().poll(cx).is_ready() {
                            timed_out = true;
                            return std::task::Poll::Ready(Ok(StreamDrainOutcome {
                                timed_out: false,
                            }));
                        }
                        drain_fut.as_mut().poll(cx)
                    })
                    .await
                };
                match drain_res {
                    Ok(drain_outcome) => {
                        if drain_outcome.timed_out {
                            stream_drain_timed_out = true;
                            timed_out = true;
                        }
                    }
                    Err(err) => {
                        stream_drain_timed_out = true;
                        wait_err_detail = Some(err.message);
                    }
                }
            }
            Err(err) => {
                wait_err_detail = Some(format!(
                    "Failed waiting for process '{program_label}': {err}"
                ));
            }
        }
    }

    let needs_explicit_termination = cancelled
        || timed_out
        || stream_drain_timed_out
        || wait_err_detail.is_some()
        || !status_opt.is_some_and(|s| s.success());

    let mut retained_supervision: Option<CloneRetainedSupervision> = None;

    if needs_explicit_termination {
        extract_closed.store(true, Ordering::SeqCst);
        let mut sup = CloneRetainedSupervision {
            child,
            pipe_monitor,
            stdout_task,
            stderr_task,
            guard,
            status_opt,
        };
        let (state, detail) = sup
            .terminate_and_confirm_exited(PROCESS_TERM_GRACE, POST_KILL_CONFIRM_TIMEOUT)
            .await;
        tree_exit_state = state;
        status_opt = sup.status_opt;
        if sup.pipe_monitor.has_read_failure() {
            tree_exit_state = CloneProcessTreeExitState::StartedExitUnconfirmed;
            if termination_detail.is_none() {
                termination_detail = Some(format!(
                    "Pipe read failure prevented verifying EOF for '{program_label}'"
                ));
            }
        }
        if let Some(d) = detail {
            termination_detail = Some(d);
        }
        if let Some(wait_detail) = wait_err_detail {
            termination_detail = Some(match termination_detail {
                Some(existing) => format!("{wait_detail} ({existing})"),
                None => wait_detail,
            });
        }
    } else {
        // 即使根进程正常退出且管道已达 EOF，也必须通过平台进程组/后代探测确认整棵进程树已退出；
        // 若仍有脱离管道的后代存活，保持 `StartedExitUnconfirmed` 并保留受监管句柄直至最终裁决。
        let confirm_outcome = if let Some(tree) = guard.tree.as_mut() {
            tree.confirm_tree_exited_async(true, Duration::from_millis(80), || {
                if status_opt.is_none() {
                    if let Ok(Some(exit_status)) = child.try_wait() {
                        status_opt = Some(exit_status);
                    }
                }
            })
            .await
        } else {
            platform::TerminationOutcome::ExitUnconfirmed(
                "Missing supervised process tree handle".to_string(),
            )
        };

        if confirm_outcome == platform::TerminationOutcome::ConfirmedExited
            && !pipe_monitor.has_read_failure()
            && pipe_monitor.all_pipes_eof()
        {
            tree_exit_state = CloneProcessTreeExitState::ConfirmedTreeExited;
            guard.completed_cleanly = true;
        } else {
            tree_exit_state = CloneProcessTreeExitState::StartedExitUnconfirmed;
            termination_detail = match confirm_outcome {
                platform::TerminationOutcome::ExitUnconfirmed(detail)
                | platform::TerminationOutcome::TerminationFailed(detail) => Some(detail),
                platform::TerminationOutcome::ConfirmedExited => Some(format!(
                    "Pipe state prevented confirming EOF for '{program_label}'"
                )),
            };
            retained_supervision = Some(CloneRetainedSupervision {
                child,
                pipe_monitor,
                stdout_task,
                stderr_task,
                guard,
                status_opt,
            });
        }
    }

    let stdout_bytes = lock_std_mutex(&stdout_tail).take_bytes();
    let stderr_bytes = lock_std_mutex(&stderr_consumer).finish_and_take_tail();
    extract_closed.store(true, Ordering::SeqCst);

    let success = !needs_explicit_termination && status_opt.is_some_and(|s| s.success());

    Ok(CloneGitExecOutcome {
        output: CommandOutput {
            status_code: status_opt.and_then(|s| s.code()),
            success,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
            cancelled,
            timed_out,
            stream_drain_timed_out,
        },
        tree_exit_state,
        termination_detail,
        retained_supervision,
    })
}

/// 克隆远端 Git 仓库，实时解析 stderr 阶段与进度并推送严格有序、终态互斥的 `CloneStreamFrame` 流
pub async fn clone_repo<F>(
    manager: &RepoManager,
    request: CloneRepoRequest,
    on_frame: F,
) -> Result<CloneRepoResponse, AppError>
where
    F: Fn(CloneStreamFrame) + Send + Sync + 'static,
{
    clone_repo_internal(manager, request, on_frame, CloneInternalOptions::default()).await
}

/// 仅供集成测试使用的带受控钩子的克隆入口（与生产 `clone_repo` 共用同一状态机、注册表与 `cancel_clone`）
#[doc(hidden)]
pub async fn clone_repo_with_test_hooks<F>(
    manager: &RepoManager,
    request: CloneRepoRequest,
    on_frame: F,
    hooks: CloneTestHooks,
) -> Result<CloneRepoResponse, AppError>
where
    F: Fn(CloneStreamFrame) + Send + Sync + 'static,
{
    clone_repo_internal(
        manager,
        request,
        on_frame,
        CloneInternalOptions {
            env_state: hooks.env_state,
            extra_clone_args: hooks.extra_clone_args,
            extra_envs: hooks.extra_envs,
            before_deliver_hook: hooks.before_deliver_hook,
            before_cleanup_hook: hooks.before_cleanup_hook,
            ..CloneInternalOptions::default()
        },
    )
    .await
}

async fn clone_repo_internal<F>(
    manager: &RepoManager,
    request: CloneRepoRequest,
    on_frame: F,
    mut options: CloneInternalOptions,
) -> Result<CloneRepoResponse, AppError>
where
    F: Fn(CloneStreamFrame) + Send + Sync + 'static,
{
    validate_clone_request(&request)?;
    if let Some(ref branch) = request.branch {
        validate_branch_name_lexical(branch)?;
    }

    let operation_id = request.operation_id.trim().to_string();
    let remote_url = request.remote_url.trim().to_string();
    let raw_target = request.target_path.clone();

    // 1. 在首次异步等待之前即同步注册 Clone 会话并消费可能先到达的提前取消记录，彻底消除快速取消丢失窗口
    let (mut session_guard, cancel_token, pre_cancelled) =
        CloneSessionRegistrationGuard::register(&operation_id)?;
    let emitter = Arc::new(CloneFrameEmitter::new(operation_id.clone(), on_frame));

    if pre_cancelled || session_guard.is_cancelling_or_cancelled() {
        emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
    }

    // 2. 写前校验目标路径安全边界（保留原始路径空白、拒绝既有目录/文件、符号链接、.. 穿越、裸仓库完整祖先链与 .git 路径）
    let resolved_res = tokio::task::spawn_blocking(move || {
        resolve_and_validate_repo_target_path(&raw_target, false)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining clone_repo target path validation: {err}"
        ))
    })?;

    if session_guard.is_cancelling_or_cancelled() {
        emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
    }

    let resolved = match resolved_res {
        Ok(r) => r,
        Err(err) => {
            if session_guard.lock_failed_or_cancelled(false)
                == CloneFailureOrCancelAdjudication::AlreadyCancelled
            {
                emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
            }
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            return Err(err);
        }
    };

    // 3. 按实际文件系统大小写语义构造的规范化父目录 + 叶子名获取全局目标互斥锁
    let _target_guard = match TargetPathMutexGuard::try_acquire(
        resolved.mutex_key.clone(),
        &operation_id,
        &resolved.target_path,
    ) {
        Ok(guard) => guard,
        Err(err) => {
            if session_guard.lock_failed_or_cancelled(false)
                == CloneFailureOrCancelAdjudication::AlreadyCancelled
            {
                emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
            }
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            return Err(err);
        }
    };

    emitter.emit_progress(
        ClonePhase::Preparing,
        None,
        None,
        None,
        Some("Preparing clone workspace".to_string()),
    );

    if session_guard.is_cancelling_or_cancelled() {
        emitter.emit_cancelled(CloneCleanupStatus::NotNeeded, None);
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
    }

    // 4. 在目标同父目录下创建独占暂存目录并第一时间挂载 RAII 回收守卫与写入归属标记
    let resolved_for_staging = resolved.clone();
    let op_id_for_staging = operation_id.clone();
    let fail_marker_hook = options.fail_marker_write_hook.take();
    let staging_res = tokio::task::spawn_blocking(move || {
        create_owned_clone_staging_dir_sync(
            &resolved_for_staging,
            &op_id_for_staging,
            fail_marker_hook,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining clone staging directory setup: {err}"
        ))
    })?;

    let staging_ctx = match staging_res {
        Ok(ctx) => ctx,
        Err(alloc_err) => match session_guard.lock_failed_or_cancelled(false) {
            CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                emitter.emit_cancelled(
                    alloc_err.cleanup_status,
                    alloc_err.retained_temp_path.clone(),
                );
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path,
                });
            }
            CloneFailureOrCancelAdjudication::LockedFailed => {
                emitter.emit_failed(
                    alloc_err.error,
                    alloc_err.cleanup_status,
                    alloc_err.retained_temp_path.clone(),
                );
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Failed,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: alloc_err.cleanup_status,
                    retained_temp_path: alloc_err.retained_temp_path,
                });
            }
        },
    };
    session_guard.set_retained_path_fallback(sanitize_retained_temp_path(Some(
        staging_ctx.display_staging_path(),
    )));

    let env_state = options
        .env_state
        .take()
        .unwrap_or_else(|| EnvFixState::shared().clone());

    if session_guard.is_cancelling_or_cancelled() {
        emitter.emit_progress(
            ClonePhase::CleaningUp,
            None,
            None,
            None,
            Some("Cleaning up cancelled clone workspace".to_string()),
        );
        if let Some(hook) = options.before_cleanup_hook.take() {
            let staging_path = staging_ctx.staging_dir.clone();
            let _ = tokio::task::spawn_blocking(move || hook(&staging_path)).await;
        }
        let (cleanup_status, retained_temp_path) =
            cleanup_clone_staging_dir_async(&staging_ctx, &env_state, None).await;
        emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status,
            retained_temp_path: retained_temp_path.clone(),
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status,
            retained_temp_path,
        });
    }

    // 5. 构建并运行受监管的 `git clone --progress` 子进程树
    let runner = ProcessRunner::new(env_state.clone());
    let cmd = build_clone_git_command(
        &runner,
        &CloneGitCommandParams {
            remote_url: &remote_url,
            branch: request.branch.as_deref(),
            auth_mode: request.auth_mode,
            staging_dir: &staging_ctx.staging_dir,
            clone_work_dir: &staging_ctx.clone_work_dir,
            extra_clone_args: &options.extra_clone_args,
            extra_envs: &options.extra_envs,
        },
    );
    let clone_timeout = options.timeout_override.unwrap_or(CLONE_GIT_TIMEOUT);
    let exec_res = run_clone_git_command(
        &env_state,
        cmd,
        Arc::clone(&emitter),
        &cancel_token,
        clone_timeout,
    )
    .await;

    let mut exec = match exec_res {
        Ok(outcome) => outcome,
        Err(err) => {
            // spawn 失败意味着进程从未启动（NotStarted），同一锁内先锁定终态再进入清理
            let adj = session_guard.lock_failed_or_cancelled(false);
            emitter.emit_progress(
                ClonePhase::CleaningUp,
                None,
                None,
                None,
                Some("Cleaning up failed clone workspace".to_string()),
            );
            if let Some(hook) = options.before_cleanup_hook.take() {
                let staging_path = staging_ctx.staging_dir.clone();
                let _ = tokio::task::spawn_blocking(move || hook(&staging_path)).await;
            }
            let (cleanup_status, retained_temp_path) =
                cleanup_clone_staging_dir_async(&staging_ctx, &env_state, None).await;
            match adj {
                CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                    emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Cancelled,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
                CloneFailureOrCancelAdjudication::LockedFailed => {
                    emitter.emit_failed(err, cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Failed,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
            }
        }
    };

    // 6. 同一注册表锁内先确定 Failed 或 Cancelled 唯一终态再进入清理（彻底消除清理期接受取消竞态）
    if exec.output.cancelled || !exec.output.success || session_guard.is_cancelling_or_cancelled() {
        let adj = session_guard.lock_failed_or_cancelled(exec.output.cancelled);
        let cleanup_msg = match adj {
            CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                "Cleaning up cancelled clone workspace"
            }
            CloneFailureOrCancelAdjudication::LockedFailed => "Cleaning up failed clone workspace",
        };
        emitter.emit_progress(
            ClonePhase::CleaningUp,
            None,
            None,
            None,
            Some(cleanup_msg.to_string()),
        );
        let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
        let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
            if let Some(hook) = options.before_cleanup_hook.take() {
                let staging_path = staging_ctx.staging_dir.clone();
                let _ = tokio::task::spawn_blocking(move || hook(&staging_path)).await;
            }
            cleanup_clone_staging_dir_async(&staging_ctx, &env_state, None).await
        } else {
            (
                CloneCleanupStatus::RetainedUncertain,
                sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
            )
        };
        match adj {
            CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status,
                    retained_temp_path: retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Cancelled,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status,
                    retained_temp_path,
                });
            }
            CloneFailureOrCancelAdjudication::LockedFailed => {
                let err = classify_clone_error(
                    &exec.output,
                    &operation_id,
                    exec.termination_detail.as_deref(),
                );
                emitter.emit_failed(err, cleanup_status, retained_temp_path.clone());
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status,
                    retained_temp_path: retained_temp_path.clone(),
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Failed,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status,
                    retained_temp_path,
                });
            }
        }
    }

    // 7. Verifying 阶段：核验克隆产物 `.git` 结构完整性、冻结工作目录/gitdir/HEAD 身份并采集内容基线清单
    emitter.emit_progress(
        ClonePhase::Verifying,
        None,
        None,
        None,
        Some("Verifying cloned repository structure".to_string()),
    );
    if let Some(hook) = options.after_verify_start_hook.take() {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining clone after_verify_start_hook: {err}"
            ))
        })?;
    }
    let verify_ctx = staging_ctx.clone();
    let verify_env = env_state.clone();
    let verify_res = tokio::task::spawn_blocking(move || {
        verify_cloned_staging_repo_sync(&verify_ctx, &verify_env)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining clone verification task: {err}"))
    })?;

    let (verified_identity, post_clone_manifest) = match verify_res {
        Ok((identity, manifest)) => (identity, Arc::new(manifest)),
        Err(verify_err) => {
            let adj = session_guard.lock_failed_or_cancelled(false);
            emitter.emit_progress(
                ClonePhase::CleaningUp,
                None,
                None,
                None,
                Some("Cleaning up unverified clone workspace".to_string()),
            );
            let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
            let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
                if let Some(hook) = options.before_cleanup_hook.take() {
                    let staging_path = staging_ctx.staging_dir.clone();
                    let _ = tokio::task::spawn_blocking(move || hook(&staging_path)).await;
                }
                cleanup_clone_staging_dir_async(&staging_ctx, &env_state, None).await
            } else {
                (
                    CloneCleanupStatus::RetainedUncertain,
                    sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
                )
            };
            match adj {
                CloneFailureOrCancelAdjudication::AlreadyCancelled => {
                    emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Cancelled,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
                CloneFailureOrCancelAdjudication::LockedFailed => {
                    emitter.emit_failed(verify_err, cleanup_status, retained_temp_path.clone());
                    session_guard.finish(CloneTerminalOutcome {
                        cleanup_status,
                        retained_temp_path: retained_temp_path.clone(),
                    });
                    return Ok(CloneRepoResponse {
                        operation_id,
                        terminal_kind: CloneTerminalKind::Failed,
                        repo_id: None,
                        worktree_path: None,
                        cleanup_status,
                        retained_temp_path,
                    });
                }
            }
        }
    };

    // 8. 原子切换至 Delivering 不可逆交付阶段（与 cancel_clone 严格互斥）
    if !session_guard.try_enter_delivering() {
        emitter.emit_progress(
            ClonePhase::CleaningUp,
            None,
            None,
            None,
            Some("Cleaning up cancelled clone workspace before delivery".to_string()),
        );
        let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
        let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
            if let Some(hook) = options.before_cleanup_hook.take() {
                let staging_path = staging_ctx.staging_dir.clone();
                let _ = tokio::task::spawn_blocking(move || hook(&staging_path)).await;
            }
            cleanup_clone_staging_dir_async(
                &staging_ctx,
                &env_state,
                Some(Arc::clone(&post_clone_manifest)),
            )
            .await
        } else {
            (
                CloneCleanupStatus::RetainedUncertain,
                sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
            )
        };
        emitter.emit_cancelled(cleanup_status, retained_temp_path.clone());
        session_guard.finish(CloneTerminalOutcome {
            cleanup_status,
            retained_temp_path: retained_temp_path.clone(),
        });
        return Ok(CloneRepoResponse {
            operation_id,
            terminal_kind: CloneTerminalKind::Cancelled,
            repo_id: None,
            worktree_path: None,
            cleanup_status,
            retained_temp_path,
        });
    }

    emitter.emit_progress(
        ClonePhase::Delivering,
        None,
        None,
        None,
        Some("Delivering cloned repository".to_string()),
    );

    if let Some(hook) = options.before_deliver_hook.take() {
        let target_for_hook = resolved.target_path.clone();
        tokio::task::spawn_blocking(move || hook(&target_for_hook))
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining clone before_deliver_hook: {err}"))
            })?;
    }
    if let Some(hook) = options.before_deliver_staging_hook.take() {
        let staging_for_hook = staging_ctx.staging_dir.clone();
        let target_for_hook = resolved.target_path.clone();
        tokio::task::spawn_blocking(move || hook(&staging_for_hook, &target_for_hook))
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining clone before_deliver_staging_hook: {err}"
                ))
            })?;
    }

    // 9. 原子无覆盖目录交付：交付前复核已验证身份，通过平台原生 `rename_dir_no_replace` 原子交付，交付后复核身份一致
    let deliver_ctx = staging_ctx.clone();
    let deliver_target = resolved.target_path.clone();
    let deliver_op_id = operation_id.clone();
    let deliver_identity = verified_identity.clone();
    let deliver_env = env_state.clone();
    let after_check_hook = options
        .after_final_existence_check_before_rename_hook
        .take();
    let deliver_res = tokio::task::spawn_blocking(
        move || -> Result<(PathBuf, PathBuf), AppError> {
            if !verify_clone_staging_ownership_sync(&deliver_ctx) {
                return Err(AppError::io_error(
                    "Clone staging directory ownership changed before delivery",
                ));
            }
            verify_clone_artifact_identity_sync(
                &deliver_ctx.clone_work_dir,
                &deliver_identity,
                &deliver_env,
            )?;

            match fs::symlink_metadata(&deliver_target) {
                Ok(_) => {
                    return Err(AppError::repo_conflict(
                        format!(
                            "Target path '{}' appeared or became a symbolic link before delivery; refusing to overwrite",
                            deliver_target.display()
                        ),
                        Some(deliver_op_id),
                        None,
                        None,
                    ));
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed inspecting target path '{}' before delivery: {err}",
                        deliver_target.display()
                    )));
                }
            }

            if let Some(hook) = after_check_hook {
                hook(&deliver_target);
            }

            platform::rename_dir_no_replace(&deliver_ctx.clone_work_dir, &deliver_target)
                .map_err(|err| match err.kind() {
                    ErrorKind::AlreadyExists => AppError::repo_conflict(
                        format!(
                            "Target path '{}' appeared concurrently before atomic delivery; refusing to overwrite",
                            deliver_target.display()
                        ),
                        Some(deliver_op_id.clone()),
                        None,
                        None,
                    ),
                    ErrorKind::Unsupported => AppError::io_error(format!(
                        "Atomic no-replace directory delivery is unsupported for '{}': {err}",
                        deliver_target.display()
                    )),
                    _ => AppError::io_error(format!(
                        "Failed atomically delivering cloned repository to '{}': {err}",
                        deliver_target.display()
                    )),
                })?;

            verify_clone_artifact_identity_sync(&deliver_target, &deliver_identity, &deliver_env)?;
            let canonical_worktree = fs::canonicalize(&deliver_target).map_err(|err| {
                AppError::io_error(format!(
                    "Failed canonicalizing delivered repository '{}': {err}",
                    deliver_target.display()
                ))
            })?;
            let canonical_git_dir =
                fs::canonicalize(deliver_target.join(".git")).map_err(|err| {
                    AppError::io_error(format!(
                        "Failed canonicalizing delivered repository .git '{}': {err}",
                        deliver_target.display()
                    ))
                })?;
            Ok((canonical_worktree, canonical_git_dir))
        },
    )
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining clone delivery task: {err}"))
    })?;

    let (delivered_canonical, delivered_canonical_git_dir) = match deliver_res {
        Ok(paths) => paths,
        Err(deliver_err) => {
            let _ = session_guard.lock_failed_or_cancelled(false);
            emitter.emit_progress(
                ClonePhase::CleaningUp,
                None,
                None,
                None,
                Some("Cleaning up staging directory after delivery failure".to_string()),
            );
            let final_tree_state = exec.resolve_tree_exit_before_cleanup().await;
            let (cleanup_status, retained_temp_path) = if final_tree_state.can_safely_cleanup() {
                if let Some(hook) = options.before_cleanup_hook.take() {
                    let staging_path = staging_ctx.staging_dir.clone();
                    let _ = tokio::task::spawn_blocking(move || hook(&staging_path)).await;
                }
                cleanup_clone_staging_dir_async(
                    &staging_ctx,
                    &env_state,
                    Some(Arc::clone(&post_clone_manifest)),
                )
                .await
            } else {
                (
                    CloneCleanupStatus::RetainedUncertain,
                    sanitize_retained_temp_path(Some(staging_ctx.display_staging_path())),
                )
            };
            emitter.emit_failed(deliver_err, cleanup_status, retained_temp_path.clone());
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status,
                retained_temp_path: retained_temp_path.clone(),
            });
            return Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Failed,
                repo_id: None,
                worktree_path: None,
                cleanup_status,
                retained_temp_path,
            });
        }
    };

    // 交付完成后仅删除暂存包装目录自身与归属标记文件，不触碰交付目标
    let wrapper_cleanup_ctx = staging_ctx.clone();
    let _ = tokio::task::spawn_blocking(move || {
        remove_staging_wrapper_after_delivery_sync(&wrapper_cleanup_ctx);
    })
    .await;

    // 10. 通过传入的 RepoManager 打开并登记新仓库，登记后再次复核精确身份匹配再发射唯一 Completed 终态帧
    match manager.open_repo_handle(&delivered_canonical, None).await {
        Ok((handle, snapshot)) => {
            let expected_repo_id = derive_repo_id(&delivered_canonical_git_dir);
            let handle_matches_basic = handle.worktree_root() == delivered_canonical
                && handle.git_dir() == delivered_canonical_git_dir
                && handle.repo_id() == expected_repo_id
                && snapshot.head_oid == verified_identity.resolved_head_oid;

            let post_open_wt = delivered_canonical.clone();
            let post_open_gd = delivered_canonical_git_dir.clone();
            let expected_wt_id = verified_identity.work_dir_identity;
            let expected_gd_id = verified_identity.git_dir_identity;
            let handle_matches_live_fs = tokio::task::spawn_blocking(move || {
                platform::symlink_file_identity(&post_open_wt).ok() == Some(expected_wt_id)
                    && platform::symlink_file_identity(&post_open_gd).ok() == Some(expected_gd_id)
            })
            .await
            .unwrap_or(false);

            if !handle_matches_basic || !handle_matches_live_fs {
                let _ = manager.close_repo(handle.repo_id());
                let _ = session_guard.lock_failed_or_cancelled(false);
                exec.disarm_on_completed();
                let drift_err = AppError::repo_conflict(
                    "Delivered repository identity drifted during registration; closed mismatched handle",
                    Some(operation_id.clone()),
                    None,
                    None,
                );
                emitter.emit_failed(drift_err, CloneCleanupStatus::NotNeeded, None);
                session_guard.finish(CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
                return Ok(CloneRepoResponse {
                    operation_id,
                    terminal_kind: CloneTerminalKind::Failed,
                    repo_id: None,
                    worktree_path: None,
                    cleanup_status: CloneCleanupStatus::NotNeeded,
                    retained_temp_path: None,
                });
            }

            exec.disarm_on_completed();
            let repo_id = handle.repo_id().to_string();
            let worktree_path = snapshot.worktree_path.clone();
            let canonical_git_dir_path = snapshot.git_dir_path.clone();
            let state_version = snapshot.state_version;
            emitter.emit_completed(
                repo_id.clone(),
                worktree_path.clone(),
                canonical_git_dir_path,
                state_version,
            );
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Completed,
                repo_id: Some(repo_id),
                worktree_path: Some(worktree_path),
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            })
        }
        Err(open_err) => {
            let _ = session_guard.lock_failed_or_cancelled(false);
            exec.disarm_on_completed();
            emitter.emit_failed(open_err, CloneCleanupStatus::NotNeeded, None);
            session_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            Ok(CloneRepoResponse {
                operation_id,
                terminal_kind: CloneTerminalKind::Failed,
                repo_id: None,
                worktree_path: None,
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            })
        }
    }
}

async fn wait_clone_terminal_outcome(
    terminal_rx: &mut watch::Receiver<Option<CloneTerminalOutcome>>,
) -> CloneTerminalOutcome {
    loop {
        if let Some(outcome) = terminal_rx.borrow_and_update().clone() {
            return outcome;
        }
        if terminal_rx.changed().await.is_err() {
            return CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::RetainedUncertain,
                retained_temp_path: None,
            };
        }
    }
}

/// 取消在途克隆任务：触发整棵进程树终止信号，等待进程退出与半成品安全清理完成后回报清理状态；
/// 已确定进入失败流程、交付阶段或已达终态时返回 `accepted: false, already_terminal: true`，重复取消严格幂等；
/// 尚未注册的快速取消同时写入有界提前取消记录，阻止随后到达的同 `operation_id` 克隆继续启动。
pub async fn cancel_clone(request: CloneCancelRequest) -> Result<CloneCancelResponse, AppError> {
    let trimmed = request.operation_id.trim();
    if trimmed.is_empty() || request.operation_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "Clone cancel operation_id must be non-empty without control characters",
        ));
    }
    let op_id = trimmed.to_string();

    enum CancelDecision {
        AcceptAndWait {
            cancel_token: CancellationToken,
            terminal_rx: watch::Receiver<Option<CloneTerminalOutcome>>,
        },
        DuplicateWhileCancelling {
            terminal_rx: watch::Receiver<Option<CloneTerminalOutcome>>,
        },
        AlreadyTerminal(CloneTerminalOutcome),
    }

    let decision = {
        let mut reg = lock_std_mutex(shared_clone_registry());
        if let Some(entry) = reg.active.get_mut(&op_id) {
            match entry.phase {
                CloneSessionPhase::Cancellable => {
                    entry.phase = CloneSessionPhase::Cancelling;
                    CancelDecision::AcceptAndWait {
                        cancel_token: entry.cancel_token.clone(),
                        terminal_rx: entry.terminal_tx.subscribe(),
                    }
                }
                CloneSessionPhase::Cancelling => CancelDecision::DuplicateWhileCancelling {
                    terminal_rx: entry.terminal_tx.subscribe(),
                },
                CloneSessionPhase::Failing | CloneSessionPhase::Delivering => {
                    // 已在注册表锁内锁定进入失败流程或不可逆交付阶段：拒绝再受理取消，避免与 Failed/Completed 终态冲突
                    CancelDecision::AlreadyTerminal(CloneTerminalOutcome {
                        cleanup_status: CloneCleanupStatus::NotNeeded,
                        retained_temp_path: None,
                    })
                }
            }
        } else if let Some(recorded) = reg.terminal_records.get(&op_id).cloned() {
            CancelDecision::AlreadyTerminal(recorded.outcome)
        } else {
            // 尚未登记的快速取消：写入有界提前取消记录，阻止随后启动的同 operation_id 克隆继续执行
            reg.record_early_cancel(&op_id);
            CancelDecision::AlreadyTerminal(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            })
        }
    };

    match decision {
        CancelDecision::AcceptAndWait {
            cancel_token,
            mut terminal_rx,
        } => {
            cancel_token.cancel();
            let outcome = wait_clone_terminal_outcome(&mut terminal_rx).await;
            Ok(CloneCancelResponse {
                operation_id: op_id,
                accepted: true,
                already_terminal: false,
                cleanup_status: outcome.cleanup_status,
                retained_temp_path: outcome.retained_temp_path,
            })
        }
        CancelDecision::DuplicateWhileCancelling { mut terminal_rx } => {
            let outcome = wait_clone_terminal_outcome(&mut terminal_rx).await;
            Ok(CloneCancelResponse {
                operation_id: op_id,
                accepted: false,
                already_terminal: true,
                cleanup_status: outcome.cleanup_status,
                retained_temp_path: outcome.retained_temp_path,
            })
        }
        CancelDecision::AlreadyTerminal(outcome) => Ok(CloneCancelResponse {
            operation_id: op_id,
            accepted: false,
            already_terminal: true,
            cleanup_status: outcome.cleanup_status,
            retained_temp_path: outcome.retained_temp_path,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AppErrorCode;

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

    // ========================================================================
    // M1.1（11A.3）b01 / b04 / b08 单元测试：init_repo、clone_repo、cancel_clone 与 Amend 加固
    // ========================================================================

    /// 构造多线程 Tokio 测试运行时（用于并发克隆与取消/交付竞争测试，零 tokio 宏依赖）
    fn build_multi_thread_test_rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("build multi-thread tokio runtime")
    }

    /// 跨平台零 `#[cfg]` 符号链接创建辅助函数（Windows 无符号链接权限时返回 `false` 以便安全跳过符号链接子断言）
    fn create_test_symlink(target: &Path, link_path: &Path, is_dir: bool) -> bool {
        if platform::current_platform() == PlatformTarget::Windows {
            let mut cmd = std::process::Command::new("cmd");
            cmd.arg("/C").arg("mklink");
            if is_dir {
                cmd.arg("/D");
            }
            cmd.arg(link_path).arg(target);
            cmd.output().is_ok_and(|o| o.status.success())
        } else {
            let out = std::process::Command::new("/bin/ln")
                .arg("-s")
                .arg(target)
                .arg(link_path)
                .output()
                .expect("run /bin/ln -s");
            assert!(
                out.status.success(),
                "/bin/ln -s failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            true
        }
    }

    /// 隔离本地 bare 远端夹具（含多提交与双分支，全程隔离 Git 全局/系统配置）
    struct TempBareRemote {
        _guard: ExclusiveTempDir,
        bare_dir: PathBuf,
        env_state: EnvFixState,
        main_head_oid: String,
        release_head_oid: String,
    }

    impl TempBareRemote {
        fn new(prefix: &str) -> Self {
            let guard = ExclusiveTempDir::new_or_panic(prefix);
            let bare_dir = guard.path().join("origin.git");
            let seed_dir = guard.path().join("seed");
            let empty_cfg = guard.path().join("empty.gitconfig");
            fs::create_dir_all(&bare_dir).expect("create bare dir");
            fs::create_dir_all(&seed_dir).expect("create seed dir");
            fs::write(&empty_cfg, b"").expect("write isolated gitconfig");

            let env_state = EnvFixState::new();
            let git_bin = env_state.resolve_git_program(None);

            let run_git = |cwd: &Path, args: &[&str]| -> String {
                let mut cmd = std::process::Command::new(&git_bin);
                platform::strip_inherited_git_env(&mut cmd);
                let out = cmd
                    .current_dir(cwd)
                    .env("GIT_CONFIG_GLOBAL", &empty_cfg)
                    .env("GIT_CONFIG_SYSTEM", &empty_cfg)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_AUTHOR_NAME", "Turret Bare Seed")
                    .env("GIT_AUTHOR_EMAIL", "seed@turret.local")
                    .env("GIT_AUTHOR_DATE", "1700000000 +0000")
                    .env("GIT_COMMITTER_NAME", "Turret Bare Seed")
                    .env("GIT_COMMITTER_EMAIL", "seed@turret.local")
                    .env("GIT_COMMITTER_DATE", "1700000000 +0000")
                    .args(args)
                    .output()
                    .expect("run seed git");
                assert!(
                    out.status.success(),
                    "git {args:?} failed:\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            };

            run_git(&bare_dir, &["init", "--bare", "--template=", "-b", "main"]);
            run_git(&seed_dir, &["init", "--template=", "-b", "main"]);
            run_git(
                &seed_dir,
                &["config", "--local", "user.name", "Turret Bare Seed"],
            );
            run_git(
                &seed_dir,
                &["config", "--local", "user.email", "seed@turret.local"],
            );
            run_git(&seed_dir, &["config", "--local", "commit.gpgsign", "false"]);

            fs::write(seed_dir.join("README.md"), b"# Turret Clone Fixture\n")
                .expect("write README");
            fs::create_dir_all(seed_dir.join("src")).expect("create src");
            fs::write(
                seed_dir.join("src/lib.rs"),
                b"pub fn version() -> u32 { 1 }\n",
            )
            .expect("write lib.rs");
            run_git(&seed_dir, &["add", "."]);
            run_git(&seed_dir, &["commit", "-m", "chore: initial bare seed"]);

            fs::write(seed_dir.join("notes.txt"), b"second commit payload\n").expect("write notes");
            run_git(&seed_dir, &["add", "notes.txt"]);
            run_git(&seed_dir, &["commit", "-m", "feat: add notes on main"]);
            let main_head_oid = run_git(&seed_dir, &["rev-parse", "HEAD"]);

            let bare_str = path_for_git_env(&bare_dir).to_string_lossy().into_owned();
            run_git(&seed_dir, &["remote", "add", "origin", &bare_str]);
            run_git(&seed_dir, &["push", "-u", "origin", "main"]);

            run_git(&seed_dir, &["checkout", "-b", "release/v1"]);
            fs::write(seed_dir.join("RELEASE.md"), b"release v1\n").expect("write RELEASE.md");
            run_git(&seed_dir, &["add", "RELEASE.md"]);
            run_git(&seed_dir, &["commit", "-m", "chore: cut release v1"]);
            let release_head_oid = run_git(&seed_dir, &["rev-parse", "HEAD"]);
            run_git(&seed_dir, &["push", "-u", "origin", "release/v1"]);

            Self {
                _guard: guard,
                bare_dir,
                env_state,
                main_head_oid,
                release_head_oid,
            }
        }

        fn file_url(&self) -> String {
            let canonical = fs::canonicalize(&self.bare_dir).expect("canonicalize bare dir");
            let norm = normalize_canonical_path_string(&canonical);
            if norm.starts_with('/') {
                format!("file://{norm}")
            } else {
                format!("file:///{norm}")
            }
        }

        fn has_leftover_staging_dirs(parent: &Path) -> bool {
            fs::read_dir(parent).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".turret-clone-tmp-")
                })
            })
        }
    }

    /// 通用克隆帧流契约断言：每帧通过 `validate_clone_stream_frame`、`seq` 严格递增、终态帧恰 1 个且位于末尾
    fn assert_clone_stream_invariants(
        frames: &[CloneStreamFrame],
        expected_op_id: &str,
    ) -> CloneTerminalKind {
        assert!(
            !frames.is_empty(),
            "clone stream must emit at least one frame"
        );
        let mut prev_seq = 0u64;
        let mut terminal_positions = Vec::new();
        let mut terminal_kind = None;

        for (idx, frame) in frames.iter().enumerate() {
            validate_clone_stream_frame(frame)
                .unwrap_or_else(|err| panic!("invalid CloneStreamFrame #{idx} {frame:?}: {err}"));
            let (op_id, seq) = match frame {
                CloneStreamFrame::Progress {
                    operation_id, seq, ..
                } => (operation_id.as_str(), *seq),
                CloneStreamFrame::Completed {
                    operation_id, seq, ..
                } => {
                    terminal_positions.push(idx);
                    terminal_kind = Some(CloneTerminalKind::Completed);
                    (operation_id.as_str(), *seq)
                }
                CloneStreamFrame::Failed {
                    operation_id, seq, ..
                } => {
                    terminal_positions.push(idx);
                    terminal_kind = Some(CloneTerminalKind::Failed);
                    (operation_id.as_str(), *seq)
                }
                CloneStreamFrame::Cancelled {
                    operation_id, seq, ..
                } => {
                    terminal_positions.push(idx);
                    terminal_kind = Some(CloneTerminalKind::Cancelled);
                    (operation_id.as_str(), *seq)
                }
            };
            assert_eq!(op_id, expected_op_id, "frame operation_id mismatch");
            assert!(
                seq > prev_seq,
                "CloneStreamFrame seq must strictly increase (prev={prev_seq}, cur={seq})"
            );
            prev_seq = seq;
        }

        assert_eq!(
            terminal_positions,
            vec![frames.len() - 1],
            "CloneStreamFrame stream must contain strictly one terminal frame at the tail: {frames:?}"
        );
        terminal_kind.expect("terminal kind captured")
    }

    #[test]
    fn init_repo_validates_paths_branches_registers_repo_and_protects_existing_dirs() {
        let rt = build_test_rt();
        rt.block_on(async {
            let tmp = ExclusiveTempDir::new_or_panic("turret-writer-11a3-init");
            let env_state = EnvFixState::new();
            let manager = RepoManager::new(env_state);

            // 1. 不存在目标路径 + 指定 default_branch = "main" -> 初始化并自动登记
            let main_target = tmp.path().join("new-main-repo");
            let main_resp = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: main_target.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-init-unit-main".to_string(),
                },
            )
            .await
            .expect("init_repo on fresh path with default_branch=main must succeed");
            assert_eq!(main_resp.default_branch, "main");
            assert_eq!(main_resp.snapshot.repo_id, main_resp.repo_id);
            assert_eq!(main_resp.snapshot.head_kind, HeadKind::Unborn);
            assert_eq!(main_resp.snapshot.head_branch.as_deref(), Some("main"));
            assert!(main_target.join(".git").is_dir());
            assert!(manager.get_handle(&main_resp.repo_id).is_ok());

            // 2. 已存在空目录 + 指定 default_branch = "trunk"
            let empty_dir = tmp.path().join("existing-empty-dir");
            fs::create_dir_all(&empty_dir).expect("create empty dir");
            let trunk_resp = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: empty_dir.to_string_lossy().into_owned(),
                    default_branch: Some("trunk".to_string()),
                    operation_id: "op-init-unit-trunk".to_string(),
                },
            )
            .await
            .expect("init_repo on existing empty dir must succeed");
            assert_eq!(trunk_resp.default_branch, "trunk");
            assert_eq!(trunk_resp.snapshot.head_branch.as_deref(), Some("trunk"));
            assert!(manager.get_handle(&trunk_resp.repo_id).is_ok());

            // 3. 嵌套未创建父目录 + default_branch = None
            let nested_target = tmp.path().join("nested").join("auto-branch-repo");
            let auto_resp = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: nested_target.to_string_lossy().into_owned(),
                    default_branch: None,
                    operation_id: "op-init-unit-auto".to_string(),
                },
            )
            .await
            .expect("init_repo with nested parent and default_branch=None must succeed");
            assert!(!auto_resp.default_branch.trim().is_empty());
            assert!(nested_target.join(".git").is_dir());

            // 4. 保护既有非空目录、已有 .git 仓库与非法参数/分支名
            let non_empty = tmp.path().join("non-empty-dir");
            fs::create_dir_all(&non_empty).expect("create non-empty dir");
            let sentinel = non_empty.join("sentinel.txt");
            fs::write(&sentinel, b"must remain intact\n").expect("write sentinel");

            let non_empty_err = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: non_empty.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-init-unit-nonempty".to_string(),
                },
            )
            .await
            .expect_err("init_repo on non-empty dir must fail");
            assert_eq!(non_empty_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                fs::read(&sentinel).expect("sentinel must survive"),
                b"must remain intact\n"
            );
            assert!(!non_empty.join(".git").exists());

            // 已有 .git 仓库必须拒绝
            let existing_git_err = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: main_target.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-init-unit-existing-git".to_string(),
                },
            )
            .await
            .expect_err("init_repo on existing git repo must fail");
            assert_eq!(existing_git_err.code, AppErrorCode::InvalidInput);

            // 符号链接目标必须拒绝且绝不污染链接目标目录
            let symlink_real = tmp.path().join("symlink-real-empty");
            let symlink_alias = tmp.path().join("symlink-alias");
            fs::create_dir_all(&symlink_real).expect("create symlink real target");
            if create_test_symlink(&symlink_real, &symlink_alias, true) {
                let sym_err = init_repo(
                    &manager,
                    InitRepoRequest {
                        target_path: symlink_alias.to_string_lossy().into_owned(),
                        default_branch: Some("main".to_string()),
                        operation_id: "op-init-unit-symlink".to_string(),
                    },
                )
                .await
                .expect_err("init_repo on symlink target must fail");
                assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
                assert!(!symlink_real.join(".git").exists());
            }

            // 非法路径与非法分支名一律返回 InvalidInput
            for bad_req in [
                InitRepoRequest {
                    target_path: "   ".to_string(),
                    default_branch: None,
                    operation_id: "op-bad-1".to_string(),
                },
                InitRepoRequest {
                    target_path: format!("{}/../escape", tmp.path().display()),
                    default_branch: None,
                    operation_id: "op-bad-2".to_string(),
                },
                InitRepoRequest {
                    target_path: tmp.path().join(".git").to_string_lossy().into_owned(),
                    default_branch: None,
                    operation_id: "op-bad-3".to_string(),
                },
                InitRepoRequest {
                    target_path: tmp.path().join("bad-op-id").to_string_lossy().into_owned(),
                    default_branch: None,
                    operation_id: "   ".to_string(),
                },
                InitRepoRequest {
                    target_path: tmp.path().join("bad-br-1").to_string_lossy().into_owned(),
                    default_branch: Some("--evil".to_string()),
                    operation_id: "op-bad-4".to_string(),
                },
                InitRepoRequest {
                    target_path: tmp.path().join("bad-br-2").to_string_lossy().into_owned(),
                    default_branch: Some("a..b".to_string()),
                    operation_id: "op-bad-5".to_string(),
                },
                InitRepoRequest {
                    target_path: tmp.path().join("bad-br-3").to_string_lossy().into_owned(),
                    default_branch: Some("HEAD".to_string()),
                    operation_id: "op-bad-6".to_string(),
                },
            ] {
                let err = init_repo(&manager, bad_req)
                    .await
                    .expect_err("invalid init_repo request must fail");
                assert_eq!(err.code, AppErrorCode::InvalidInput);
            }
        });
    }

    #[test]
    fn clone_progress_stream_parser_and_emitter_handle_fragmented_cr_unknown_total_and_terminal_mutex(
    ) {
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let emitter = CloneFrameEmitter::new("op-parser-stream".to_string(), move |frame| {
            lock_std_mutex(&frames_cb).push(frame);
        });

        let raw_stderr = concat!(
            "Cloning into '/tmp/中文仓库'...\n",
            "remote: Enumerating objects: 18, done.\n",
            "remote: Counting objects:  50% (9/18)\x1b[K\r",
            "remote: Counting objects: 100% (18/18), done.\n",
            "remote: Compressing objects:  75% (6/8)\r",
            "Receiving objects: 12, 128.00 KiB | 64.00 KiB/s\r",
            "Receiving objects: -1% (1/100)\r",
            "Receiving objects: 100% (0/0)\r",
            "Receiving objects: 50% (101/100)\r",
            "Receiving objects: 50%\r",
            "Receiving objects:  64% (64/100), 1.25 MiB | 2.50 MiB/s\r",
            "Resolving deltas: 100% (10/10), done.\n",
            "Checking out files:  40% (4/10)\r",
            "Updating files: 100% (10/10), done.\n",
            "Checking connectivity: 18, done."
        );

        let mut acc = CloneProgressStreamAccumulator::new();
        // 按 2 字节步长硬切片，刻意切断中文多字节 UTF-8、ANSI CSI 与 `\r` 边界
        for chunk in raw_stderr.as_bytes().chunks(2) {
            for parsed in acc.push_bytes(chunk) {
                emitter.emit_progress(
                    parsed.phase,
                    parsed.percent,
                    parsed.received,
                    parsed.total,
                    parsed.message,
                );
            }
        }
        for parsed in acc.finish() {
            emitter.emit_progress(
                parsed.phase,
                parsed.percent,
                parsed.received,
                parsed.total,
                parsed.message,
            );
        }

        // 终态严格互斥：Completed 后再发 Failed / Cancelled / Progress 必须全部被静默屏蔽
        emitter.emit_completed(
            "repo-parser-1".to_string(),
            "/tmp/中文仓库".to_string(),
            "/tmp/中文仓库/.git".to_string(),
            1,
        );
        emitter.emit_failed(
            AppError::io_error("late failure must be ignored"),
            CloneCleanupStatus::Cleaned,
            None,
        );
        emitter.emit_cancelled(CloneCleanupStatus::Cleaned, None);
        emitter.emit_progress(
            ClonePhase::Receiving,
            Some(99),
            Some(99),
            Some(100),
            Some("late progress must be ignored".to_string()),
        );

        let captured = lock_std_mutex(&frames).clone();
        let terminal = assert_clone_stream_invariants(&captured, "op-parser-stream");
        assert_eq!(terminal, CloneTerminalKind::Completed);

        let progress_frames: Vec<_> = captured
            .iter()
            .filter_map(|f| match f {
                CloneStreamFrame::Progress {
                    phase,
                    percent,
                    received,
                    total,
                    message,
                    ..
                } => Some((*phase, *percent, *received, *total, message.as_deref())),
                _ => None,
            })
            .collect();

        // 合法 11 条进度全部保留、4 条畸形行与终态后迟到帧全部丢弃
        assert_eq!(progress_frames.len(), 11);
        assert_eq!(progress_frames[0].0, ClonePhase::Preparing);
        assert!(progress_frames[0].4.unwrap_or("").contains("中文仓库"));
        assert_eq!(progress_frames[1].0, ClonePhase::Enumerating);
        assert_eq!(progress_frames[1].1, None);
        assert_eq!(progress_frames[1].2, Some(18));
        assert_eq!(progress_frames[2].0, ClonePhase::Counting);
        assert_eq!(progress_frames[2].1, Some(50));
        assert_eq!(progress_frames[3].0, ClonePhase::Counting);
        assert_eq!(progress_frames[3].1, Some(100));
        assert_eq!(progress_frames[4].0, ClonePhase::Compressing);
        assert_eq!(progress_frames[4].1, Some(75));
        // 未知总量绝不伪造百分比
        assert_eq!(progress_frames[5].0, ClonePhase::Receiving);
        assert_eq!(progress_frames[5].1, None);
        assert_eq!(progress_frames[5].2, Some(12));
        assert_eq!(progress_frames[5].3, None);
        assert_eq!(progress_frames[6].0, ClonePhase::Receiving);
        assert_eq!(progress_frames[6].1, Some(64));
        assert_eq!(progress_frames[7].0, ClonePhase::Resolving);
        assert_eq!(progress_frames[7].1, Some(100));
        assert_eq!(progress_frames[8].0, ClonePhase::CheckingOut);
        assert_eq!(progress_frames[8].1, Some(40));
        assert_eq!(progress_frames[9].0, ClonePhase::CheckingOut);
        assert_eq!(progress_frames[9].1, Some(100));
        assert_eq!(progress_frames[10].0, ClonePhase::Verifying);
        assert_eq!(progress_frames[10].1, None);
    }

    #[test]
    fn clone_repo_succeeds_from_local_bare_remote_and_enforces_locale_and_auth_env() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-11a3-bare-ok");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-clone-dest");
            let manager = RepoManager::new(remote.env_state.clone());

            // 1. 校验 build_clone_git_command 强制 LC_ALL=C / LANG=C 及前后台认证策略环境变量
            let runner = ProcessRunner::new(remote.env_state.clone());
            let staging_probe = dest_root.path().join("probe-staging");
            let work_probe = staging_probe.join("repo");
            let non_interactive_cmd = build_clone_git_command(
                &runner,
                &CloneGitCommandParams {
                    remote_url: &remote.file_url(),
                    branch: Some("main"),
                    auth_mode: SyncAuthMode::NonInteractive,
                    staging_dir: &staging_probe,
                    clone_work_dir: &work_probe,
                    extra_clone_args: &[],
                    extra_envs: &[],
                },
            );
            assert!(non_interactive_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("LC_ALL") && v == Some(OsStr::new("C"))));
            assert!(non_interactive_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("LANG") && v == Some(OsStr::new("C"))));
            assert!(
                non_interactive_cmd
                    .get_envs()
                    .any(|(k, v)| k == OsStr::new("GIT_TERMINAL_PROMPT")
                        && v == Some(OsStr::new("0")))
            );
            let cmd_args: Vec<String> = non_interactive_cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(cmd_args.iter().any(|a| a == "clone"));
            assert!(cmd_args.iter().any(|a| a == "--progress"));
            assert!(cmd_args.iter().any(|a| a == "--branch"));

            let interactive_cmd = build_clone_git_command(
                &runner,
                &CloneGitCommandParams {
                    remote_url: &remote.file_url(),
                    branch: None,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    staging_dir: &staging_probe,
                    clone_work_dir: &work_probe,
                    extra_clone_args: &[],
                    extra_envs: &[],
                },
            );
            assert!(interactive_cmd
                .get_envs()
                .any(|(k, v)| k == OsStr::new("LC_ALL") && v == Some(OsStr::new("C"))));
            assert!(
                interactive_cmd
                    .get_envs()
                    .all(|(k, v)| k != OsStr::new("GIT_TERMINAL_PROMPT")
                        || v != Some(OsStr::new("0")))
            );

            // 2. 真实克隆 main 分支：验证帧流、无归属标记污染工作区、无暂存目录残留、已登记 RepoManager
            let main_target = dest_root.path().join("cloned-main");
            let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);
            let resp = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: main_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-main".to_string(),
                },
                move |frame| {
                    lock_std_mutex(&frames_cb).push(frame);
                },
            )
            .await
            .expect("clone_repo main must succeed");

            assert_eq!(resp.operation_id, "op-unit-clone-main");
            assert_eq!(resp.terminal_kind, CloneTerminalKind::Completed);
            assert_eq!(resp.cleanup_status, CloneCleanupStatus::NotNeeded);
            assert!(resp.retained_temp_path.is_none());
            let repo_id = resp.repo_id.clone().expect("completed clone repo_id");
            let handle = manager
                .get_handle(&repo_id)
                .expect("cloned repo must be registered in RepoManager");
            assert_eq!(
                handle.latest_snapshot().head_oid.as_deref(),
                Some(remote.main_head_oid.as_str())
            );
            assert_eq!(
                fs::read(main_target.join("notes.txt")).expect("read notes.txt"),
                b"second commit payload\n"
            );
            assert!(!main_target.join(CLONE_OWNER_MARKER_FILE).exists());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));

            let captured = lock_std_mutex(&frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured, "op-unit-clone-main"),
                CloneTerminalKind::Completed
            );
            for expected_phase in [
                ClonePhase::Preparing,
                ClonePhase::Verifying,
                ClonePhase::Delivering,
            ] {
                assert!(
                    captured.iter().any(|f| matches!(
                        f,
                        CloneStreamFrame::Progress { phase, .. } if *phase == expected_phase
                    )),
                    "expected phase {expected_phase:?} in clone stream: {captured:?}"
                );
            }

            // 3. 真实克隆非默认分支 release/v1
            let release_target = dest_root.path().join("cloned-release");
            let rel_resp = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: release_target.to_string_lossy().into_owned(),
                    branch: Some("release/v1".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-release".to_string(),
                },
                |_frame| {},
            )
            .await
            .expect("clone_repo release/v1 must succeed");
            assert_eq!(rel_resp.terminal_kind, CloneTerminalKind::Completed);
            let rel_id = rel_resp.repo_id.expect("release repo_id");
            assert_eq!(
                manager
                    .get_handle(&rel_id)
                    .expect("release handle")
                    .latest_snapshot()
                    .head_oid
                    .as_deref(),
                Some(remote.release_head_oid.as_str())
            );
            assert_eq!(
                fs::read(release_target.join("RELEASE.md")).expect("read RELEASE.md"),
                b"release v1\n"
            );
        });
    }

    #[test]
    fn clone_repo_protects_existing_targets_enforces_path_mutex_and_never_registers_on_failure() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-11a3-guard");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-guard-dest");
            let manager = RepoManager::new(remote.env_state.clone());

            // 1. 已有非空目录保护：拒收且哨兵文件完好、不登记仓库
            let existing_dir = dest_root.path().join("existing-target");
            fs::create_dir_all(&existing_dir).expect("create existing dir");
            let sentinel = existing_dir.join("keep.txt");
            fs::write(&sentinel, b"DO NOT TOUCH\n").expect("write sentinel");

            let existing_err = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: existing_dir.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-existing".to_string(),
                },
                |_frame| {},
            )
            .await
            .expect_err("clone_repo into existing directory must fail");
            assert_eq!(existing_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                fs::read(&sentinel).expect("sentinel preserved"),
                b"DO NOT TOUCH\n"
            );
            assert!(manager.list_open_repo_ids().is_empty());

            // 2. 符号链接目标保护
            let symlink_real = dest_root.path().join("symlink-real-dir");
            let symlink_target = dest_root.path().join("symlink-clone-target");
            fs::create_dir_all(&symlink_real).expect("create symlink real dir");
            fs::write(symlink_real.join("safe.txt"), b"safe\n").expect("write safe.txt");
            if create_test_symlink(&symlink_real, &symlink_target, true) {
                let sym_err = clone_repo(
                    &manager,
                    CloneRepoRequest {
                        remote_url: remote.file_url(),
                        target_path: symlink_target.to_string_lossy().into_owned(),
                        branch: Some("main".to_string()),
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-unit-clone-symlink".to_string(),
                    },
                    |_frame| {},
                )
                .await
                .expect_err("clone_repo onto symlink target must fail");
                assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
                assert_eq!(
                    fs::read(symlink_real.join("safe.txt")).expect("symlink target safe"),
                    b"safe\n"
                );
            }

            // 3. 目标路径并发互斥：已有活跃操作锁定同一规范父目录 + 叶子名时立即返回 RepoConflict
            let locked_target = dest_root.path().join("mutex-target");
            let resolved_lock = resolve_and_validate_repo_target_path(
                &locked_target.to_string_lossy(),
                false,
            )
            .expect("resolve mutex target");
            let _holder = TargetPathMutexGuard::try_acquire(
                resolved_lock.mutex_key.clone(),
                "op-existing-holder",
                &resolved_lock.target_path,
            )
            .expect("acquire holder lock");

            let conflict_err = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: locked_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-conflict".to_string(),
                },
                |_frame| {},
            )
            .await
            .expect_err("concurrent clone to same target path must return RepoConflict");
            assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
            assert!(manager.list_open_repo_ids().is_empty());
            drop(_holder);

            // 4. 克隆执行失败（请求不存在的远端分支）：干净清理暂存目录、唯一 Failed 终态帧且绝不登记仓库
            let fail_target = dest_root.path().join("fail-missing-branch");
            let fail_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let fail_frames_cb = Arc::clone(&fail_frames);
            let fail_resp = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: fail_target.to_string_lossy().into_owned(),
                    branch: Some("nonexistent/branch-404".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-fail-branch".to_string(),
                },
                move |frame| {
                    lock_std_mutex(&fail_frames_cb).push(frame);
                },
            )
            .await
            .expect("runtime clone failure returns structured Failed CloneRepoResponse");

            assert_eq!(fail_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(fail_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(fail_resp.retained_temp_path.is_none());
            assert!(fail_resp.repo_id.is_none());
            assert!(fail_resp.worktree_path.is_none());
            assert!(!fail_target.exists());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
            assert!(manager.list_open_repo_ids().is_empty());

            let captured_fail = lock_std_mutex(&fail_frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured_fail, "op-unit-clone-fail-branch"),
                CloneTerminalKind::Failed
            );

            // 5. 校验 classify_clone_error 将认证失败归类为 AuthFailed 并脱敏敏感凭据
            let auth_out = CommandOutput {
                status_code: Some(128),
                success: false,
                stdout: Vec::new(),
                stderr: b"fatal: Authentication failed for 'https://alice:ghp_superSecret123456@example.com/org/repo.git/'\n".to_vec(),
                cancelled: false,
                timed_out: false,
                stream_drain_timed_out: false,
            };
            let auth_err = classify_clone_error(&auth_out, "op-auth-check", None);
            assert_eq!(auth_err.code, AppErrorCode::AuthFailed);
            assert!(!auth_err.message.contains("ghp_superSecret123456"));
        });
    }

    #[test]
    fn cancel_clone_terminates_whole_process_tree_before_cleanup_and_is_idempotent() {
        let rt = build_multi_thread_test_rt();
        rt.block_on(async {
            // 1. 空白 operation_id 拒收；未知 operation_id 幂等返回 accepted=false, already_terminal=true
            let blank_err = cancel_clone(CloneCancelRequest {
                operation_id: "   ".to_string(),
            })
            .await
            .expect_err("blank cancel operation_id must fail");
            assert_eq!(blank_err.code, AppErrorCode::InvalidInput);

            let unknown = cancel_clone(CloneCancelRequest {
                operation_id: "op-cancel-unknown-unit".to_string(),
            })
            .await
            .expect("unknown cancel operation_id must succeed idempotently");
            assert!(!unknown.accepted);
            assert!(unknown.already_terminal);
            assert_eq!(unknown.cleanup_status, CloneCleanupStatus::NotNeeded);

            if !matches!(
                platform::current_platform(),
                PlatformTarget::MacOs | PlatformTarget::Linux
            ) {
                return;
            }

            // 2. 真实慢速 --upload-pack 派生孙进程持管，收到进度帧后执行 cancel_clone，验证整树彻底退出后再清理
            let remote = TempBareRemote::new("turret-writer-11a3-cancel-tree");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-cancel-dest");
            let script_path = dest_root.path().join("slow-upload-pack.sh");
            let wrapper_pid_file = dest_root.path().join("wrapper.pid");
            let child_pid_file = dest_root.path().join("grandchild.pid");

            let script = concat!(
                "#!/bin/sh\n",
                "printf '%s\\n' \"$$\" > \"$TURRET_TEST_WRAPPER_PID.tmp\"\n",
                "mv \"$TURRET_TEST_WRAPPER_PID.tmp\" \"$TURRET_TEST_WRAPPER_PID\"\n",
                "sleep 20 &\n",
                "cpid=$!\n",
                "printf '%s\\n' \"$cpid\" > \"$TURRET_TEST_GRANDCHILD_PID.tmp\"\n",
                "mv \"$TURRET_TEST_GRANDCHILD_PID.tmp\" \"$TURRET_TEST_GRANDCHILD_PID\"\n",
                "printf 'remote: Counting objects:  25%% (5/20)\\r' >&2\n",
                "sleep 20\n",
                "exit 0\n"
            );
            fs::write(&script_path, script).expect("write slow upload-pack script");
            platform::set_executable_permissions(&script_path).expect("chmod slow upload-pack");

            let target_dir = dest_root.path().join("cancelled-tree-repo");
            let manager = Arc::new(RepoManager::new(remote.env_state.clone()));
            let manager_task = Arc::clone(&manager);
            let op_id = "op-unit-clone-cancel-tree".to_string();

            let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);
            let saw_counting = Arc::new(AtomicBool::new(false));
            let saw_counting_cb = Arc::clone(&saw_counting);

            let req = CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: target_dir.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: op_id.clone(),
            };
            let opts = CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                extra_clone_args: vec![OsString::from(format!(
                    "--upload-pack={}",
                    script_path.display()
                ))],
                extra_envs: vec![
                    (
                        OsString::from("TURRET_TEST_WRAPPER_PID"),
                        wrapper_pid_file.as_os_str().to_os_string(),
                    ),
                    (
                        OsString::from("TURRET_TEST_GRANDCHILD_PID"),
                        child_pid_file.as_os_str().to_os_string(),
                    ),
                ],
                ..CloneInternalOptions::default()
            };

            let clone_task = tokio::spawn(async move {
                clone_repo_internal(
                    &manager_task,
                    req,
                    move |frame| {
                        if matches!(
                            frame,
                            CloneStreamFrame::Progress {
                                phase: ClonePhase::Counting,
                                ..
                            }
                        ) {
                            saw_counting_cb.store(true, Ordering::Release);
                        }
                        lock_std_mutex(&frames_cb).push(frame);
                    },
                    opts,
                )
                .await
            });

            // 等待真实进度帧到达且包装脚本与孙进程 PID 均就绪
            let mut wrapper_pid = None;
            let mut grandchild_pid = None;
            for _ in 0..400 {
                if wrapper_pid.is_none() {
                    wrapper_pid = fs::read_to_string(&wrapper_pid_file)
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok());
                }
                if grandchild_pid.is_none() {
                    grandchild_pid = fs::read_to_string(&child_pid_file)
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok());
                }
                if saw_counting.load(Ordering::Acquire)
                    && wrapper_pid.is_some()
                    && grandchild_pid.is_some()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            assert!(
                saw_counting.load(Ordering::Acquire),
                "must observe real Counting progress frame before invoking cancel_clone"
            );
            let wrapper_pid = wrapper_pid.expect("slow upload-pack wrapper pid recorded");
            let grandchild_pid = grandchild_pid.expect("slow upload-pack grandchild pid recorded");
            assert!(
                platform::is_process_alive(grandchild_pid),
                "grandchild pid {grandchild_pid} must be alive prior to cancel_clone"
            );

            let cancel_resp = cancel_clone(CloneCancelRequest {
                operation_id: op_id.clone(),
            })
            .await
            .expect("cancel_clone must succeed");
            assert!(cancel_resp.accepted);
            assert!(!cancel_resp.already_terminal);
            assert_eq!(cancel_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(cancel_resp.retained_temp_path.is_none());

            // 整棵进程树（含孙进程）必须在 cancel_clone 返回清理状态时已完全退出
            assert!(
                !platform::is_process_alive(wrapper_pid),
                "wrapper pid {wrapper_pid} leaked after cancel_clone"
            );
            assert!(
                !platform::is_process_alive(grandchild_pid),
                "grandchild pid {grandchild_pid} leaked after cancel_clone"
            );

            let clone_resp = clone_task
                .await
                .expect("join cancelled clone task")
                .expect("cancelled clone returns structured Cancelled response");
            assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Cancelled);
            assert_eq!(clone_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(clone_resp.retained_temp_path.is_none());
            assert!(clone_resp.repo_id.is_none());
            assert!(!target_dir.exists());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
            assert!(manager.list_open_repo_ids().is_empty());

            let captured = lock_std_mutex(&frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured, &op_id),
                CloneTerminalKind::Cancelled
            );

            // 重复取消严格幂等并回报同一清理结果
            let repeat_cancel = cancel_clone(CloneCancelRequest {
                operation_id: op_id,
            })
            .await
            .expect("duplicate cancel_clone must be idempotent");
            assert!(!repeat_cancel.accepted);
            assert!(repeat_cancel.already_terminal);
            assert_eq!(repeat_cancel.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(repeat_cancel.retained_temp_path.is_none());
        });
    }

    #[test]
    fn clone_cleanup_retains_staging_dir_as_uncertain_on_foreign_files_or_tampered_marker() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-11a3-foreign");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-foreign-dest");
            let manager = RepoManager::new(remote.env_state.clone());

            // 场景 A：暂存包装目录顶层出现未授权外来文件 -> 保留目录并上报 RetainedUncertain
            let top_target = dest_root.path().join("foreign-top-target");
            let top_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let top_frames_cb = Arc::clone(&top_frames);
            let top_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: top_target.to_string_lossy().into_owned(),
                    branch: Some("nonexistent/trigger-cleanup".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-foreign-top".to_string(),
                },
                move |frame| lock_std_mutex(&top_frames_cb).push(frame),
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    before_cleanup_hook: Some(Box::new(|staging_dir| {
                        fs::write(
                            staging_dir.join("foreign_user_file.txt"),
                            b"precious foreign data\n",
                        )
                        .expect("inject foreign top file");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("failed clone with foreign file returns structured response");

            assert_eq!(top_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                top_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_top = top_resp
                .retained_temp_path
                .clone()
                .expect("RetainedUncertain must expose retained_temp_path");
            let retained_top_dir = PathBuf::from(&retained_top);
            assert_eq!(
                fs::read(retained_top_dir.join("foreign_user_file.txt"))
                    .expect("foreign top file must remain untouched"),
                b"precious foreign data\n"
            );
            assert!(manager.list_open_repo_ids().is_empty());
            let captured_top_frames = lock_std_mutex(&top_frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured_top_frames, "op-unit-foreign-top"),
                CloneTerminalKind::Failed
            );

            // 终态后重复查询 cancel_clone 同样幂等返回 RetainedUncertain 与同一保留路径
            let repeat_top = cancel_clone(CloneCancelRequest {
                operation_id: "op-unit-foreign-top".to_string(),
            })
            .await
            .expect("repeat cancel_clone after RetainedUncertain");
            assert!(!repeat_top.accepted);
            assert!(repeat_top.already_terminal);
            assert_eq!(
                repeat_top.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            assert_eq!(
                repeat_top.retained_temp_path.as_deref(),
                Some(retained_top.as_str())
            );

            // 场景 B：暂存仓库工作树内出现不在 `.git/index` 追踪集合内的外来文件 -> 保留并上报 RetainedUncertain
            let wt_target = dest_root.path().join("foreign-wt-target");
            let wt_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: wt_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-foreign-wt".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    // 在交付瞬间占位目标路径迫使交付失败进入安全清理，并向 repo 工作树注入未追踪外来文件
                    before_deliver_hook: Some(Box::new(|target| {
                        fs::create_dir_all(target).expect("create colliding target");
                    })),
                    before_cleanup_hook: Some(Box::new(|staging_dir| {
                        fs::write(
                            staging_dir.join("repo").join("foreign_untracked.txt"),
                            b"untracked foreign payload\n",
                        )
                        .expect("inject foreign worktree file");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("delivery failure with foreign worktree file returns structured response");
            assert_eq!(wt_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                wt_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_wt = PathBuf::from(
                wt_resp
                    .retained_temp_path
                    .expect("retained worktree temp path"),
            );
            assert_eq!(
                fs::read(retained_wt.join("repo").join("foreign_untracked.txt"))
                    .expect("foreign worktree file must be preserved"),
                b"untracked foreign payload\n"
            );
            assert!(manager.list_open_repo_ids().is_empty());

            // 场景 C：归属标记文件被篡改 -> 绝不删除，返回 RetainedUncertain
            let marker_target = dest_root.path().join("tampered-marker-target");
            let marker_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: marker_target.to_string_lossy().into_owned(),
                    branch: Some("nonexistent/trigger-tamper".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-tampered-marker".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    before_cleanup_hook: Some(Box::new(|staging_dir| {
                        fs::write(
                            staging_dir.join(CLONE_OWNER_MARKER_FILE),
                            b"{\"tampered\":true}",
                        )
                        .expect("tamper owner marker");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("failed clone with tampered marker returns structured response");
            assert_eq!(marker_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                marker_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_marker_dir = PathBuf::from(
                marker_resp
                    .retained_temp_path
                    .expect("retained tampered marker dir"),
            );
            assert!(retained_marker_dir.is_dir());
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    #[test]
    fn clone_cancel_during_delivery_returns_already_terminal_and_target_race_never_overwrites() {
        let rt = build_multi_thread_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-11a3-deliver-race");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-deliver-dest");
            let manager = Arc::new(RepoManager::new(remote.env_state.clone()));

            // 1. 取消与交付竞争：任务已进入 Delivering 阶段后调用 cancel_clone 必须立即无死锁返回 already_terminal=true，
            //    且交付完成后仅发射唯一 Completed 终态帧并成功登记仓库
            let deliver_target = dest_root.path().join("deliver-vs-cancel");
            let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);
            let mgr_task = Arc::clone(&manager);
            let op_id = "op-unit-deliver-race".to_string();

            let req = CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: deliver_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: op_id.clone(),
            };
            let opts = CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                before_deliver_hook: Some(Box::new(move |_target| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                })),
                ..CloneInternalOptions::default()
            };

            let clone_task = tokio::spawn(async move {
                clone_repo_internal(
                    &mgr_task,
                    req,
                    move |frame| lock_std_mutex(&frames_cb).push(frame),
                    opts,
                )
                .await
            });

            tokio::task::spawn_blocking(move || {
                entered_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("clone task must enter Delivering phase");
            })
            .await
            .expect("join entered_rx wait");

            let cancel_resp = cancel_clone(CloneCancelRequest {
                operation_id: op_id.clone(),
            })
            .await
            .expect("cancel_clone during Delivering must return immediately");
            assert!(!cancel_resp.accepted);
            assert!(cancel_resp.already_terminal);
            assert_eq!(cancel_resp.cleanup_status, CloneCleanupStatus::NotNeeded);

            release_tx.send(()).expect("release delivery barrier");
            let deliver_resp = clone_task
                .await
                .expect("join delivering clone task")
                .expect("delivering clone must complete cleanly");
            assert_eq!(deliver_resp.terminal_kind, CloneTerminalKind::Completed);
            let repo_id = deliver_resp.repo_id.expect("delivered repo_id");
            assert!(manager.get_handle(&repo_id).is_ok());
            let captured_deliver_frames = lock_std_mutex(&frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured_deliver_frames, &op_id),
                CloneTerminalKind::Completed
            );

            // 2. 交付瞬间目标路径被并发创建：原子拒绝覆盖、保留哨兵文件、清理暂存目录、绝不登记
            let race_target = dest_root.path().join("deliver-target-appeared");
            let race_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let race_frames_cb = Arc::clone(&race_frames);
            let open_before = manager.list_open_repo_ids().len();

            let collide_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: race_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-deliver-collide".to_string(),
                },
                move |frame| lock_std_mutex(&race_frames_cb).push(frame),
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    before_deliver_hook: Some(Box::new(|target| {
                        fs::create_dir_all(target).expect("create colliding target dir");
                        fs::write(target.join("sentinel.txt"), b"RACE SENTINEL\n")
                            .expect("write race sentinel");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("delivery collision returns structured Failed response");

            assert_eq!(collide_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(collide_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(collide_resp.repo_id.is_none());
            assert_eq!(
                fs::read(race_target.join("sentinel.txt")).expect("race sentinel intact"),
                b"RACE SENTINEL\n"
            );
            assert!(!race_target.join(".git").exists());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
            assert_eq!(manager.list_open_repo_ids().len(), open_before);
            let captured_collide_frames = lock_std_mutex(&race_frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured_collide_frames, "op-unit-deliver-collide"),
                CloneTerminalKind::Failed
            );
        });
    }

    #[test]
    fn commit_amend_hardening_covers_root_merge_rejection_hooks_and_signing_inheritance() {
        let rt = build_test_rt();
        rt.block_on(async {
            // 1. 根提交仅改提交说明（工作区/暂存区零改动）Amend：保留 0 parents 与原树对象
            let root_repo = TempGitRepo::new("turret-writer-11a3-amend-root", true);
            let manager = RepoManager::new(root_repo.env_state.clone());
            let (root_handle, root_snap0) = manager
                .open_repo_handle(root_repo.path(), None)
                .await
                .expect("open root amend repo");
            let orig_root_oid = root_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            let orig_root_tree = root_repo
                .git_stdout(&["rev-parse", "HEAD^{tree}"])
                .trim()
                .to_string();
            assert!(
                root_repo
                    .git_stdout(&["rev-list", "--parents", "-n", "1", "HEAD"])
                    .trim()
                    == orig_root_oid
            );

            let amended_root = commit(
                &root_handle,
                CommitRequest {
                    repo_id: root_handle.repo_id().to_string(),
                    subject: "chore: amended root subject".to_string(),
                    body: "Updated root description.".to_string(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-amend-root-msg".to_string(),
                    expected_state_version: root_snap0.state_version,
                    expected_index_version: root_snap0.index_version,
                },
                None,
                None,
            )
            .await
            .expect("message-only amend on root commit must succeed");
            assert_ne!(amended_root.commit_oid, orig_root_oid);
            assert_eq!(
                root_repo.git_stdout(&["rev-parse", "HEAD^{tree}"]).trim(),
                orig_root_tree
            );
            assert_eq!(
                root_repo
                    .git_stdout(&["rev-list", "--parents", "-n", "1", "HEAD"])
                    .trim(),
                amended_root.commit_oid,
                "amended root commit must remain a root commit with 0 parents"
            );
            assert_eq!(
                root_repo.git_stdout(&["log", "-1", "--format=%s"]).trim(),
                "chore: amended root subject"
            );

            // 2. commit-msg Hook 继承：失败返回 HookFailed 并保留原 HEAD；no_verify=true 跳过 commit-msg 成功 Amend
            let commit_msg_hook = root_handle.common_dir().join("hooks").join("commit-msg");
            fs::create_dir_all(commit_msg_hook.parent().expect("hooks dir"))
                .expect("create hooks dir");
            fs::write(
                &commit_msg_hook,
                "#!/bin/sh\necho 'commit-msg rejected amend' >&2\nexit 1\n",
            )
            .expect("write commit-msg hook");
            platform::set_executable_permissions(&commit_msg_hook).expect("chmod commit-msg");

            let head_before_hook = root_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            let hook_err = commit(
                &root_handle,
                CommitRequest {
                    repo_id: root_handle.repo_id().to_string(),
                    subject: "chore: blocked by commit-msg hook".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-amend-hook-fail".to_string(),
                    expected_state_version: amended_root.snapshot.state_version,
                    expected_index_version: amended_root.snapshot.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("failing commit-msg hook must block amend");
            assert_eq!(hook_err.code, AppErrorCode::HookFailed);
            assert_eq!(
                root_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
                head_before_hook,
                "failed hook on amend must preserve original HEAD"
            );

            let cur_after_hook = root_handle.latest_snapshot();
            let bypassed = commit(
                &root_handle,
                CommitRequest {
                    repo_id: root_handle.repo_id().to_string(),
                    subject: "chore: amend with no_verify".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: true,
                    operation_id: "op-amend-no-verify".to_string(),
                    expected_state_version: cur_after_hook.state_version,
                    expected_index_version: cur_after_hook.index_version,
                },
                None,
                None,
            )
            .await
            .expect("no_verify=true must bypass commit-msg hook during amend");
            assert_ne!(bypassed.commit_oid, head_before_hook);

            // 3. 签名配置继承（GPG/SSH）与前台交互认证策略核验：
            //    开启 commit.gpgsign=true 后 amend 必须真实触发签名流程，失败归类为 GitCliFailed 且保留原 HEAD
            let runner = ProcessRunner::new(root_repo.env_state.clone());
            let fg_ctx = WriteContext {
                repo_id: root_handle.repo_id().to_string(),
                operation_id: "op-amend-fg-check".to_string(),
                worktree_root: root_handle.worktree_root().to_path_buf(),
                git_dir: root_handle.git_dir().to_path_buf(),
                common_dir: root_handle.common_dir().to_path_buf(),
                is_linked_worktree: false,
                env_state: root_repo.env_state.clone(),
                cancel: None,
                base_state_version: bypassed.snapshot.state_version,
                base_index_version: bypassed.snapshot.index_version,
            };
            let fg_cmd = build_write_git_command_with_auth(
                &runner,
                &fg_ctx,
                &[OsString::from("commit"), OsString::from("--amend")],
                true,
                AuthMode::ForegroundInteractive,
            );
            assert!(
                fg_cmd
                    .get_envs()
                    .all(|(k, v)| k != OsStr::new("GIT_TERMINAL_PROMPT")
                        || v != Some(OsStr::new("0")))
            );
            assert!(fg_cmd
                .get_envs()
                .all(|(k, v)| k != OsStr::new("SSH_ASKPASS") || v != Some(OsStr::new(""))));

            root_repo.git_ok(&["config", "--local", "commit.gpgsign", "true"]);
            root_repo.git_ok(&[
                "config",
                "--local",
                "gpg.program",
                "nonexistent-turret-amend-gpg-404",
            ]);
            let head_before_sign = root_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            let sign_err = commit(
                &root_handle,
                CommitRequest {
                    repo_id: root_handle.repo_id().to_string(),
                    subject: "chore: amend must honor signing config".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: true,
                    operation_id: "op-amend-sign-fail".to_string(),
                    expected_state_version: bypassed.snapshot.state_version,
                    expected_index_version: bypassed.snapshot.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("amend must inherit commit.gpgsign and fail when signing fails");
            assert_eq!(sign_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                root_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
                head_before_sign,
                "failed signing during amend must preserve original HEAD"
            );

            // 4. Merge 进行中（冲突中与冲突已解决但 MERGE_HEAD 仍在两种情况）一律拒绝 Amend
            let merge_repo = TempGitRepo::new("turret-writer-11a3-amend-merge", true);
            merge_repo.git_ok(&["checkout", "-b", "topic-amend"]);
            merge_repo.write_file("tracked.txt", b"topic conflict line\n");
            merge_repo.git_ok(&["add", "tracked.txt"]);
            merge_repo.git_ok(&["commit", "-m", "feat: topic conflict"]);
            merge_repo.git_ok(&["checkout", "main"]);
            merge_repo.write_file("tracked.txt", b"main conflict line\n");
            merge_repo.git_ok(&["add", "tracked.txt"]);
            merge_repo.git_ok(&["commit", "-m", "feat: main conflict"]);
            let merge_res = merge_repo.git_raw(&["merge", "topic-amend"]);
            assert!(!merge_res.status.success());

            let (merge_handle, merge_snap0) = manager
                .open_repo_handle(merge_repo.path(), None)
                .await
                .expect("open merging repo for amend test");
            assert_eq!(merge_snap0.operation_kind, RepoOperationKind::Merging);
            let head_during_merge = merge_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();

            let amend_conflict_err = commit(
                &merge_handle,
                CommitRequest {
                    repo_id: merge_handle.repo_id().to_string(),
                    subject: "chore: forbidden amend during conflict merge".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-amend-merge-conflict".to_string(),
                    expected_state_version: merge_snap0.state_version,
                    expected_index_version: merge_snap0.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("amend during conflicted merge must fail with InvalidInput");
            assert_eq!(amend_conflict_err.code, AppErrorCode::InvalidInput);

            // 解决冲突并暂存（conflict_count=0，但 MERGE_HEAD 仍存在）后依然必须拒绝 amend
            merge_repo.write_file("tracked.txt", b"resolved merge content\n");
            let merge_snap1 = merge_handle
                .refresh_snapshot(None)
                .await
                .expect("refresh resolved merge");
            let merge_snap2 = stage_paths(
                &merge_handle,
                StagePathsRequest {
                    repo_id: merge_handle.repo_id().to_string(),
                    paths: vec!["tracked.txt".to_string()],
                    operation_id: "op-amend-merge-stage-resolved".to_string(),
                    expected_state_version: merge_snap1.state_version,
                    expected_index_version: merge_snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved conflict file");
            assert_eq!(merge_snap2.operation_kind, RepoOperationKind::Merging);
            assert_eq!(merge_snap2.conflict_count, 0);

            let amend_resolved_merge_err = commit(
                &merge_handle,
                CommitRequest {
                    repo_id: merge_handle.repo_id().to_string(),
                    subject: "chore: forbidden amend while MERGE_HEAD exists".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-amend-merge-resolved".to_string(),
                    expected_state_version: merge_snap2.state_version,
                    expected_index_version: merge_snap2.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err(
                "amend while merge is in progress must fail even after resolving conflicts",
            );
            assert_eq!(amend_resolved_merge_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                merge_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
                head_during_merge
            );
            assert!(merge_handle.git_dir().join("MERGE_HEAD").exists());
        });
    }

    // ========================================================================
    // M1.1（11A.3）R2 回归单元测试：覆盖 P0-01..04、P1-10、P1-17..23、P2-04、P2-08
    // ========================================================================

    #[test]
    fn init_repo_failure_recovery_protects_foreign_files_and_replaced_dirs() {
        let rt = build_test_rt();
        rt.block_on(async {
            let tmp = ExclusiveTempDir::new_or_panic("turret-writer-r2-p001-init-recover");
            let data_dir = tmp.path().join("app-data");
            let env_state = EnvFixState::new();
            let manager = RepoManager::new_with_data_dir(env_state.clone(), &data_dir);

            // 1. 本次新建目录且 git init 失败后仍为空、身份未变 -> 非递归安全移除
            let clean_fail_target = tmp.path().join("clean-fail-dir");
            let clean_err = init_repo_internal(
                &manager,
                InitRepoRequest {
                    target_path: clean_fail_target.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-r2-init-clean-fail".to_string(),
                },
                InitInternalOptions {
                    env_state: Some(env_state.clone()),
                    extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                    before_fail_cleanup_hook: None,
                },
            )
            .await
            .expect_err("invalid git init flag must fail");
            assert_eq!(clean_err.code, AppErrorCode::GitCliFailed);
            assert!(
                !clean_fail_target.exists(),
                "empty newly created init dir with matching identity must be safely removed"
            );

            // 2. 失败回收前目录内被注入外来文件 -> 严禁 remove_dir_all，完整保留现场并明确回报残留路径
            let foreign_target = tmp.path().join("foreign-file-init-dir");
            let foreign_err = init_repo_internal(
                &manager,
                InitRepoRequest {
                    target_path: foreign_target.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-r2-init-foreign-file".to_string(),
                },
                InitInternalOptions {
                    env_state: Some(env_state.clone()),
                    extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                    before_fail_cleanup_hook: Some(Box::new(|dir| {
                        fs::write(dir.join("precious_foreign.txt"), b"DO NOT DELETE\n")
                            .expect("inject foreign file into init dir");
                    })),
                },
            )
            .await
            .expect_err("init failure with foreign file must return error");
            assert_eq!(foreign_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                fs::read(foreign_target.join("precious_foreign.txt"))
                    .expect("foreign file must survive init failure recovery"),
                b"DO NOT DELETE\n"
            );
            assert!(
                foreign_err.message.contains("retained directory at"),
                "error message must report retained path: {}",
                foreign_err.message
            );
            assert!(
                foreign_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("retainedPath"))
                    .and_then(serde_json::Value::as_str)
                    .is_some(),
                "error details must include retainedPath: {:?}",
                foreign_err.details
            );

            // 3. 失败回收前原新建目录被移走并在原路径替换为同名新空目录 -> 底层身份失配，保留新目录并回报路径
            let replaced_target = tmp.path().join("replaced-init-dir");
            let aside_dir = tmp.path().join("replaced-init-dir-aside");
            let aside_for_hook = aside_dir.clone();
            let replaced_identity_slot = Arc::new(StdMutex::new(None::<platform::FileIdentity>));
            let replaced_id_cb = Arc::clone(&replaced_identity_slot);
            let replaced_err = init_repo_internal(
                &manager,
                InitRepoRequest {
                    target_path: replaced_target.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-r2-init-replaced-dir".to_string(),
                },
                InitInternalOptions {
                    env_state: Some(env_state.clone()),
                    extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                    before_fail_cleanup_hook: Some(Box::new(move |dir| {
                        // 移走原目录（保活原 inode 避免复用），在原路径创建全新同名空目录
                        fs::rename(dir, &aside_for_hook).expect("move original init dir aside");
                        fs::create_dir(dir).expect("create replacement empty dir at same path");
                        let new_id = platform::symlink_file_identity(dir)
                            .expect("query replacement dir identity");
                        *lock_std_mutex(&replaced_id_cb) = Some(new_id);
                    })),
                },
            )
            .await
            .expect_err("init failure with replaced directory must return error");
            assert_eq!(replaced_err.code, AppErrorCode::GitCliFailed);
            let expected_replaced_id =
                lock_std_mutex(&replaced_identity_slot).expect("replacement identity captured");
            assert_eq!(
                platform::symlink_file_identity(&replaced_target)
                    .expect("replacement dir must remain untouched"),
                expected_replaced_id
            );
            assert!(
                replaced_err.message.contains("replaced"),
                "error message must mention directory replacement: {}",
                replaced_err.message
            );
            assert!(replaced_err
                .details
                .as_ref()
                .and_then(|d| d.get("retainedPath"))
                .and_then(serde_json::Value::as_str)
                .is_some());

            // 4. 预先存在的空目录：init 失败绝不可删除原已有空目录
            let pre_existing_empty = tmp.path().join("pre-existing-empty-dir");
            fs::create_dir(&pre_existing_empty).expect("create pre-existing empty dir");
            let pre_existing_id = platform::symlink_file_identity(&pre_existing_empty)
                .expect("query pre-existing empty dir identity");
            let _ = init_repo_internal(
                &manager,
                InitRepoRequest {
                    target_path: pre_existing_empty.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-r2-init-pre-existing-fail".to_string(),
                },
                InitInternalOptions {
                    env_state: Some(env_state),
                    extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                    before_fail_cleanup_hook: None,
                },
            )
            .await
            .expect_err("init failure on pre-existing dir");
            assert_eq!(
                platform::symlink_file_identity(&pre_existing_empty)
                    .expect("pre-existing empty dir must never be deleted"),
                pre_existing_id
            );
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    #[test]
    fn clone_cleanup_retains_on_modified_tracked_file_git_foreign_file_and_post_audit_insert() {
        let rt = build_test_rt();
        rt.block_on(async {
            // 1. 校验内置纯 Rust SHA-1 / SHA-256 哈希标准向量及 Git blob OID 一致性
            let mut s1 = Sha1Hasher::new();
            s1.update(b"abc");
            assert_eq!(
                s1.finalize_hex(),
                "a9993e364706816aba3e25717850c26c9cd0d89d"
            );
            let mut s256 = Sha256Hasher::new();
            s256.update(b"abc");
            assert_eq!(
                s256.finalize_hex(),
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            );
            assert_eq!(
                compute_git_blob_oid_from_bytes(b"hello world\n", 40).as_deref(),
                Some("3b18e512dba79e4c8300dd08aeb37f8e728b8dad")
            );

            let remote = TempBareRemote::new("turret-writer-r2-p002-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p002-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );

            // 2. 场景 A：清理前改写已跟踪文件 README.md -> 内容哈希与基线均不匹配，保留现场并回报 RetainedUncertain
            let mod_target = dest_root.path().join("modified-tracked-target");
            let mod_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: mod_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p002-mod-tracked".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    before_deliver_hook: Some(Box::new(|target| {
                        fs::create_dir_all(target).expect("collide delivery target");
                    })),
                    before_cleanup_hook: Some(Box::new(|staging_dir| {
                        fs::write(
                            staging_dir.join("repo").join("README.md"),
                            b"# USER EDITED CONTENT MUST SURVIVE\n",
                        )
                        .expect("overwrite tracked README.md");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("delivery failure returns structured response");
            assert_eq!(mod_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                mod_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_mod = PathBuf::from(
                mod_resp
                    .retained_temp_path
                    .expect("modified tracked file must expose retained_temp_path"),
            );
            assert_eq!(
                fs::read(retained_mod.join("repo").join("README.md"))
                    .expect("edited README.md must be preserved"),
                b"# USER EDITED CONTENT MUST SURVIVE\n"
            );

            // 3. 场景 B：清理前在 repo/.git 内新增外来文件 repo/.git/notes.private -> 保留并回报 RetainedUncertain
            let git_foreign_target = dest_root.path().join("git-foreign-target");
            let git_foreign_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: git_foreign_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p002-git-foreign".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    before_deliver_hook: Some(Box::new(|target| {
                        fs::create_dir_all(target).expect("collide delivery target");
                    })),
                    before_cleanup_hook: Some(Box::new(|staging_dir| {
                        fs::write(
                            staging_dir.join("repo").join(".git").join("notes.private"),
                            b"private notes inside .git\n",
                        )
                        .expect("write repo/.git/notes.private");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("delivery failure returns structured response");
            assert_eq!(git_foreign_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                git_foreign_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_git_foreign = PathBuf::from(
                git_foreign_resp
                    .retained_temp_path
                    .expect("foreign .git file must expose retained_temp_path"),
            );
            assert_eq!(
                fs::read(
                    retained_git_foreign
                        .join("repo")
                        .join(".git")
                        .join("notes.private")
                )
                .expect("repo/.git/notes.private must be preserved"),
                b"private notes inside .git\n"
            );

            // 4. 场景 C：无 post_clone_manifest（模拟中途取消半成品）下直接审计清理：
            //    C1 改写已跟踪 README.md 拦下；C2 新增 repo/.git/notes.private 拦下；C3 审计后外插文件被非递归 remove_dir 拦下
            let make_cloned_staging = |label: &str| -> CloneStagingContext {
                let target = dest_root.path().join(label);
                let resolved =
                    resolve_and_validate_repo_target_path(&target.to_string_lossy(), false)
                        .expect("resolve staging target");
                let ctx = create_owned_clone_staging_dir_sync(&resolved, label, None)
                    .ok()
                    .expect("create owned staging dir");
                let git_bin = remote.env_state.resolve_git_program(None);
                let mut cmd = std::process::Command::new(git_bin);
                platform::strip_inherited_git_env(&mut cmd);
                let out = cmd
                    .current_dir(&ctx.staging_dir)
                    .args([
                        "-c",
                        "core.autocrlf=false",
                        "clone",
                        "--branch",
                        "main",
                        "--",
                        &remote.file_url(),
                        &ctx.clone_work_dir.to_string_lossy(),
                    ])
                    .output()
                    .expect("run fixture clone into staging");
                assert!(out.status.success(), "fixture clone failed: {out:?}");
                ctx
            };

            let ctx_c1 = make_cloned_staging("op-r2-p002-nomanifest-mod");
            fs::write(
                ctx_c1.clone_work_dir.join("README.md"),
                b"TAMPERED WITHOUT MANIFEST\n",
            )
            .expect("tamper README without manifest");
            let (st_c1, path_c1) =
                cleanup_clone_staging_dir_async(&ctx_c1, &remote.env_state, None).await;
            assert_eq!(st_c1, CloneCleanupStatus::RetainedUncertain);
            assert!(path_c1.is_some());
            assert_eq!(
                fs::read(ctx_c1.clone_work_dir.join("README.md")).expect("README intact"),
                b"TAMPERED WITHOUT MANIFEST\n"
            );

            let ctx_c2 = make_cloned_staging("op-r2-p002-nomanifest-dotgit");
            fs::write(
                ctx_c2.clone_work_dir.join(".git").join("notes.private"),
                b"SECRET NOTES NO MANIFEST\n",
            )
            .expect("inject notes.private without manifest");
            let (st_c2, path_c2) =
                cleanup_clone_staging_dir_async(&ctx_c2, &remote.env_state, None).await;
            assert_eq!(st_c2, CloneCleanupStatus::RetainedUncertain);
            assert!(path_c2.is_some());
            assert_eq!(
                fs::read(ctx_c2.clone_work_dir.join(".git").join("notes.private"))
                    .expect("notes.private intact"),
                b"SECRET NOTES NO MANIFEST\n"
            );

            // C3：审计通过后、删除执行前向工作树插入新文件 -> 非递归 fs::remove_dir 拒绝清空并返回 RetainedUncertain
            let ctx_c3 = make_cloned_staging("op-r2-p002-post-audit-insert");
            let pre_audit = inspect_staging_dir_before_cleanup_sync(&ctx_c3, None);
            let mut plan = match pre_audit {
                StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(p) => p,
                _ => panic!("expected NeedsTrackedWorktreeCheck for clean cloned staging"),
            };
            let mut ls_cmd = std::process::Command::new(remote.env_state.resolve_git_program(None));
            platform::strip_inherited_git_env(&mut ls_cmd);
            let ls_out = ls_cmd
                .current_dir(&ctx_c3.clone_work_dir)
                .args(["ls-files", "-s", "-z"])
                .output()
                .expect("run ls-files -s -z");
            assert!(ls_out.status.success());
            let (tracked_files, tracked_dirs) =
                parse_clone_tracked_index_blobs_z(&ls_out.stdout).expect("parse tracked blobs");
            assert!(audit_worktree_matches_tracked_index_sync(
                &ctx_c3.staging_dir,
                &ctx_c3.clone_work_dir,
                b"",
                true,
                1,
                &tracked_files,
                &tracked_dirs,
                false,
                None,
                &mut plan,
            ));
            // 审计通过之后插入外来文件，验证非递归删除不误删
            let late_file = ctx_c3.clone_work_dir.join("late_toctou_insert.txt");
            fs::write(&late_file, b"POST AUDIT FOREIGN PAYLOAD\n").expect("write late insert");
            let toctou_status = safe_remove_audited_staging_tree_sync(&ctx_c3, plan);
            assert_eq!(toctou_status, CloneCleanupStatus::RetainedUncertain);
            assert_eq!(
                fs::read(&late_file).expect("post-audit foreign file must survive"),
                b"POST AUDIT FOREIGN PAYLOAD\n"
            );
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    #[test]
    fn clone_delivery_atomically_refuses_empty_dir_appearing_after_final_existence_check() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p003-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p003-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );

            let race_target = dest_root.path().join("atomic-empty-dir-race");
            let empty_dir_identity_slot = Arc::new(StdMutex::new(None::<platform::FileIdentity>));
            let id_slot_cb = Arc::clone(&empty_dir_identity_slot);
            let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);

            let resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: race_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p003-atomic-empty".to_string(),
                },
                move |frame| lock_std_mutex(&frames_cb).push(frame),
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    // 在最终 symlink_metadata 存在性检查之后、rename_dir_no_replace 之前瞬间创建同名空目录
                    after_final_existence_check_before_rename_hook: Some(Box::new(move |target| {
                        fs::create_dir(target).expect("inject racing empty dir before rename");
                        let id = platform::symlink_file_identity(target)
                            .expect("query racing empty dir identity");
                        *lock_std_mutex(&id_slot_cb) = Some(id);
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("atomic rename collision returns structured Failed response");

            assert_eq!(resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(resp.repo_id.is_none());
            assert!(manager.list_open_repo_ids().is_empty());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));

            // 同名空目录必须保持原底层身份且仍为空目录，绝不能被 POSIX rename 静默替换
            let expected_id =
                lock_std_mutex(&empty_dir_identity_slot).expect("empty dir identity recorded");
            assert_eq!(
                platform::symlink_file_identity(&race_target)
                    .expect("racing empty dir must stay intact"),
                expected_id
            );
            assert!(
                fs::read_dir(&race_target)
                    .expect("read racing empty dir")
                    .next()
                    .is_none(),
                "racing empty dir must not be overwritten with cloned files"
            );

            let captured = lock_std_mutex(&frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured, "op-r2-p003-atomic-empty"),
                CloneTerminalKind::Failed
            );
        });
    }

    #[test]
    fn clone_process_tree_exit_three_state_and_detached_pipe_descendant_protection() {
        // 1. 显式三态清理准入契约校验（全平台运行）
        assert!(CloneProcessTreeExitState::NotStarted.can_safely_cleanup());
        assert!(!CloneProcessTreeExitState::StartedExitUnconfirmed.can_safely_cleanup());
        assert!(CloneProcessTreeExitState::ConfirmedTreeExited.can_safely_cleanup());

        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        let rt = build_multi_thread_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p004-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p004-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );
            let git_bin = remote.env_state.resolve_git_program(None);

            // 2. 反例：upload-pack 派生关闭全部继承管道的中继进程，在 git clone 正常退出并锁定 T_reap 之后
            //    再派生剥离双因子令牌的同 PGID 存活后代 -> 交付失败进入清理前无法确认整树退出，
            //    必须拒绝删除暂存目录并返回 RetainedUncertain + retained_temp_path
            let unconfirm_script = dest_root.path().join("detached-unconfirm-upload-pack.sh");
            let relay_pid_file = dest_root.path().join("relay.pid");
            let late_trigger_file = dest_root.path().join("late.trigger");
            let late_pid_file = dest_root.path().join("late.pid");
            fs::write(
                &unconfirm_script,
                concat!(
                    "#!/bin/sh\n",
                    "(\n",
                    "  unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE\n",
                    "  while [ ! -f \"$TURRET_TEST_LATE_TRIGGER\" ]; do sleep 0.01; done\n",
                    "  sleep 20 </dev/null >/dev/null 2>&1 &\n",
                    "  lpid=$!\n",
                    "  printf '%s\\n' \"$lpid\" > \"$TURRET_TEST_LATE_PID.tmp\"\n",
                    "  mv \"$TURRET_TEST_LATE_PID.tmp\" \"$TURRET_TEST_LATE_PID\"\n",
                    ") </dev/null >/dev/null 2>&1 &\n",
                    "rpid=$!\n",
                    "printf '%s\\n' \"$rpid\" > \"$TURRET_TEST_RELAY_PID.tmp\"\n",
                    "mv \"$TURRET_TEST_RELAY_PID.tmp\" \"$TURRET_TEST_RELAY_PID\"\n",
                    "exec \"$TURRET_TEST_GIT_BIN\" upload-pack \"$@\"\n"
                ),
            )
            .expect("write unconfirm upload-pack script");
            platform::set_executable_permissions(&unconfirm_script)
                .expect("chmod unconfirm script");

            let trigger_for_hook = late_trigger_file.clone();
            let late_pid_for_hook = late_pid_file.clone();
            let relay_pid_for_hook = relay_pid_file.clone();
            let unconfirm_target = dest_root.path().join("p004-unconfirmed-target");
            let unconfirm_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: unconfirm_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p004-unconfirmed".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    extra_clone_args: vec![OsString::from(format!(
                        "--upload-pack={}",
                        unconfirm_script.display()
                    ))],
                    extra_envs: vec![
                        (OsString::from("TURRET_TEST_GIT_BIN"), OsString::from(git_bin.clone())),
                        (
                            OsString::from("TURRET_TEST_RELAY_PID"),
                            relay_pid_file.as_os_str().to_os_string(),
                        ),
                        (
                            OsString::from("TURRET_TEST_LATE_TRIGGER"),
                            late_trigger_file.as_os_str().to_os_string(),
                        ),
                        (
                            OsString::from("TURRET_TEST_LATE_PID"),
                            late_pid_file.as_os_str().to_os_string(),
                        ),
                    ],
                    before_deliver_hook: Some(Box::new(move |target| {
                        // 跨越 T_reap 后触发派生同 PGID 无令牌后代并等待中继退出，再占位目标迫使进入清理
                        std::thread::sleep(Duration::from_millis(60));
                        fs::write(&trigger_for_hook, b"go\n").expect("write late trigger");
                        let mut lpid = None;
                        for _ in 0..200 {
                            if let Ok(s) = fs::read_to_string(&late_pid_for_hook) {
                                if let Ok(p) = s.trim().parse::<u32>() {
                                    if p > 1 {
                                        lpid = Some(p);
                                        break;
                                    }
                                }
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        assert!(lpid.is_some(), "late detached pid must be recorded");
                        if let Ok(rtext) = fs::read_to_string(&relay_pid_for_hook) {
                            if let Ok(rpid) = rtext.trim().parse::<u32>() {
                                for _ in 0..150 {
                                    if !platform::is_process_alive(rpid) {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                            }
                        }
                        fs::create_dir_all(target).expect("collide target to enter cleanup");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("unconfirmed tree exit returns structured Failed response");

            let late_pid: u32 = fs::read_to_string(&late_pid_file)
                .expect("read late pid")
                .trim()
                .parse()
                .expect("parse late pid");
            let late_was_alive = platform::is_process_alive(late_pid);
            let _ = std::process::Command::new("/bin/kill")
                .args(["-9", &late_pid.to_string()])
                .output();

            assert!(
                late_was_alive,
                "unverifiable post-reap PGID member must not be blindly killed"
            );
            assert_eq!(unconfirm_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                unconfirm_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_path = PathBuf::from(
                unconfirm_resp
                    .retained_temp_path
                    .expect("RetainedUncertain must report retained_temp_path"),
            );
            assert!(
                retained_path.join("repo").join("README.md").is_file(),
                "staging dir must NOT be deleted while process tree exit is unconfirmed"
            );

            // 3. 正例：可追踪的关管后代在 git clone 退出后仍存活 -> 保留的受监管句柄在清理前将其彻底终止，
            //    确认整树退出（ConfirmedTreeExited）后安全完成清理
            let trackable_script = dest_root.path().join("detached-trackable-upload-pack.sh");
            let trackable_pid_file = dest_root.path().join("trackable.pid");
            fs::write(
                &trackable_script,
                concat!(
                    "#!/bin/sh\n",
                    "sleep 20 </dev/null >/dev/null 2>&1 &\n",
                    "dpid=$!\n",
                    "printf '%s\\n' \"$dpid\" > \"$TURRET_TEST_DETACHED_PID.tmp\"\n",
                    "mv \"$TURRET_TEST_DETACHED_PID.tmp\" \"$TURRET_TEST_DETACHED_PID\"\n",
                    "sleep 0.05\n",
                    "exec \"$TURRET_TEST_GIT_BIN\" upload-pack \"$@\"\n"
                ),
            )
            .expect("write trackable upload-pack script");
            platform::set_executable_permissions(&trackable_script)
                .expect("chmod trackable script");

            let trackable_pid_for_hook = trackable_pid_file.clone();
            let saw_alive_before_cleanup = Arc::new(AtomicBool::new(false));
            let saw_alive_cb = Arc::clone(&saw_alive_before_cleanup);
            let trackable_target = dest_root.path().join("p004-trackable-target");
            let trackable_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: trackable_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p004-trackable".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    extra_clone_args: vec![OsString::from(format!(
                        "--upload-pack={}",
                        trackable_script.display()
                    ))],
                    extra_envs: vec![
                        (OsString::from("TURRET_TEST_GIT_BIN"), OsString::from(git_bin)),
                        (
                            OsString::from("TURRET_TEST_DETACHED_PID"),
                            trackable_pid_file.as_os_str().to_os_string(),
                        ),
                    ],
                    before_deliver_hook: Some(Box::new(move |target| {
                        if let Ok(s) = fs::read_to_string(&trackable_pid_for_hook) {
                            if let Ok(p) = s.trim().parse::<u32>() {
                                saw_alive_cb.store(platform::is_process_alive(p), Ordering::Release);
                            }
                        }
                        fs::create_dir_all(target).expect("collide target to trigger cleanup");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("trackable detached descendant cleanup returns Failed response");

            let detached_pid: u32 = fs::read_to_string(&trackable_pid_file)
                .expect("read trackable detached pid")
                .trim()
                .parse()
                .expect("parse trackable detached pid");
            let detached_still_alive = platform::is_process_alive(detached_pid);
            if detached_still_alive {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-9", &detached_pid.to_string()])
                    .output();
            }
            assert!(
                saw_alive_before_cleanup.load(Ordering::Acquire),
                "detached pipe-closed descendant must still be alive after git clone exited"
            );
            assert!(
                !detached_still_alive,
                "retained supervision handle must terminate trackable detached descendant before cleanup"
            );
            assert_eq!(trackable_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(trackable_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(trackable_resp.retained_temp_path.is_none());
        });
    }

    #[test]
    fn init_and_clone_preserve_trailing_spaces_without_silent_trim() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p110-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p110-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );

            // 前导空格目录名在全平台均应完整保留，绝不静默裁剪
            let leading_path = dest_root.path().join(" leading-repo");
            let resolved_leading =
                resolve_and_validate_repo_target_path(&leading_path.to_string_lossy(), true)
                    .expect("leading space directory name must be preserved");
            assert_eq!(resolved_leading.leaf_name, " leading-repo");

            let trailing_init = dest_root.path().join("init-spaced ");
            let trimmed_init = dest_root.path().join("init-spaced");
            if platform::current_platform() == PlatformTarget::Windows {
                let err =
                    resolve_and_validate_repo_target_path(&trailing_init.to_string_lossy(), true)
                        .expect_err(
                            "Windows must reject trailing spaces rather than silently trimming",
                        );
                assert_eq!(err.code, AppErrorCode::InvalidInput);
                return;
            }

            // POSIX：尾随空格路径与裁剪后路径拥有独立 target_path 与独立互斥键
            let res_spaced =
                resolve_and_validate_repo_target_path(&trailing_init.to_string_lossy(), true)
                    .expect("resolve trailing-space path");
            let res_trimmed =
                resolve_and_validate_repo_target_path(&trimmed_init.to_string_lossy(), true)
                    .expect("resolve non-spaced path");
            assert_eq!(res_spaced.leaf_name, "init-spaced ");
            assert_ne!(res_spaced.target_path, res_trimmed.target_path);
            assert_ne!(res_spaced.mutex_key, res_trimmed.mutex_key);

            // 真实 init_repo 到带尾随空格的目录，绝不创建裁剪后路径
            let init_resp = init_repo_internal(
                &manager,
                InitRepoRequest {
                    target_path: trailing_init.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-r2-p110-init-spaced".to_string(),
                },
                InitInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    ..InitInternalOptions::default()
                },
            )
            .await
            .expect("init_repo with trailing space path must succeed");
            assert!(trailing_init.join(".git").is_dir());
            assert!(
                !trimmed_init.exists(),
                "init_repo must NOT silently trim trailing space to create '{}'",
                trimmed_init.display()
            );
            assert!(init_resp.worktree_path.ends_with("init-spaced "));

            // 真实 clone_repo 到带尾随空格的目录，绝不创建裁剪后路径
            let trailing_clone = dest_root.path().join("clone-spaced ");
            let trimmed_clone = dest_root.path().join("clone-spaced");
            let clone_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: trailing_clone.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p110-clone-spaced".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("clone_repo with trailing space path must succeed");
            assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Completed);
            assert!(trailing_clone.join(".git").is_dir());
            assert!(
                !trimmed_clone.exists(),
                "clone_repo must NOT silently trim trailing space to create '{}'",
                trimmed_clone.display()
            );
            assert!(clone_resp
                .worktree_path
                .as_deref()
                .is_some_and(|p| p.ends_with("clone-spaced ")));
        });
    }

    #[test]
    fn amend_precheck_rejects_resolved_cherry_pick_and_revert_matching_reader() {
        let rt = build_test_rt();
        rt.block_on(async {
            let tmp_data = ExclusiveTempDir::new_or_panic("turret-writer-r2-p117-data");

            // 1. Cherry-pick 冲突解决并暂存（conflict_count == 0，但 CHERRY_PICK_HEAD 仍存在）
            let cp_repo = TempGitRepo::new("turret-writer-r2-p117-cp", true);
            cp_repo.git_ok(&["checkout", "-b", "cp-topic"]);
            cp_repo.write_file("tracked.txt", b"cp topic content\n");
            cp_repo.git_ok(&["add", "tracked.txt"]);
            cp_repo.git_ok(&["commit", "-m", "feat: cp topic"]);
            let cp_oid = cp_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            cp_repo.git_ok(&["checkout", "main"]);
            cp_repo.write_file("tracked.txt", b"cp main content\n");
            cp_repo.git_ok(&["add", "tracked.txt"]);
            cp_repo.git_ok(&["commit", "-m", "feat: cp main"]);
            let cp_res = cp_repo.git_raw(&["cherry-pick", &cp_oid]);
            assert!(!cp_res.status.success());

            let manager =
                RepoManager::new_with_data_dir(cp_repo.env_state.clone(), tmp_data.path());
            let (cp_handle, cp_snap0) = manager
                .open_repo_handle(cp_repo.path(), None)
                .await
                .expect("open cherry-picking repo");
            assert_eq!(cp_snap0.operation_kind, RepoOperationKind::CherryPicking);
            let cp_head_before = cp_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();

            // 解决冲突并暂存，使 conflict_count 归零，但 CHERRY_PICK_HEAD 仍存在
            cp_repo.write_file("tracked.txt", b"resolved cherry-pick content\n");
            let cp_snap1 = cp_handle
                .refresh_snapshot(None)
                .await
                .expect("refresh after resolving cp conflict");
            let cp_snap2 = stage_paths(
                &cp_handle,
                StagePathsRequest {
                    repo_id: cp_handle.repo_id().to_string(),
                    paths: vec!["tracked.txt".to_string()],
                    operation_id: "op-r2-p117-stage-cp".to_string(),
                    expected_state_version: cp_snap1.state_version,
                    expected_index_version: cp_snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved cherry-pick file");
            assert_eq!(cp_snap2.conflict_count, 0);
            assert!(cp_handle.git_dir().join("CHERRY_PICK_HEAD").is_file());

            // reader 与 writer 共用判定完全一致：双侧均拒绝 Amend
            assert!(!reader::can_amend_message_only(
                cp_handle.git_dir(),
                cp_snap2.head_kind,
                cp_snap2.head_oid.as_deref(),
                cp_snap2.operation_kind,
                cp_snap2.conflict_count > 0,
            ));
            let cp_amend_err = commit(
                &cp_handle,
                CommitRequest {
                    repo_id: cp_handle.repo_id().to_string(),
                    subject: "chore: forbidden amend during resolved cherry-pick".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-r2-p117-amend-cp".to_string(),
                    expected_state_version: cp_snap2.state_version,
                    expected_index_version: cp_snap2.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err(
                "amend must be rejected while CHERRY_PICK_HEAD exists even with 0 conflicts",
            );
            assert_eq!(cp_amend_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                cp_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
                cp_head_before
            );
            assert!(cp_handle.git_dir().join("CHERRY_PICK_HEAD").is_file());

            // 2. Revert 冲突解决并暂存（conflict_count == 0，但 REVERT_HEAD 仍存在）同样双侧拒绝 Amend
            let rv_repo = TempGitRepo::new("turret-writer-r2-p117-rv", true);
            rv_repo.write_file("tracked.txt", b"v2 content\n");
            rv_repo.git_ok(&["add", "tracked.txt"]);
            rv_repo.git_ok(&["commit", "-m", "feat: v2"]);
            let v2_oid = rv_repo
                .git_stdout(&["rev-parse", "HEAD"])
                .trim()
                .to_string();
            rv_repo.write_file("tracked.txt", b"v3 content\n");
            rv_repo.git_ok(&["add", "tracked.txt"]);
            rv_repo.git_ok(&["commit", "-m", "feat: v3"]);
            let rv_res = rv_repo.git_raw(&["revert", "--no-edit", &v2_oid]);
            assert!(!rv_res.status.success());

            let (rv_handle, _) = manager
                .open_repo_handle(rv_repo.path(), None)
                .await
                .expect("open reverting repo");
            rv_repo.write_file("tracked.txt", b"resolved revert content\n");
            let rv_snap1 = rv_handle.refresh_snapshot(None).await.expect("refresh rv");
            let rv_snap2 = stage_paths(
                &rv_handle,
                StagePathsRequest {
                    repo_id: rv_handle.repo_id().to_string(),
                    paths: vec!["tracked.txt".to_string()],
                    operation_id: "op-r2-p117-stage-rv".to_string(),
                    expected_state_version: rv_snap1.state_version,
                    expected_index_version: rv_snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved revert file");
            assert_eq!(rv_snap2.conflict_count, 0);
            assert!(rv_handle.git_dir().join("REVERT_HEAD").is_file());

            assert!(!reader::can_amend_message_only(
                rv_handle.git_dir(),
                rv_snap2.head_kind,
                rv_snap2.head_oid.as_deref(),
                rv_snap2.operation_kind,
                rv_snap2.conflict_count > 0,
            ));
            let rv_amend_err = commit(
                &rv_handle,
                CommitRequest {
                    repo_id: rv_handle.repo_id().to_string(),
                    subject: "chore: forbidden amend during resolved revert".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-r2-p117-amend-rv".to_string(),
                    expected_state_version: rv_snap2.state_version,
                    expected_index_version: rv_snap2.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("amend must be rejected while REVERT_HEAD exists even with 0 conflicts");
            assert_eq!(rv_amend_err.code, AppErrorCode::InvalidInput);
        });
    }

    #[test]
    fn init_and_clone_reject_nested_paths_inside_bare_repo_ancestors() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p118-bare");
            let data_dir = ExclusiveTempDir::new_or_panic("turret-writer-r2-p118-data");
            let manager = RepoManager::new_with_data_dir(remote.env_state.clone(), data_dir.path());

            let nested_cases = [
                remote.bare_dir.join("objects").join("new"),
                remote.bare_dir.join("new").join("sub"),
                remote.bare_dir.join("refs").join("heads").join("new-repo"),
                remote
                    .bare_dir
                    .join("deep-uncreated")
                    .join("nested")
                    .join("repo"),
            ];

            for (idx, bad_target) in nested_cases.iter().enumerate() {
                let init_err = init_repo(
                    &manager,
                    InitRepoRequest {
                        target_path: bad_target.to_string_lossy().into_owned(),
                        default_branch: Some("main".to_string()),
                        operation_id: format!("op-r2-p118-init-{idx}"),
                    },
                )
                .await
                .expect_err("init_repo inside bare repository ancestor chain must be rejected");
                assert_eq!(init_err.code, AppErrorCode::InvalidInput);

                let clone_err = clone_repo(
                    &manager,
                    CloneRepoRequest {
                        remote_url: remote.file_url(),
                        target_path: bad_target.to_string_lossy().into_owned(),
                        branch: Some("main".to_string()),
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: format!("op-r2-p118-clone-{idx}"),
                    },
                    |_frame| {},
                )
                .await
                .expect_err("clone_repo inside bare repository ancestor chain must be rejected");
                assert_eq!(clone_err.code, AppErrorCode::InvalidInput);
            }

            // 确认在拒绝前未向裸仓库内创建任何新目录
            assert!(!remote.bare_dir.join("objects").join("new").exists());
            assert!(!remote.bare_dir.join("new").exists());
            assert!(!remote.bare_dir.join("deep-uncreated").exists());
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    #[test]
    fn target_mutex_key_respects_filesystem_case_sensitivity() {
        let parent = Path::new("/tmp/turret-case-parent");
        let ci_upper = build_target_mutex_key(parent, "CaseRepo", false);
        let ci_lower = build_target_mutex_key(parent, "caserepo", false);
        assert_eq!(
            ci_upper, ci_lower,
            "case-insensitive volume must fold Repo and repo to the same mutex key"
        );

        let cs_upper = build_target_mutex_key(parent, "CaseRepo", true);
        let cs_lower = build_target_mutex_key(parent, "caserepo", true);
        assert_ne!(
            cs_upper, cs_lower,
            "case-sensitive volume must keep Repo and repo mutex keys distinct"
        );

        // 结合真实临时目录文件系统语义验证互斥锁行为
        let tmp = ExclusiveTempDir::new_or_panic("turret-writer-r2-p119-case");
        let canonical_tmp = fs::canonicalize(tmp.path()).expect("canonicalize tmp");
        let actual_case_sensitive = platform::is_dir_case_sensitive(&canonical_tmp);

        let upper_target = tmp.path().join("CaseRepo");
        let lower_target = tmp.path().join("caserepo");
        let res_upper =
            resolve_and_validate_repo_target_path(&upper_target.to_string_lossy(), false)
                .expect("resolve upper target");
        let res_lower =
            resolve_and_validate_repo_target_path(&lower_target.to_string_lossy(), false)
                .expect("resolve lower target");

        let _holder = TargetPathMutexGuard::try_acquire(
            res_upper.mutex_key.clone(),
            "op-r2-p119-upper",
            &res_upper.target_path,
        )
        .expect("acquire upper mutex");

        let lower_attempt = TargetPathMutexGuard::try_acquire(
            res_lower.mutex_key.clone(),
            "op-r2-p119-lower",
            &res_lower.target_path,
        );
        if actual_case_sensitive {
            assert!(
                lower_attempt.is_ok(),
                "case-sensitive volume must allow locking CaseRepo and caserepo concurrently"
            );
        } else {
            let err = lower_attempt
                .expect_err("case-insensitive volume must reject concurrent lock on caserepo");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
        }
    }

    #[test]
    fn clone_staging_guard_cleans_or_retains_on_marker_write_failure() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p120-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p120-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );

            // 1. 归属标记写入/落盘失败且暂存目录内无外来文件 -> RAII 守卫安全清理并返回 Cleaned（绝不误报 NotNeeded）
            let clean_target = dest_root.path().join("marker-fail-clean");
            let clean_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let clean_frames_cb = Arc::clone(&clean_frames);
            let clean_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: clean_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p120-marker-clean".to_string(),
                },
                move |frame| lock_std_mutex(&clean_frames_cb).push(frame),
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    fail_marker_write_hook: Some(Box::new(|_staging_dir| {})),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("marker write failure returns structured Failed response");
            assert_eq!(clean_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(clean_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(clean_resp.retained_temp_path.is_none());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
            let cap_clean = lock_std_mutex(&clean_frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&cap_clean, "op-r2-p120-marker-clean"),
                CloneTerminalKind::Failed
            );

            // 2. 归属标记落盘失败同时暂存目录出现外来文件 -> 保留现场并返回 RetainedUncertain 与实际残留路径
            let retain_target = dest_root.path().join("marker-fail-retain");
            let retain_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: retain_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p120-marker-retain".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    fail_marker_write_hook: Some(Box::new(|staging_dir| {
                        fs::write(
                            staging_dir.join("foreign_during_marker.txt"),
                            b"FOREIGN PAYLOAD\n",
                        )
                        .expect("inject foreign file before guard cleanup");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("marker write failure with foreign file returns structured Failed response");
            assert_eq!(retain_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                retain_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_dir = PathBuf::from(
                retain_resp
                    .retained_temp_path
                    .expect("RetainedUncertain must report retained_temp_path"),
            );
            assert_eq!(
                fs::read(retained_dir.join("foreign_during_marker.txt"))
                    .expect("foreign file must survive"),
                b"FOREIGN PAYLOAD\n"
            );
            assert!(manager.list_open_repo_ids().is_empty());
        });
    }

    #[test]
    fn clone_fast_cancel_before_start_prevents_clone_execution() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p121-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p121-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );

            // 1. 在 clone_repo 启动前先收到快速取消 -> 记入有界提前取消记录；随后同 operation_id 启动直接 Cancelled 且不执行克隆
            let early_op = "op-r2-p121-early-cancel".to_string();
            let early_cancel = cancel_clone(CloneCancelRequest {
                operation_id: early_op.clone(),
            })
            .await
            .expect("early cancel_clone must succeed");
            assert!(!early_cancel.accepted);
            assert!(early_cancel.already_terminal);

            let early_target = dest_root.path().join("should-never-exist");
            let early_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let early_frames_cb = Arc::clone(&early_frames);
            let early_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: early_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: early_op.clone(),
                },
                move |frame| lock_std_mutex(&early_frames_cb).push(frame),
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("pre-cancelled clone must return structured Cancelled response");

            assert_eq!(early_resp.terminal_kind, CloneTerminalKind::Cancelled);
            assert_eq!(early_resp.cleanup_status, CloneCleanupStatus::NotNeeded);
            assert!(early_resp.repo_id.is_none());
            assert!(!early_target.exists());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
            assert!(manager.list_open_repo_ids().is_empty());
            let captured = lock_std_mutex(&early_frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured, &early_op),
                CloneTerminalKind::Cancelled
            );

            // 2. 同步注册在首次 await 前生效：注册后立即 cancel_clone 必须受理（accepted=true）
            let sync_op = "op-r2-p121-sync-register";
            let (mut reg_guard, token, pre_cancelled) =
                CloneSessionRegistrationGuard::register(sync_op)
                    .expect("register clone session synchronously");
            assert!(!pre_cancelled);
            assert!(!token.is_cancelled());

            let cancel_task = tokio::spawn(cancel_clone(CloneCancelRequest {
                operation_id: sync_op.to_string(),
            }));
            for _ in 0..100 {
                if token.is_cancelled() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                token.is_cancelled(),
                "cancel_clone must immediately observe synchronously registered session"
            );
            reg_guard.finish(CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::NotNeeded,
                retained_temp_path: None,
            });
            let sync_cancel_resp = cancel_task
                .await
                .expect("join sync cancel task")
                .expect("sync cancel succeeds");
            assert!(sync_cancel_resp.accepted);
            assert!(!sync_cancel_resp.already_terminal);
        });
    }

    #[test]
    fn cancel_clone_rejected_during_failed_cleanup() {
        let rt = build_multi_thread_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p122-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p122-dest");
            let manager = Arc::new(RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            ));

            let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let op_id = "op-r2-p122-fail-cleanup-lock".to_string();
            let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);
            let mgr_task = Arc::clone(&manager);
            let fail_target = dest_root.path().join("fail-cleanup-race-target");

            let req = CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: fail_target.to_string_lossy().into_owned(),
                branch: Some("nonexistent/trigger-p122-fail".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: op_id.clone(),
            };
            let opts = CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                before_cleanup_hook: Some(Box::new(move |_staging_dir| {
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                })),
                ..CloneInternalOptions::default()
            };

            let clone_task = tokio::spawn(async move {
                clone_repo_internal(
                    &mgr_task,
                    req,
                    move |frame| lock_std_mutex(&frames_cb).push(frame),
                    opts,
                )
                .await
            });

            tokio::task::spawn_blocking(move || {
                entered_rx
                    .recv_timeout(Duration::from_secs(10))
                    .expect("failed clone must enter cleanup phase");
            })
            .await
            .expect("join entered_rx");

            // 失败清理期间调用 cancel_clone 绝不能返回 accepted=true，必须立即返回 already_terminal=true
            let cancel_during_fail = cancel_clone(CloneCancelRequest {
                operation_id: op_id.clone(),
            })
            .await
            .expect("cancel_clone during failed cleanup must not deadlock");
            assert!(!cancel_during_fail.accepted);
            assert!(cancel_during_fail.already_terminal);

            release_tx.send(()).expect("release failed cleanup barrier");
            let clone_resp = clone_task
                .await
                .expect("join failed clone task")
                .expect("failed clone returns structured Failed response");
            assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(clone_resp.cleanup_status, CloneCleanupStatus::Cleaned);

            let captured = lock_std_mutex(&frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured, &op_id),
                CloneTerminalKind::Failed
            );

            // 终态后再次取消幂等返回 Failed 的清理结果
            let post_cancel = cancel_clone(CloneCancelRequest {
                operation_id: op_id,
            })
            .await
            .expect("post-terminal cancel_clone");
            assert!(!post_cancel.accepted);
            assert!(post_cancel.already_terminal);
            assert_eq!(post_cancel.cleanup_status, CloneCleanupStatus::Cleaned);
        });
    }

    #[test]
    fn clone_delivery_rejects_staging_repo_replacement_drift() {
        let rt = build_test_rt();
        rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p123-remote");
            let decoy_repo = TempGitRepo::new("turret-writer-r2-p123-decoy", true);
            decoy_repo.write_file("DECOY.txt", b"unrelated decoy repository\n");
            decoy_repo.git_ok(&["add", "DECOY.txt"]);
            decoy_repo.git_ok(&["commit", "-m", "feat: decoy commit"]);

            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p123-dest");
            let manager = RepoManager::new_with_data_dir(
                remote.env_state.clone(),
                dest_root.path().join("app-data"),
            );
            let target_dir = dest_root.path().join("p123-delivered-target");
            let decoy_src = decoy_repo.path().to_path_buf();
            let swapped_aside = dest_root.path().join("original-verified-aside");

            let resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: target_dir.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p123-drift".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    // 在 Verifying 冻结 VerifiedCloneArtifactIdentity 之后、交付 rename 之前，
                    // 将暂存仓库替换为另一普通 Git 仓库
                    before_deliver_staging_hook: Some(Box::new(move |staging_dir, _target| {
                        let repo_in_staging = staging_dir.join("repo");
                        fs::rename(&repo_in_staging, &swapped_aside)
                            .expect("move verified staging repo aside");
                        fs::rename(&decoy_src, &repo_in_staging)
                            .expect("swap unrelated decoy repo into staging");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("drifted clone delivery must return structured Failed response");

            assert_eq!(resp.terminal_kind, CloneTerminalKind::Failed);
            assert!(resp.repo_id.is_none());
            assert!(
                !target_dir.exists(),
                "drifted decoy repo must never be delivered"
            );
            assert!(manager.list_open_repo_ids().is_empty());
            // 暂存目录已被替换为外来仓库，清理必须保留现场并返回 RetainedUncertain
            assert_eq!(resp.cleanup_status, CloneCleanupStatus::RetainedUncertain);
            let retained_dir = PathBuf::from(
                resp.retained_temp_path
                    .expect("swapped decoy repo must be retained with path"),
            );
            assert_eq!(
                fs::read(retained_dir.join("repo").join("DECOY.txt"))
                    .expect("decoy repo file must survive untouched"),
                b"unrelated decoy repository\n"
            );
        });
    }

    #[test]
    fn clone_terminal_cache_reused_operation_id_not_evicted_by_stale_fifo() {
        let mut reg = CloneRegistryState::default();
        let reused_id = "op-r2-p204-reused";

        // 第 1 代终态进入队头
        reg.record_terminal(
            reused_id,
            1,
            CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::Cleaned,
                retained_temp_path: None,
            },
        );

        // 填充其余 511 个不同 operation_id 填满 512 上限
        for idx in 1..MAX_BOUNDED_CLONE_TERMINAL_RECORDS {
            reg.record_terminal(
                &format!("op-r2-p204-fill-{idx}"),
                (idx as u64) + 1,
                CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::Cleaned,
                    retained_temp_path: None,
                },
            );
        }
        assert_eq!(
            reg.terminal_records.len(),
            MAX_BOUNDED_CLONE_TERMINAL_RECORDS
        );

        // 复用同一 operation_id 记录第 2 代新终态：旧 FIFO 队头必须被同步移除，新终态移至队尾
        reg.record_terminal(
            reused_id,
            2,
            CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::RetainedUncertain,
                retained_temp_path: Some("/tmp/gen2-retained".to_string()),
            },
        );
        assert_eq!(reg.terminal_order.len(), MAX_BOUNDED_CLONE_TERMINAL_RECORDS);

        // 再插入 2 条新记录触发两次队头淘汰：应淘汰 fill-1 / fill-2，绝不可提前淘汰刚更新的 reused_id
        for extra in 0..2u64 {
            reg.record_terminal(
                &format!("op-r2-p204-extra-{extra}"),
                10_000 + extra,
                CloneTerminalOutcome {
                    cleanup_status: CloneCleanupStatus::Cleaned,
                    retained_temp_path: None,
                },
            );
        }

        assert_eq!(
            reg.terminal_records.len(),
            MAX_BOUNDED_CLONE_TERMINAL_RECORDS
        );
        assert_eq!(reg.terminal_order.len(), MAX_BOUNDED_CLONE_TERMINAL_RECORDS);
        let retained = reg
            .terminal_records
            .get(reused_id)
            .expect("reused operation_id gen-2 terminal record must NOT be evicted by stale FIFO");
        assert_eq!(retained.generation, 2);
        assert_eq!(
            retained.outcome.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert_eq!(
            retained.outcome.retained_temp_path.as_deref(),
            Some("/tmp/gen2-retained")
        );
        assert!(!reg.terminal_records.contains_key("op-r2-p204-fill-1"));
        assert!(!reg.terminal_records.contains_key("op-r2-p204-fill-2"));
    }

    #[test]
    fn clone_stderr_incremental_consumer_bounds_memory_and_preserves_diagnostic_tail() {
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let emitter = Arc::new(CloneFrameEmitter::new(
            "op-r2-p208-stream".to_string(),
            move |frame| lock_std_mutex(&frames_cb).push(frame),
        ));
        let closed = Arc::new(AtomicBool::new(false));
        let mut consumer = CloneStderrIncrementalConsumer::new(
            Arc::clone(&emitter),
            Arc::clone(&closed),
            MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
        );

        // 1. 正常增量进度帧
        consumer.push_bytes(b"remote: Counting objects:  50% (10/20)\r");

        // 2. 注入超过 512 KiB 的连续重复进度输出，验证诊断尾部内存严格不超 64 KiB
        let repeated_chunk =
            b"Receiving objects:  42% (42/100), 1.00 MiB | 500.00 KiB/s\r".repeat(64);
        for _ in 0..160 {
            consumer.push_bytes(&repeated_chunk);
            assert!(
                consumer.diagnostic_tail.len() <= MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
                "diagnostic tail exceeded 64 KiB bound: {}",
                consumer.diagnostic_tail.len()
            );
        }
        assert!(consumer.diagnostic_tail.is_truncated());
        assert!(consumer.diagnostic_tail.total_bytes_seen() > 512 * 1024);

        // 3. 注入超过 16 KiB 无换行符的超长垃圾分片，随后以换行恢复正常进度解析
        let oversized_unbroken = vec![b'X'; MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES + 8192];
        for piece in oversized_unbroken.chunks(4096) {
            consumer.push_bytes(piece);
        }
        consumer.push_bytes(b"\nResolving deltas: 100% (10/10), done.\n");

        // 4. 末尾关键诊断错误行必须完整保留在有界诊断尾部中
        let fatal_tail =
            b"fatal: Authentication failed for 'https://example.com/org/private.git/'\n";
        consumer.push_bytes(fatal_tail);

        let final_tail = consumer.finish_and_take_tail();
        assert!(final_tail.len() <= MAX_CLONE_DIAGNOSTIC_TAIL_BYTES);
        let tail_text = String::from_utf8_lossy(&final_tail);
        assert!(
            tail_text.contains("fatal: Authentication failed"),
            "diagnostic tail must preserve trailing error message, got len={}",
            final_tail.len()
        );

        let captured = lock_std_mutex(&frames).clone();
        assert!(
            captured.iter().any(|f| matches!(
                f,
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Counting,
                    percent: Some(50),
                    ..
                }
            )),
            "expected Counting 50% progress frame"
        );
        assert!(
            captured.iter().any(|f| matches!(
                f,
                CloneStreamFrame::Progress {
                    phase: ClonePhase::Resolving,
                    percent: Some(100),
                    ..
                }
            )),
            "expected Resolving 100% progress frame after oversized unbroken line recovery"
        );
    }
}
