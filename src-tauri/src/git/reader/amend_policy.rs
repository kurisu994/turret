//! Amend 允许条件与远端上游状态探测。

use super::{
    is_valid_oid_bytes, probe_operation_state_readonly, probe_sequencer_todo_operation,
    run_readonly_git, run_readonly_git_c_locale, trim_ascii_bytes, GitRepoBinding,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::ipc::RepoOperationKind;
use std::ffi::OsString;
use std::path::Path;

/// 禁止执行 `git commit --amend` 的仓库状态阻塞原因（P1-17：供 `reader.rs` 与 `cli_writer.rs` 共用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AmendBlockReason {
    /// 空仓 Unborn HEAD（尚无提交可修订）
    UnbornHead,
    /// 正在进行合并操作（`MERGE_HEAD`）
    MergeInProgress,
    /// 正在进行 Cherry-pick 操作（`CHERRY_PICK_HEAD` 或 `sequencer/todo`）
    CherryPickInProgress,
    /// 正在进行 Revert 操作（`REVERT_HEAD` 或 `sequencer/todo`）
    RevertInProgress,
    /// 正在进行 Rebase 或 `git am` 操作（`rebase-merge/`、`rebase-apply/`）
    RebaseInProgress,
    /// 正在进行 Bisect 二分排查（`BISECT_LOG` / `BISECT_START`）
    BisectInProgress,
    /// 工作区/Index 存在未解决的合并冲突
    UnresolvedConflicts,
}

impl AmendBlockReason {
    /// 将阻塞原因转换为统一的结构化 `AppError`（未解决冲突返回 `RepoConflict`，其余状态返回 `InvalidInput`）
    pub(crate) fn into_app_error(self) -> AppError {
        match self {
            Self::UnbornHead => AppError::invalid_input(
                "Cannot amend commit on an unborn HEAD with no existing commits",
            ),
            Self::MergeInProgress => {
                AppError::invalid_input("Cannot amend commit while a merge is in progress")
            }
            Self::CherryPickInProgress => {
                AppError::invalid_input("Cannot amend commit while a cherry-pick is in progress")
            }
            Self::RevertInProgress => {
                AppError::invalid_input("Cannot amend commit while a revert is in progress")
            }
            Self::RebaseInProgress => {
                AppError::invalid_input("Cannot amend commit while a rebase or am is in progress")
            }
            Self::BisectInProgress => {
                AppError::invalid_input("Cannot amend commit while a git bisect is in progress")
            }
            Self::UnresolvedConflicts => AppError::repo_conflict(
                "Cannot commit while unresolved conflicts exist in the working copy",
                None,
                None,
                None,
            ),
        }
    }
}

/// 统一判定当前仓库状态是否允许执行 `git commit --amend`（P1-17：供 `reader.rs` 与 `cli_writer.rs` 共用）：
/// - 覆盖 Unborn HEAD、未解决冲突及所有实际禁止 Amend 的进行中操作标记
///   （`MERGE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge/`、`rebase-apply/`、`BISECT_LOG`、`BISECT_START`、`sequencer/todo`）；
/// - 特别覆盖 cherry-pick 冲突已解决并暂存（`has_unmerged_conflicts == false`）但 `CHERRY_PICK_HEAD` 仍存在的场景，一律拒绝。
pub(crate) fn check_amend_allowed(
    git_dir: &Path,
    head_kind: HeadKind,
    head_oid: Option<&str>,
    operation_kind: RepoOperationKind,
    has_unmerged_conflicts: bool,
) -> Result<(), AmendBlockReason> {
    if head_kind == HeadKind::Unborn || head_oid.is_none() {
        return Err(AmendBlockReason::UnbornHead);
    }

    if git_dir.join("MERGE_HEAD").is_file() || operation_kind == RepoOperationKind::Merging {
        return Err(AmendBlockReason::MergeInProgress);
    }

    if git_dir.join("CHERRY_PICK_HEAD").is_file()
        || operation_kind == RepoOperationKind::CherryPicking
    {
        return Err(AmendBlockReason::CherryPickInProgress);
    }

    if git_dir.join("REVERT_HEAD").is_file() || operation_kind == RepoOperationKind::Reverting {
        return Err(AmendBlockReason::RevertInProgress);
    }

    if git_dir.join("rebase-merge").is_dir()
        || git_dir.join("rebase-apply").is_dir()
        || operation_kind == RepoOperationKind::Rebasing
    {
        return Err(AmendBlockReason::RebaseInProgress);
    }

    if git_dir.join("BISECT_LOG").is_file() || git_dir.join("BISECT_START").is_file() {
        return Err(AmendBlockReason::BisectInProgress);
    }

    if let Some(seq_op) = probe_sequencer_todo_operation(git_dir) {
        return Err(match seq_op {
            RepoOperationKind::CherryPicking => AmendBlockReason::CherryPickInProgress,
            RepoOperationKind::Reverting => AmendBlockReason::RevertInProgress,
            RepoOperationKind::Merging => AmendBlockReason::MergeInProgress,
            RepoOperationKind::Rebasing => AmendBlockReason::RebaseInProgress,
            RepoOperationKind::None => unreachable!(),
        });
    }

    if has_unmerged_conflicts {
        return Err(AmendBlockReason::UnresolvedConflicts);
    }

    Ok(())
}

