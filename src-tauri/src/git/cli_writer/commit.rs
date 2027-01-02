//! 提交与 `--no-verify` 提交执行：校验前置条件、运行带实时 Hook 输出脱敏的 Git 提交并解析结果。

use super::clone_crypto::run_blocking_hook_propagating_panic;
use super::commit_oid::{
    append_stream_incomplete_note_to_error, format_hook_stream_incomplete_note,
    read_commit_object_parents, read_trace2_hook_failure_evidence_async,
    resolve_created_commit_oid, sanitize_hook_diagnostic,
};
use super::process_line_sink::run_command_with_line_sink;
use super::write_errors::classify_commit_error;
use super::write_support::{
    build_write_git_command_with_auth_and_envs, check_cancelled, commit_precondition_matches,
    compute_index_fingerprint_async, ensure_no_external_index_lock, path_for_git_env,
    probe_state_async, verify_request_repo_id, verify_write_context_identity_async,
};
use super::{CommitOutcome, HookOutputSink, COMMIT_GIT_TIMEOUT, NO_VERIFY_SKIPPED_NOTE};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::IndexFingerprint;
use crate::git::state::{OperationExitAction, RepoStateProbe, StateAction};
use crate::git::{reader, state};
use crate::ipc::{AppError, CommitRequest, HeadKind, RepoOperationKind};
use crate::platform::{AuthMode, ExclusiveTempDir};
use crate::repo_manager::{RepoHandle, WriteOpRequest};
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub(super) struct CommitPrecondition {
    pub(super) head_kind: HeadKind,
    pub(super) head_branch: Option<String>,
    pub(super) head_oid: Option<String>,
    pub(super) operation_kind: RepoOperationKind,
    pub(super) conflict_count: u32,
    pub(super) index_fingerprint: IndexFingerprint,
}

