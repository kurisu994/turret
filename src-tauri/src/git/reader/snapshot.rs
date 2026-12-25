//! 仓库只读快照扫描、一致性锚点与重试入口。
use crate::git::state;

use super::{
    canonicalize_path, check_cancelled, compute_fixed_snapshot_id, compute_index_fingerprint,
    compute_worktree_fingerprint_with_targets, parse_ls_files_stage_z,
    parse_porcelain_v1_z_entries, probe_head_state_readonly, probe_operation_state_readonly,
    record_scan_worktree_targets, resolve_stale_versions_for_repo_hint, run_readonly_git,
    run_readonly_git_with_filter_recovery, verify_live_binding_matches_async, FixedIndexSnapshot,
    FrozenRepoIdentity, GitRepoBinding, IndexFingerprint, RawDiffBasis, RepoScanResult,
    ScanWorktreeRecord, MAX_SCAN_CONSISTENCY_RETRIES, NEXT_SCAN_WORKTREE_SEQ, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::ipc::RepoOperationKind;
use crate::ipc::RepoSnapshot;
use std::ffi::OsString;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// 扫描前后用于完整区间一致性复核的仓库身份、HEAD、流程状态与 Index 指纹快照
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RepoConsistencyAnchor {
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) canonical_common_dir: PathBuf,
    pub(super) is_linked_worktree: bool,
    head_kind: HeadKind,
    head_branch: Option<String>,
    head_oid: Option<String>,
    operation_kind: RepoOperationKind,
    operation_step: Option<u32>,
    operation_total: Option<u32>,
    index_fingerprint: IndexFingerprint,
}