/// 统一判定当前仓库是否允许执行仅改提交说明的 Amend（P1-17：直接复用 `check_amend_allowed`）
pub(crate) fn can_amend_message_only(
    git_dir: &Path,
    head_kind: HeadKind,
    head_oid: Option<&str>,
    operation_kind: RepoOperationKind,
    has_unmerged_conflicts: bool,
) -> bool {
    check_amend_allowed(
        git_dir,
        head_kind,
        head_oid,
        operation_kind,
        has_unmerged_conflicts,
    )
    .is_ok()
}

/// 实时探测指定本地分支真实远端上游的结果（P2-05 + P1-12）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RemoteUpstreamProbe {
    /// 对应本地分支指向已偏离预期 `expected_head_oid`（探测期间发生外部提交或重置）
    BranchDrifted,
    /// 未配置上游，或仅配置了本地分支跟踪关系（`branch.<name>.remote = .` / 非 `refs/remotes/...`）
    NoRemoteUpstream,
    /// 已绑定真实远端跟踪分支并解析出远端跟踪提交 OID
    RemoteUpstream {
        upstream_ref: String,
        upstream_oid: String,
    },
}

/// 纯只读探测指定本地分支的真实远端上游引用与提交 OID（P2-05：严格排除 `remote=.` 本地跟踪分支，仅认真实 `refs/remotes/...` 上游）
pub(super) async fn probe_remote_upstream_for_branch(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    branch_name: &str,
    expected_head_oid: &str,
) -> Result<RemoteUpstreamProbe, AppError> {
    // 1. 先检查 `branch.<name>.remote` 配置，明确排除 `remote = .` 本地跟踪关系
    let remote_key = format!("branch.{branch_name}.remote");
    let cfg_args = [
        OsString::from("config"),
        OsString::from("--get"),
        OsString::from(remote_key),
    ];
    let cfg_out =
        run_readonly_git(runner, binding, &[], &cfg_args, None, READONLY_GIT_TIMEOUT).await?;
    if cfg_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline remote config lookup cancelled",
            None,
            None,
        ));
    }
    if !cfg_out.success {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }
    let remote_val = String::from_utf8_lossy(trim_ascii_bytes(&cfg_out.stdout)).into_owned();
    if remote_val.is_empty() || remote_val == "." {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }

    // 2. 按精确分支全名 `refs/heads/<branch>` 查询其当前提交 OID 与 `%(upstream)`，避免裸 `@{upstream}` 在切分支竞态下串枝
    let full_branch_ref = format!("refs/heads/{branch_name}");
    let ref_args = [
        OsString::from("for-each-ref"),
        OsString::from("--format=%(refname)%00%(objectname)%00%(upstream)"),
        OsString::from(&full_branch_ref),
    ];
    let ref_out =
        run_readonly_git_c_locale(runner, binding, &[], &ref_args, None, READONLY_GIT_TIMEOUT)
            .await?;
    if ref_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline upstream ref lookup cancelled",
            None,
            None,
        ));
    }
    if !ref_out.success {
        return Err(ref_out.to_git_error(
            &format!("git for-each-ref failed for '{full_branch_ref}'"),
            None,
        ));
    }

    let mut matched_branch: Option<(String, String)> = None;
    for raw_line in ref_out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == 0);
        let (Some(ref_b), Some(oid_b), Some(up_b)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let ref_str = String::from_utf8_lossy(ref_b);
        if ref_str == full_branch_ref {
            let oid_str = String::from_utf8_lossy(trim_ascii_bytes(oid_b)).to_ascii_lowercase();
            let up_str = String::from_utf8_lossy(trim_ascii_bytes(up_b)).into_owned();
            matched_branch = Some((oid_str, up_str));
            break;
        }
    }

    let Some((branch_oid, upstream_ref)) = matched_branch else {
        return Ok(RemoteUpstreamProbe::BranchDrifted);
    };
    if !branch_oid.eq_ignore_ascii_case(expected_head_oid) {
        return Ok(RemoteUpstreamProbe::BranchDrifted);
    }

    // 仅承认 `refs/remotes/...` 下的真实远端跟踪引用（双重拦截本地跟踪分支）
    if upstream_ref.is_empty() || !upstream_ref.starts_with("refs/remotes/") {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }

    // 3. 解析该远端跟踪引用对应的具体提交 OID（若上游分支已被删除 `[gone]` 则返回 NoRemoteUpstream）
    let verify_spec = format!("{upstream_ref}^{{commit}}");
    let up_oid_args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from(verify_spec),
    ];
    let up_oid_out = run_readonly_git(
        runner,
        binding,
        &[],
        &up_oid_args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if up_oid_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline upstream OID lookup cancelled",
            None,
            None,
        ));
    }
    if !up_oid_out.success {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }
    let raw_up_oid = trim_ascii_bytes(&up_oid_out.stdout);
    if !is_valid_oid_bytes(raw_up_oid) {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }
    let upstream_oid = std::str::from_utf8(raw_up_oid)
        .expect("ASCII hex OID is valid UTF-8")
        .to_ascii_lowercase();

    Ok(RemoteUpstreamProbe::RemoteUpstream {
        upstream_ref,
        upstream_oid,
    })
}