struct CommitExecOutput {
    verified_created_oid: Option<String>,
    fallback_head_oid: Option<String>,
    pub(super) hook_stdout: String,
    pub(super) hook_stderr: String,
    ctx_for_undo: crate::repo_manager::WriteContext,
    undo_pre: crate::undo_stack::capture::CapturedPreStateOrSkip<
        crate::undo_stack::capture::CommitUndoPreState,
    >,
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

pub(crate) async fn commit_internal(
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
    let subject_for_undo = request.subject.clone();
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
            head_branch: pre_snap.head_branch,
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
    let extra_envs = handle.git_env_overrides();
    let handle_for_write = handle;
    let handle_for_post = handle;

    let outcome = handle
        .execute_write_with_post_publish(
            write_req,
            cancel,
            move |ctx| async move {
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git commit cancelled",
            )?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
            verify_write_context_identity_async(&ctx).await?;

            let initial_probe =
                probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                    .await?;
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
                head_branch: initial_probe.head_branch.clone(),
                head_oid: initial_probe.head_oid.clone(),
                operation_kind: initial_probe.operation_kind,
                conflict_count: initial_probe.conflict_count,
                index_fingerprint: initial_index_fp,
            };

            let runner = ProcessRunner::new(ctx.env_state.clone())
                .with_extra_envs(ctx.git_env_overrides.clone());
            let pre_head_parents = if amend {
                match baseline.head_oid.as_deref() {
                    Some(head_oid) => {
                        read_commit_object_parents(&runner, &ctx, head_oid, &extra_envs).await?
                    }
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

            // P1-02：在最终 HEAD/Index 前置校验与测试钩子之前完成撤销写前快照捕获，
            // 随后由最后一次前置校验与冻结基线交叉核对，彻底封闭捕获期间外部新增暂存内容溜进提交的窗口
            let undo_pre = crate::undo_stack::capture_commit_pre_state(
                handle_for_write,
                &ctx,
                amend,
                &subject_for_undo,
                ctx.cancel.as_ref(),
            )
            .await?;

            if let Some(test_hook) = before_final_check {
                run_blocking_hook_propagating_panic(test_hook, "pre-commit test hook").await?;
            }

            // 临时消息文件与写前撤销捕获完成之后、`git commit` 启动前的最后一步复核：
            // 严格校验取消标志、仓库规范身份、外部 index.lock、HEAD OID、Index 指纹与操作状态，
            // 最大限度收敛与外部进程之间的竞争窗口
            check_cancelled(
                ctx.cancel.as_ref(),
                &ctx.operation_id,
                "git commit cancelled",
            )?;
            verify_write_context_identity_async(&ctx).await?;
            ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;

            let final_probe =
                probe_state_async(&ctx.worktree_root, &ctx.env_state, &ctx.git_env_overrides)
                    .await?;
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

            // P0-07 / P1-02 / R2-19 / R2-21：若成功捕获写前撤销快照，交叉核对 pre_head（含精确分支名！）与冻结基线完全一致；
            // 若仅因撤销预算超限而跳过撤销记录（Skipped），绝不阻断正常正向提交
            if let crate::undo_stack::capture::CapturedPreStateOrSkip::Captured(ref pre_state) =
                undo_pre
            {
                let captured_head_matches = match (&pre_state.pre_head, baseline.head_kind) {
                    (
                        crate::undo_stack::types::CapturedHeadState::Unborn { branch_ref },
                        HeadKind::Unborn,
                    ) => {
                        let expected_branch = branch_ref.strip_prefix("refs/heads/");
                        baseline.head_oid.is_none()
                            && baseline.head_branch.as_deref() == expected_branch
                    }
                    (
                        crate::undo_stack::types::CapturedHeadState::Branch {
                            short_name, oid, ..
                        },
                        HeadKind::Normal,
                    ) => {
                        baseline.head_oid.as_deref() == Some(oid.as_str())
                            && baseline.head_branch.as_deref() == Some(short_name.as_str())
                    }
                    (
                        crate::undo_stack::types::CapturedHeadState::Detached { oid },
                        HeadKind::Detached,
                    ) => {
                        baseline.head_oid.as_deref() == Some(oid.as_str())
                            && baseline.head_branch.is_none()
                    }
                    _ => false,
                };
                if !captured_head_matches {
                    return Err(AppError::stale_state(
                        "提交前捕获的 HEAD 分支名或提交状态与冻结基线不一致，已中止提交以防错误记录撤销基线",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
            }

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
            let mut cmd = build_write_git_command_with_auth_and_envs(
                &runner,
                &ctx,
                &args,
                true,
                AuthMode::ForegroundInteractive,
                &extra_envs,
            )?;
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
                &extra_envs,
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
                ctx_for_undo: ctx,
                undo_pre,
            })
        },
        move |exec_out: CommitExecOutput, snapshot, rescan_err| async move {
            if let Some(err) = rescan_err {
                // R2-13：提交已生效但写后重扫失败，必须立即使旧撤销栈失效，防止展示或重放过期旧栈顶
                crate::undo_stack::capture::commit_captured_undo_outcome(
                    handle_for_post,
                    Err(format!(
                        "{}已生效但写后重扫失败，已跳过撤销记录并清理过期撤销栈顶",
                        if amend { "修正提交" } else { "提交" }
                    )),
                );
                return Err(err);
            }
            // 明确区分本次提交创建的 commit_oid 与写后重扫时仓库的当前 HEAD（防止被 post-commit Hook 移动 HEAD 误导）
            let commit_oid = if let Some(verified_oid) = exec_out.verified_created_oid {
                verified_oid
            } else if let Some(fallback_oid) = exec_out.fallback_head_oid {
                if snapshot.head_oid.as_deref() == Some(fallback_oid.as_str()) {
                    fallback_oid
                } else {
                    crate::undo_stack::capture::commit_captured_undo_outcome(
                        handle_for_post,
                        Err("提交已生效但写后 HEAD 发生漂移，已清理过期撤销栈顶".to_string()),
                    );
                    return Err(AppError::stale_state(
                        "Commit completed, but HEAD drifted before the created commit OID could be reliably confirmed",
                        Some(operation_id_for_err),
                        Some(snapshot.state_version),
                        Some(snapshot.index_version),
                    ));
                }
            } else {
                crate::undo_stack::capture::commit_captured_undo_outcome(
                    handle_for_post,
                    Err("提交已生效但无法可靠确认新提交 OID，已清理过期撤销栈顶".to_string()),
                );
                return Err(AppError::stale_state(
                    "Commit completed, but the newly created commit OID could not be reliably confirmed due to HEAD drift",
                    Some(operation_id_for_err),
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            };

            // P0-08 / P1-08 / P2-04：在写锁内 post_publish 阶段以已确认的 commit_oid 装配并提交撤销记录，绝不吞错
            let finalize_res = crate::undo_stack::finalize_commit_undo_record(
                handle_for_post,
                &exec_out.ctx_for_undo,
                exec_out.undo_pre,
                &commit_oid,
            )
            .await;
            let undo_outcome = crate::undo_stack::capture::flatten_finalize_outcome(
                if amend { "修正提交" } else { "提交" },
                finalize_res,
            );
            crate::undo_stack::capture::commit_captured_undo_outcome(handle_for_post, undo_outcome);

            let (skipped_hooks, skipped_hooks_note) = if no_verify {
                (
                    vec!["pre-commit".to_string(), "commit-msg".to_string()],
                    Some(NO_VERIFY_SKIPPED_NOTE.to_string()),
                )
            } else {
                (Vec::new(), None)
            };

            let commit_outcome = CommitOutcome {
                snapshot: snapshot.clone(),
                commit_oid,
                hook_stdout: exec_out.hook_stdout,
                hook_stderr: exec_out.hook_stderr,
                skipped_hooks,
                skipped_hooks_note,
            };
            Ok((commit_outcome, snapshot))
        },
        )
        .await?;

    Ok(outcome.value)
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

pub(super) fn map_operation_exit_command(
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