/// 纯只读扫描仓库 HEAD / Index / 工作区，输出完整 RepoSnapshot、IndexFingerprint、FixedIndexSnapshot 与 worktree_fingerprint
pub async fn scan_repo_snapshot(
    repo_id: &str,
    worktree_path: &Path,
    state_version: u64,
    index_version: u64,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RepoScanResult, AppError> {
    super::scan_repo_snapshot_with_expected_identity(
        repo_id,
        worktree_path,
        None,
        state_version,
        index_version,
        env_state,
        cancel,
    )
    .await
}

/// 绑定已冻结预期规范身份执行纯只读仓库扫描：扫描前后均比对冻结身份，且在最后一次异步读取完成后复核实时身份
pub(crate) async fn scan_repo_snapshot_with_expected_identity(
    repo_id: &str,
    worktree_path: &Path,
    expected_identity: Option<&FrozenRepoIdentity>,
    state_version: u64,
    index_version: u64,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RepoScanResult, AppError> {
    scan_repo_snapshot_with_expected_identity_and_envs(
        repo_id,
        worktree_path,
        expected_identity,
        state_version,
        index_version,
        env_state,
        &[],
        cancel,
    )
    .await
}

/// 绑定已冻结预期规范身份与受控隔离环境变量覆盖执行纯只读仓库扫描（透传 `HOME`/`XDG_CONFIG_HOME`/`GIT_CONFIG_*` 避免读取宿主配置）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn scan_repo_snapshot_with_expected_identity_and_envs(
    repo_id: &str,
    worktree_path: &Path,
    expected_identity: Option<&FrozenRepoIdentity>,
    state_version: u64,
    index_version: u64,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<RepoScanResult, AppError> {
    check_cancelled(cancel, "Repository scan cancelled")?;

    let expected_binding_opt = expected_identity.map(GitRepoBinding::from_frozen);
    if let Some(expected_binding) = expected_binding_opt.as_ref() {
        verify_live_binding_matches_async(
            worktree_path,
            expected_binding,
            Some(repo_id),
            Some(index_version),
        )
        .await?;
    }

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        check_cancelled(cancel, "Repository scan cancelled")?;
        let scan_start_seq = NEXT_SCAN_WORKTREE_SEQ.fetch_add(1, Ordering::SeqCst);

        // 1. 扫描前边界：采集规范仓库身份、HEAD、流程状态与 Index 指纹
        let (before_paths, before_anchor) =
            probe_consistency_anchor(&runner, worktree_path, cancel).await?;
        let before_binding = GitRepoBinding::from_anchor(&before_anchor);
        if let Some(expected_binding) = expected_binding_opt.as_ref() {
            if &before_binding != expected_binding {
                let (latest_state, latest_index) =
                    resolve_stale_versions_for_repo_hint(Some(repo_id), Some(index_version));
                return Err(AppError::stale_state(
                    format!(
                        "Repository identity drifted before scan at '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                        worktree_path.display(),
                        expected_binding.worktree_root.display(),
                        expected_binding.git_dir.display(),
                        expected_binding.common_dir.display(),
                        expected_binding.is_linked_worktree,
                        before_binding.worktree_root.display(),
                        before_binding.git_dir.display(),
                        before_binding.common_dir.display(),
                        before_binding.is_linked_worktree,
                    ),
                    None,
                    latest_state,
                    latest_index,
                ));
            }
        }

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 2. 执行纯只读 `git status --porcelain=v1 -z -uall`（遇故障必需 filter 时执行精准驱动降级）
        let status_args = [
            OsString::from("status"),
            OsString::from("--porcelain=v1"),
            OsString::from("-z"),
            OsString::from("-uall"),
        ];
        let status_recovered = run_readonly_git_with_filter_recovery(
            &runner,
            &before_paths,
            &before_binding,
            &status_args,
            &[],
            None,
            RawDiffBasis::Unstaged,
            cancel,
            READONLY_GIT_TIMEOUT,
            "git status",
        )
        .await?;

        let parsed = parse_porcelain_v1_z_entries(&status_recovered.output.stdout)?;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 3. 采集纯只读固定 Index 条目（`git ls-files -s -z` 不触碰工作区 filter）
        let ls_files_args = [
            OsString::from("ls-files"),
            OsString::from("-s"),
            OsString::from("-z"),
        ];
        let ls_output = run_readonly_git(
            &runner,
            &before_binding,
            &[],
            &ls_files_args,
            cancel,
            READONLY_GIT_TIMEOUT,
        )
        .await?;
        if ls_output.cancelled {
            return Err(AppError::cancelled(
                None,
                "Repository scan cancelled while reading index entries",
                None,
                None,
            ));
        }
        if !ls_output.success {
            return Err(ls_output.to_git_error(
                &format!(
                    "git ls-files -s -z failed in {}",
                    before_anchor.canonical_worktree_root.display()
                ),
                None,
            ));
        }
        let fixed_entries = parse_ls_files_stage_z(&ls_output.stdout)?;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 4. 计算当前工作区变更文件确定性内容指纹（支持感知同一 Modified 文件的连续编辑与 P1-05 实时一致性校验）
        let wt_root_for_fp = before_anchor.canonical_worktree_root.clone();
        let files_for_fp = parsed.files.clone();
        let cancel_for_fp = cancel.cloned();
        let (worktree_fingerprint, scan_per_file_worktree) =
            tokio::task::spawn_blocking(move || {
                compute_worktree_fingerprint_with_targets(
                    &wt_root_for_fp,
                    &files_for_fp,
                    cancel_for_fp.as_ref(),
                )
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining worktree fingerprint calculation: {err}"
                ))
            })??;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 5. 扫描后边界：完整复核仓库规范身份、HEAD、流程状态与 Index 指纹，严禁拼装跨状态快照
        let (_after_paths, after_anchor) =
            probe_consistency_anchor(&runner, worktree_path, cancel).await?;
        if let Some(expected_binding) = expected_binding_opt.as_ref() {
            let after_binding = GitRepoBinding::from_anchor(&after_anchor);
            if &after_binding != expected_binding {
                let (latest_state, latest_index) =
                    resolve_stale_versions_for_repo_hint(Some(repo_id), Some(index_version));
                return Err(AppError::stale_state(
                    format!(
                        "Repository identity drifted during scan at '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                        worktree_path.display(),
                        expected_binding.worktree_root.display(),
                        expected_binding.git_dir.display(),
                        expected_binding.common_dir.display(),
                        expected_binding.is_linked_worktree,
                        after_binding.worktree_root.display(),
                        after_binding.git_dir.display(),
                        after_binding.common_dir.display(),
                        after_binding.is_linked_worktree,
                    ),
                    None,
                    latest_state,
                    latest_index,
                ));
            }
        }

        if after_anchor != before_anchor {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(AppError::stale_state(
                format!(
                    "Repository state changed concurrently while scanning {} after {MAX_SCAN_CONSISTENCY_RETRIES} retries",
                    before_anchor.canonical_worktree_root.display()
                ),
                None,
                None,
                None,
            ));
        }

        // 6. 在最后一次异步读取（含 probe_head_state_readonly）全部完成后再次复核实时规范身份
        let final_expected_binding = expected_binding_opt.as_ref().unwrap_or(&before_binding);
        verify_live_binding_matches_async(
            worktree_path,
            final_expected_binding,
            Some(repo_id),
            Some(index_version),
        )
        .await?;

        let conflict_count = u32::try_from(parsed.conflicted_paths.len()).unwrap_or(u32::MAX);
        let allowed_actions = state::compute_allowed_actions(
            after_anchor.head_oid.as_deref(),
            after_anchor.operation_kind,
            conflict_count,
            parsed.has_staged_changes,
            parsed.has_unstaged_changes,
        );

        let worktree_str = after_anchor
            .canonical_worktree_root
            .to_string_lossy()
            .into_owned();
        let git_dir_str = after_anchor
            .canonical_git_dir
            .to_string_lossy()
            .into_owned();
        let common_dir_str = after_anchor
            .canonical_common_dir
            .to_string_lossy()
            .into_owned();

        let snapshot_id = compute_fixed_snapshot_id(
            after_anchor.head_kind,
            after_anchor.head_oid.as_deref(),
            &after_anchor.index_fingerprint,
            &fixed_entries,
        );

        record_scan_worktree_targets(
            repo_id,
            ScanWorktreeRecord {
                start_seq: scan_start_seq,
                canonical_worktree_root: after_anchor.canonical_worktree_root.clone(),
                canonical_git_dir: after_anchor.canonical_git_dir.clone(),
                head_kind: after_anchor.head_kind,
                head_branch: after_anchor.head_branch.clone(),
                head_oid: after_anchor.head_oid.clone(),
                index_fingerprint_hash: after_anchor.index_fingerprint.content_hash.clone(),
                per_file: scan_per_file_worktree,
            },
        );

        let snapshot = RepoSnapshot {
            repo_id: repo_id.to_string(),
            worktree_path: worktree_str.clone(),
            git_dir_path: git_dir_str.clone(),
            state_version,
            index_version,
            head_kind: after_anchor.head_kind,
            head_branch: after_anchor.head_branch,
            head_oid: after_anchor.head_oid.clone(),
            operation_kind: after_anchor.operation_kind,
            operation_step: after_anchor.operation_step,
            operation_total: after_anchor.operation_total,
            conflict_count,
            conflicted_paths: parsed.conflicted_paths,
            files: parsed.files.clone(),
            allowed_actions,
        };

        let fixed_index_snapshot = FixedIndexSnapshot {
            repo_id: repo_id.to_string(),
            worktree_path: worktree_str,
            git_dir_path: git_dir_str,
            common_dir_path: common_dir_str,
            is_linked_worktree: after_anchor.is_linked_worktree,
            index_version,
            head_kind: after_anchor.head_kind,
            head_oid: after_anchor.head_oid,
            index_fingerprint: after_anchor.index_fingerprint.clone(),
            files: parsed.files,
            entries: fixed_entries,
            snapshot_id,
            canonical_worktree_root: after_anchor.canonical_worktree_root.clone(),
            canonical_git_dir: after_anchor.canonical_git_dir.clone(),
            canonical_common_dir: after_anchor.canonical_common_dir.clone(),
        };

        return Ok(RepoScanResult {
            snapshot,
            index_fingerprint: after_anchor.index_fingerprint,
            fixed_index_snapshot,
            canonical_worktree_root: after_anchor.canonical_worktree_root,
            canonical_git_dir: after_anchor.canonical_git_dir,
            canonical_common_dir: after_anchor.canonical_common_dir,
            is_linked_worktree: after_anchor.is_linked_worktree,
            worktree_fingerprint,
            status_filter_degraded: status_recovered.used_fallback,
            status_degraded_reason: status_recovered.reason,
        });
    }

    Err(AppError::stale_state(
        format!(
            "Repository state remained unstable while scanning {}",
            worktree_path.display()
        ),
        None,
        None,
        None,
    ))
}