/// 纯只读探测当前仓库是否允许仅修改提交说明的 Amend（结合实时操作状态、未解决冲突与统一 `can_amend_message_only` 判定）
pub(super) async fn probe_can_amend_message_only_live(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    head_kind: HeadKind,
    head_oid: Option<&str>,
) -> Result<bool, AppError> {
    let git_dir_for_op = binding.git_dir.clone();
    let live_op_kind = tokio::task::spawn_blocking(move || {
        match probe_operation_state_readonly(&git_dir_for_op) {
            Ok((op, _, _)) => Ok(op),
            Err(_) if git_dir_for_op.join("rebase-apply").is_dir() => {
                Ok(RepoOperationKind::Rebasing)
            }
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining operation state probe for amend baseline: {err}"
        ))
    })??;

    let ls_u_args = [
        OsString::from("ls-files"),
        OsString::from("-u"),
        OsString::from("-z"),
    ];
    let ls_u_out =
        run_readonly_git(runner, binding, &[], &ls_u_args, None, READONLY_GIT_TIMEOUT).await?;
    if ls_u_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline conflict check cancelled",
            None,
            None,
        ));
    }
    if !ls_u_out.success {
        return Err(ls_u_out.to_git_error(
            &format!(
                "git ls-files -u failed in {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    let has_unmerged_conflicts = !ls_u_out.stdout.is_empty();

    let git_dir_for_check = binding.git_dir.clone();
    let head_oid_owned = head_oid.map(ToString::to_string);
    tokio::task::spawn_blocking(move || {
        super::can_amend_message_only(
            &git_dir_for_check,
            head_kind,
            head_oid_owned.as_deref(),
            live_op_kind,
            has_unmerged_conflicts,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining amend eligibility check: {err}"))
    })
}