/// 仓库一致性锚点探针（只读解析路径、规范身份、HEAD、进行中操作与 Index 指纹）
pub(super) async fn probe_consistency_anchor(
    runner: &ProcessRunner,
    worktree_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(state::RepoGitPaths, RepoConsistencyAnchor), AppError> {
    check_cancelled(cancel, "Repository consistency probe cancelled")?;

    let wt_owned = worktree_path.to_path_buf();
    let (paths, canon_wt, canon_git, canon_common, op_kind, op_step, op_total, index_fp) =
        tokio::task::spawn_blocking(move || {
            let paths = state::resolve_git_paths(&wt_owned)?;
            let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;
            let canon_git = canonicalize_path(&paths.git_dir, "git_dir")?;
            let canon_common = canonicalize_path(&paths.common_dir, "common_dir")?;
            // RES-R1-P1-11：启动任何配置读取或只读 Git 子进程前拦截 FIFO/socket/设备等特殊配置文件，防止内核阻塞拖垮重扫或关仓
            for special_candidate in [
                canon_common.join("config"),
                canon_git.join("config"),
                canon_git.join("config.worktree"),
            ] {
                if let Err(msg) =
                    crate::platform::reject_special_non_regular_entry(&special_candidate)
                {
                    return Err(AppError::io_error(msg));
                }
            }
            let (op_kind, op_step, op_total) = probe_operation_state_readonly(&canon_git)?;
            let index_fp = compute_index_fingerprint(&canon_git)?;
            Ok::<_, AppError>((
                paths,
                canon_wt,
                canon_git,
                canon_common,
                op_kind,
                op_step,
                op_total,
                index_fp,
            ))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining repository anchor probe: {err}"))
        })??;

    let binding = GitRepoBinding {
        worktree_root: canon_wt.clone(),
        git_dir: canon_git.clone(),
        common_dir: canon_common.clone(),
        is_linked_worktree: paths.is_linked_worktree,
    };

    let (head_kind, head_branch, head_oid) =
        probe_head_state_readonly(runner, &paths, &binding, cancel).await?;

    let anchor = RepoConsistencyAnchor {
        canonical_worktree_root: canon_wt,
        canonical_git_dir: canon_git,
        canonical_common_dir: canon_common,
        is_linked_worktree: paths.is_linked_worktree,
        head_kind,
        head_branch,
        head_oid,
        operation_kind: op_kind,
        operation_step: op_step,
        operation_total: op_total,
        index_fingerprint: index_fp,
    };

    Ok((paths, anchor))
}
