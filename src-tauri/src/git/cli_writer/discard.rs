//! 工作区文件 Discard 写引擎：已跟踪文件按可恢复 Index 恢复（保留已暂存改动、绝不 untrack），未跟踪条目基于已钉住父目录句柄安全移入废纸篓（失败绝不永久删除），并执行必填确认锚点重验、恢复前 Index/HEAD 复核、混合批次实时刷新、三态回收回执与部分结果/重扫失败保留

use super::discard_guard::{
    audit_untracked_directory_visibility, capture_bound_leaf_sync,
    reject_case_alias_or_tracked_dir_collision, verify_leaf_matches_expected_target,
    verify_target_within_published_snapshot, BatchCreatedAncestors, BoundDiscardLeaf,
    PinnedAncestorDirPool, PinnedWorktreeAncestorChain, SnapshotLookupIndex,
};
use super::discard_index::{
    fold_path_case_key, probe_head_signature_readonly, read_discard_authoritative_view,
    verify_index_blob_recoverable, DiscardAuthoritativeView,
};
use super::hunk_discard::HunkDiscardPublishIoInjector;
use super::process_stdin::run_command_with_stdin_file;
use super::stage_paths_guard::{validate_write_repo_paths_async, write_nul_paths_temp_file_async};
use super::stage_state::ValidatedWritePath;
use super::write_errors::classify_git_write_error;
use super::write_support::{
    apply_d0_isolation_auth_env_lockdown, build_readonly_aux_git_command,
    build_write_git_command_with_auth_and_envs, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, verify_request_repo_id, verify_write_context_identity_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{self, Sha256, WorktreeTargetFingerprint};
use crate::ipc::{
    sanitize_diagnostic, AppError, DiscardExpectedTarget, DiscardFileOutcomeKind,
    DiscardFileResult, DiscardFilesRequest, DiscardFilesResponse, DiscardPendingItem,
    DiscardTargetKind, RepoSnapshot,
};
use crate::ipc_m12::{check_no_overlapping_repo_paths, validate_discard_files_request};
use crate::platform::{
    self, AuthMode, ExclusiveTempDir, FileIdentity, PathResolutionMode, TrashMoveDisposition,
    TrashTarget,
};
use crate::repo_manager::{
    IsolatedTrashPolicy, PreparedWorktreeBaseline, RepoHandle, RepoSessionToken, WriteContext,
    WriteOpRequest,
};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub use super::discard_guard::probe_discard_expected_target_sync;

/// 测试专用竞态/中途取消/后置重扫与局部错误注入钩子集合
#[cfg(test)]
#[derive(Default)]
pub(crate) struct DiscardTestHooks {
    /// 第 1 个已跟踪项启动恢复紧邻之前触发（P0-N02）
    pub(super) before_restore_spawn: Option<Box<dyn FnOnce() + Send + 'static>>,
    /// 每个已跟踪项启动恢复紧邻之前触发（0-based，P1-05 / P0-09）
    pub(crate) before_restore_item: Option<Box<dyn FnMut(usize) + Send + 'static>>,
    /// 隔离整文件恢复耗时准备（检出、复制、元数据/ACL 写回与刷盘）完成后、最终正文/取消复核紧邻前触发（P0-R7-04 / P1-R7-08 / R3-04）
    pub(crate) after_restore_temp_prepared: Option<Arc<dyn Fn(usize) + Send + Sync + 'static>>,
    /// 每个未跟踪项移入废纸篓前（外层复核前）触发（0-based）
    pub(super) before_trash_item: Option<Box<dyn FnMut(usize) + Send + 'static>>,
    /// 每个未跟踪项在阻塞任务内完成最终祖先/内容复核后、dir-fd 相对移动紧邻前触发（0-based，P0-05 / P1-09）
    pub(super) before_trash_commit: Option<Arc<dyn Fn(usize) + Send + Sync + 'static>>,
    /// Discard 写主体完成、写后重扫开始前触发（P1-05）
    pub(super) after_discard_before_rescan: Option<Box<dyn FnOnce() + Send + 'static>>,
    /// 在指定已跟踪项索引（0-based）注入临时文件创建失败（P1-05）
    pub(super) inject_temp_file_failure_at_tracked_item: Option<usize>,
    /// 在指定已跟踪项索引（0-based）注入恢复子进程启动失败（P1-05）
    pub(super) inject_spawn_failure_at_tracked_item: Option<usize>,
    /// 在指定已跟踪项索引（0-based）向同目录临时文件底层 `Write` 注入部分写入 I/O 错误（如 `ENOSPC`/`EDQUOT`，P0-R7-03）
    pub(super) inject_restore_publish_io_error_at_tracked_item:
        Option<(usize, HunkDiscardPublishIoInjector)>,
    /// 在指定未跟踪项索引（0-based）注入废纸篓阻塞任务 Join 异常（P1-05）
    pub(super) inject_trash_join_failure_at_untracked_item: Option<usize>,
}

#[cfg(not(test))]
#[derive(Default)]
struct DiscardTestHooks {
    before_restore_spawn: Option<Box<dyn FnOnce() + Send + 'static>>,
    before_restore_item: Option<Box<dyn FnMut(usize) + Send + 'static>>,
    after_restore_temp_prepared: Option<Arc<dyn Fn(usize) + Send + Sync + 'static>>,
    before_trash_item: Option<Box<dyn FnMut(usize) + Send + 'static>>,
    before_trash_commit: Option<Arc<dyn Fn(usize) + Send + Sync + 'static>>,
    after_discard_before_rescan: Option<Box<dyn FnOnce() + Send + 'static>>,
    inject_temp_file_failure_at_tracked_item: Option<usize>,
    inject_spawn_failure_at_tracked_item: Option<usize>,
    inject_restore_publish_io_error_at_tracked_item: Option<(usize, HunkDiscardPublishIoInjector)>,
    inject_trash_join_failure_at_untracked_item: Option<usize>,
}

struct PlannedTrackedDiscard {
    raw_bytes: Vec<u8>,
    rel_path: PathBuf,
    canonical_repo_path: String,
    display_label: String,
    mode: u32,
    blob_oid: String,
    ancestors: PinnedWorktreeAncestorChain,
    bound_leaf: BoundDiscardLeaf,
}

struct PlannedUntrackedDiscard {
    raw_bytes: Vec<u8>,
    rel_path: PathBuf,
    canonical_repo_path: String,
    display_label: String,
    ancestors: PinnedWorktreeAncestorChain,
    bound_leaf: BoundDiscardLeaf,
}

enum ClassifiedDiscardItem {
    Tracked(PlannedTrackedDiscard),
    Untracked(PlannedUntrackedDiscard),
}

struct DiscardExecutionSummary {
    results: Vec<DiscardFileResult>,
    pending_paths: Vec<DiscardPendingItem>,
    partial_failure: bool,
    cancelled: bool,
    error_message: Option<String>,
    refresh_failed: bool,
    refresh_error: Option<String>,
    undo_outcome: Option<Result<Option<crate::undo_stack::types::UndoRecord>, String>>,
}

/// 在队列内完成分类、ITA 识别、非目录祖先拦截、必填确认锚点 + 已发布快照/有效代次按需准备基线双重校验及大小写别名保护，
/// 并通过共享目录句柄池防止大批量 Discard 耗尽进程文件描述符（P1-R5-03 / P1-R5-11）
#[allow(clippy::too_many_arguments)]
fn classify_and_bind_discard_items_sync(
    canonical_worktree_root: &Path,
    validated_paths: Vec<ValidatedWritePath>,
    expected_map: &HashMap<Vec<u8>, DiscardExpectedTarget>,
    snapshot: &RepoSnapshot,
    published_targets: &HashMap<String, WorktreeTargetFingerprint>,
    prepared_targets: &HashMap<String, PreparedWorktreeBaseline>,
    expected_session_generation: u64,
    view: &DiscardAuthoritativeView,
    cancel: Option<&CancellationToken>,
) -> Result<(Vec<ClassifiedDiscardItem>, PinnedAncestorDirPool), AppError> {
    let case_sensitive = platform::is_dir_case_sensitive(canonical_worktree_root);
    let all_raw: Vec<Vec<u8>> = validated_paths.iter().map(|v| v.raw_bytes.clone()).collect();
    // P1-05：在大小写不敏感卷上额外拦截大小写不同的父子重叠路径（如 `Dir` 与 `dir/a`）
    check_no_overlapping_repo_paths(&all_raw, !case_sensitive)?;

    let mut dir_pool = PinnedAncestorDirPool::new(case_sensitive);
    // P2-R7-02：一次性建立快照路径与未跟踪目录祖先查找表，消除批量 Discard 主流程的二次复杂度
    let snapshot_index = SnapshotLookupIndex::build(snapshot);
    let empty_xattr_sig = reader::empty_xattrs_digest();
    let mut plan = Vec::with_capacity(validated_paths.len());

    for item in validated_paths {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "文件 Discard 分类与锚点绑定已取消",
                None,
                None,
            ));
        }

        let canonical_repo_path = reader::encode_repo_path_bytes(&item.raw_bytes);
        let display_label = String::from_utf8_lossy(&item.raw_bytes).into_owned();

        // P0-04：必填确认锚点缺失一律直接拒绝，绝不退回未绑定路径
        let Some(expected) = expected_map.get(&item.raw_bytes) else {
            return Err(AppError::invalid_input(format!(
                "路径 '{display_label}' 缺少必填的确认目标锚点（expectedTargets），已拒绝执行 Discard"
            )));
        };

        // 1. 冲突条目一律禁止直接 Discard
        if view.unmerged_paths.contains(&item.raw_bytes) {
            return Err(AppError::repo_conflict(
                format!(
                    "文件 '{display_label}' 处于未解决合并冲突状态，禁止直接 Discard，请先解决冲突或中止当前操作"
                ),
                None,
                None,
                None,
            ));
        }

        // 2. P0-02：识别全部形态的 `git add -N`（intent-to-add）占位条目（含重命名后 git add -N）
        let is_ita = view.intent_to_add_paths.contains(&item.raw_bytes)
            || (!case_sensitive
                && view
                    .intent_to_add_paths
                    .iter()
                    .any(|p| fold_path_case_key(p) == fold_path_case_key(&item.raw_bytes)));
        if is_ita {
            return Err(AppError::invalid_input(format!(
                "文件 '{display_label}' 为 git add -N（intent-to-add）意图新增条目，Index 中不存在可恢复的暂存内容；为防止绕过废纸篓永久删除工作区唯一副本，已拒绝直接 Discard"
            )));
        }

        // 3. 已跟踪 stage 0 条目：绑定祖先链（P0-03）与叶节点全量内容/身份快照（P0-04 / P0-05 / P1-02）
        if let Some((mode, blob_oid)) = view.stage0_entries.get(&item.raw_bytes) {
            if *mode == 0o160000 {
                return Err(AppError::invalid_input(format!(
                    "子模块条目 '{display_label}' 暂不支持直接文件级 Discard"
                )));
            }
            let ancestors = PinnedWorktreeAncestorChain::bind_with_pool(
                canonical_worktree_root,
                &item.rel_path,
                &display_label,
                true,
                &mut dir_pool,
            )?;
            let bound_leaf = capture_bound_leaf_sync(
                canonical_worktree_root,
                &ancestors,
                &mut dir_pool,
                &item.raw_bytes,
                &item.rel_path,
                &display_label,
                cancel,
            )?;
            if bound_leaf.kind == DiscardTargetKind::Directory {
                return Err(AppError::invalid_input(format!(
                    "已跟踪路径 '{display_label}' 当前在工作区中为目录，请先手动处理目录冲突后再 Discard"
                )));
            }

            // P0-R7-02：保护附属内容绝不因类型转换或符号链接替换而静默丢失：
            // 1) Index 为符号链接（120000）或其他非常规文件类型，而工作区为带有独立 xattr/资源分支/ACL/Windows ADS 的常规文件 -> 无法安全转移附属内容，执行前明确拒绝；
            // 2) 工作区为带有非空自身扩展属性的符号链接 -> 恢复会删除旧符号链接节点及附属属性，执行前明确拒绝。
            let has_non_empty_xattrs = bound_leaf
                .xattrs_digest
                .is_some_and(|d| d != empty_xattr_sig);
            let has_explicit_acl = bound_leaf.acl_bytes.is_some();
            if bound_leaf.kind == DiscardTargetKind::RegularFile
                && !matches!(*mode, 0o100644 | 0o100755)
                && (has_non_empty_xattrs || has_explicit_acl)
            {
                return Err(AppError::invalid_input(format!(
                    "已跟踪路径 '{display_label}' 当前在工作区为带有独立扩展属性、资源分支、ACL 或命名数据流的常规文件，而 Index 中为非普通文件（mode {:06o}，如符号链接），无法在整文件恢复时安全转移附属内容，已拒绝恢复并完整保留原文件",
                    *mode
                )));
            }
            if bound_leaf.kind == DiscardTargetKind::Symlink && has_non_empty_xattrs {
                return Err(AppError::invalid_input(format!(
                    "已跟踪符号链接 '{display_label}' 自身带有独立扩展属性或资源分支，整文件恢复无法安全转移符号链接上的附属内容，已拒绝恢复并完整保留原符号链接"
                )));
            }

            // P0-04 / P1-04 / P2-R3-02 / P1-R5-03 / P1-R7-01 / P2-R7-02 / P1-R8-03：必须同时通过用户确认锚点核对 + 已发布快照/同会话有效代次按需基线核对
            verify_leaf_matches_expected_target(&bound_leaf, expected, &display_label)?;
            verify_target_within_published_snapshot(
                canonical_worktree_root,
                snapshot,
                &snapshot_index,
                published_targets,
                prepared_targets,
                expected_session_generation,
                expected.preparation_token.as_str(),
                &canonical_repo_path,
                &item.raw_bytes,
                &item.rel_path,
                &bound_leaf,
                true,
                view,
                &display_label,
                cancel,
            )?;

            plan.push(ClassifiedDiscardItem::Tracked(PlannedTrackedDiscard {
                raw_bytes: item.raw_bytes,
                rel_path: item.rel_path,
                canonical_repo_path,
                display_label,
                mode: *mode,
                blob_oid: blob_oid.clone(),
                ancestors,
                bound_leaf,
            }));
            continue;
        }

        // 4. 拒绝包含已跟踪文件的目录前缀
        if view.dir_prefixes.contains(&item.raw_bytes) {
            return Err(AppError::invalid_input(format!(
                "目录 '{display_label}' 下存在已被 Git 追踪的文件，禁止整目录 Discard"
            )));
        }

        // 5. 未跟踪路径：必须全部父目录存在且非符号链接/非阻挡文件，捕获叶节点身份与全量内容指纹
        let ancestors = PinnedWorktreeAncestorChain::bind_with_pool(
            canonical_worktree_root,
            &item.rel_path,
            &display_label,
            false,
            &mut dir_pool,
        )?;
        let bound_leaf = capture_bound_leaf_sync(
            canonical_worktree_root,
            &ancestors,
            &mut dir_pool,
            &item.raw_bytes,
            &item.rel_path,
            &display_label,
            cancel,
        )?;
        if bound_leaf.kind == DiscardTargetKind::Missing {
            return Err(AppError::invalid_input(format!(
                "路径 '{display_label}' 在工作区与索引中均不存在，无法执行 Discard"
            )));
        }

        // P1-04：拦截大小写不敏感卷路径别名与物理目录节点碰撞
        reject_case_alias_or_tracked_dir_collision(
            canonical_worktree_root,
            &item.raw_bytes,
            &bound_leaf,
            view,
            case_sensitive,
            &display_label,
        )?;

        // P1-04：拦截空目录、被忽略文件与不在实时可见未跟踪清单中的路径；整目录严格检查不夹带任何被忽略文件
        if bound_leaf.kind == DiscardTargetKind::Directory {
            audit_untracked_directory_visibility(
                &item.raw_bytes,
                &bound_leaf,
                view,
                case_sensitive,
                &display_label,
            )?;
        } else {
            if view.is_path_ignored(&item.raw_bytes, case_sensitive) {
                return Err(AppError::invalid_input(format!(
                    "路径 '{display_label}' 为被 Git 忽略的文件，不在工作区可见未跟踪变更范围内，已拒绝 Discard"
                )));
            }
            if !view.visible_untracked_files.contains(&item.raw_bytes) {
                return Err(AppError::invalid_input(format!(
                    "路径 '{display_label}' 不在当前实时可见未跟踪文件清单中（可能存在路径别名或尚未纳入状态），已拒绝 Discard"
                )));
            }
        }

        // P0-04 / P1-04 / P2-R3-02 / P1-R5-03 / P1-R7-01 / P2-R7-02 / P1-R8-03：必须同时通过用户确认锚点核对 + 已发布快照/同会话有效代次按需基线核对
        verify_leaf_matches_expected_target(&bound_leaf, expected, &display_label)?;
        verify_target_within_published_snapshot(
            canonical_worktree_root,
            snapshot,
            &snapshot_index,
            published_targets,
            prepared_targets,
            expected_session_generation,
            expected.preparation_token.as_str(),
            &canonical_repo_path,
            &item.raw_bytes,
            &item.rel_path,
            &bound_leaf,
            false,
            view,
            &display_label,
            cancel,
        )?;

        plan.push(ClassifiedDiscardItem::Untracked(PlannedUntrackedDiscard {
            raw_bytes: item.raw_bytes,
            rel_path: item.rel_path,
            canonical_repo_path,
            display_label,
            ancestors,
            bound_leaf,
        }));
    }

    Ok((plan, dir_pool))
}

/// 在混合批次恢复完已跟踪文件（可能恢复 `.gitignore`）后，针对后续未跟踪项重新核对实时可见未跟踪集合（P1-04）
fn reaudit_untracked_item_against_live_view(
    canonical_worktree_root: &Path,
    item: &PlannedUntrackedDiscard,
    live_view: &DiscardAuthoritativeView,
    case_sensitive: bool,
) -> Result<(), AppError> {
    if live_view.unmerged_paths.contains(&item.raw_bytes) {
        return Err(AppError::repo_conflict(
            format!(
                "路径 '{}' 在前序恢复后进入冲突状态，已中止移入废纸篓",
                item.display_label
            ),
            None,
            None,
            None,
        ));
    }
    let is_ita = live_view.intent_to_add_paths.contains(&item.raw_bytes)
        || (!case_sensitive
            && live_view
                .intent_to_add_paths
                .iter()
                .any(|p| fold_path_case_key(p) == fold_path_case_key(&item.raw_bytes)));
    if is_ita
        || live_view.stage0_entries.contains_key(&item.raw_bytes)
        || live_view.dir_prefixes.contains(&item.raw_bytes)
    {
        return Err(AppError::stale_state(
            format!(
                "路径 '{}' 在前序恢复后已不再是纯未跟踪条目，已中止移入废纸篓",
                item.display_label
            ),
            None,
            None,
            None,
        ));
    }

    reject_case_alias_or_tracked_dir_collision(
        canonical_worktree_root,
        &item.raw_bytes,
        &item.bound_leaf,
        live_view,
        case_sensitive,
        &item.display_label,
    )?;

    if item.bound_leaf.kind == DiscardTargetKind::Directory {
        audit_untracked_directory_visibility(
            &item.raw_bytes,
            &item.bound_leaf,
            live_view,
            case_sensitive,
            &item.display_label,
        )?;
    } else {
        if live_view.is_path_ignored(&item.raw_bytes, case_sensitive) {
            return Err(AppError::stale_state(
                format!(
                    "路径 '{}' 在前序恢复（如 .gitignore 变更）后已变为被 Git 忽略文件，已拒绝移入废纸篓",
                    item.display_label
                ),
                None,
                None,
                None,
            ));
        }
        let visible_now = live_view.visible_untracked_files.contains(&item.raw_bytes)
            || (!case_sensitive
                && live_view
                    .visible_untracked_files
                    .iter()
                    .any(|p| fold_path_case_key(p) == fold_path_case_key(&item.raw_bytes)));
        if !visible_now {
            return Err(AppError::stale_state(
                format!(
                    "路径 '{}' 在前序恢复后不再位于实时可见未跟踪文件清单中，已拒绝移入废纸篓",
                    item.display_label
                ),
                None,
                None,
                None,
            ));
        }
    }
    Ok(())
}

/// 查询仓库当前生效的 `core.filemode` 配置（D0 只读；POSIX 未配置默认为 `true`，Windows 恒为 `false`，P1-R7-05）
async fn query_repo_core_filemode_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    if platform::current_platform() == platform::PlatformTarget::Windows {
        return Ok(false);
    }
    let args = [
        OsString::from("config"),
        OsString::from("--type=bool"),
        OsString::from("--get"),
        OsString::from("core.filemode"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "查询仓库 core.filemode 配置已取消",
            None,
            None,
        ));
    }
    if out.success {
        Ok(String::from_utf8_lossy(&out.stdout).trim() != "false")
    } else if out.status_code == Some(1) {
        Ok(true)
    } else {
        Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git config --get core.filemode",
        ))
    }
}

/// 包装真实 `Write` 以在写入达到配额后于底层 `Write::write` 注入真实部分写入 I/O 错误（如 `ENOSPC`/`EDQUOT`，P0-R7-03）
struct DiscardFaultInjectingWriter<'a, W: Write> {
    inner: &'a mut W,
    remaining_quota: usize,
    make_error: Option<Box<dyn FnOnce() -> std::io::Error + Send + 'static>>,
}

impl<W: Write> Write for DiscardFaultInjectingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining_quota > 0 {
            let allowed = buf.len().min(self.remaining_quota);
            let written = self.inner.write(&buf[..allowed])?;
            self.remaining_quota = self.remaining_quota.saturating_sub(written);
            return Ok(written);
        }
        if let Some(make_err) = self.make_error.take() {
            return Err(make_err());
        }
        Err(std::io::Error::new(
            ErrorKind::WriteZero,
            "injected discard publish write failure after partial write",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 流式复制整文件恢复正文至同目录临时文件并同步计算已发布字节数与 SHA-256，每 64 KiB 检查取消与会话关闭态（P0-R7-03 / P1-R7-08 / P0-09）
fn copy_discard_payload_cancellable<W: Write>(
    src: &mut fs::File,
    dst: &mut W,
    cancel: Option<&CancellationToken>,
    session_closed: &std::sync::atomic::AtomicBool,
    op_id: &str,
    disp: &str,
) -> Result<(u64, String), AppError> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut hasher = Sha256::new();
    let mut total_bytes = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                Some(op_id.to_string()),
                format!("整文件恢复 '{disp}' 写入临时文件已取消（原文件已完整保留）"),
                None,
                None,
            ));
        }
        if session_closed.load(Ordering::Acquire) {
            return Err(AppError::stale_state(
                format!("仓库会话在整文件恢复 '{disp}' 期间已关闭，已中止并完整保留原文件"),
                Some(op_id.to_string()),
                None,
                None,
            ));
        }
        match src.read(&mut buf) {
            Ok(0) => return Ok((total_bytes, hasher.finalize_hex())),
            Ok(n) => {
                dst.write_all(&buf[..n]).map_err(|err| {
                    AppError::io_error(format!(
                        "写入整文件恢复临时文件失败（可能磁盘空间或配额不足；原文件 '{disp}' 已完整保留）: {err}"
                    ))
                })?;
                hasher.update(&buf[..n]);
                total_bytes = total_bytes.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取隔离检出恢复文件 '{disp}' 失败（原文件已完整保留）: {err}"
                )));
            }
        }
    }
}

/// 流式计算已打开常规文件的完整字节长度与 `sha256:<hex>`，用于耗时准备结束后最终正文复核（P0-R7-04）
fn hash_open_regular_file_sha256_cancellable(
    file: &mut fs::File,
    cancel: Option<&CancellationToken>,
    session_closed: &std::sync::atomic::AtomicBool,
    op_id: &str,
    disp: &str,
) -> Result<(u64, String), AppError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                Some(op_id.to_string()),
                format!("整文件恢复 '{disp}' 最终正文复核已取消（原文件已完整保留）"),
                None,
                None,
            ));
        }
        if session_closed.load(Ordering::Acquire) {
            return Err(AppError::stale_state(
                format!("仓库会话在整文件恢复 '{disp}' 最终复核前已关闭，已中止并完整保留原文件"),
                Some(op_id.to_string()),
                None,
                None,
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => return Ok((total, format!("sha256:{}", hasher.finalize_hex()))),
            Ok(n) => {
                hasher.update(&buf[..n]);
                total = total.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "最终复核原文件 '{disp}' 正文失败（已拒绝替换并保留原文件）: {err}"
                )));
            }
        }
    }
}

/// 统一隔离检出并原子替换已存在的已跟踪常规文件（无论是否带有 xattr/资源分支/ACL/Windows ADS，P0-R7-02 / P0-R7-03 / P0-R7-04 / P1-R7-04 / P1-R7-05 / P1-R7-08）：
/// 1. 在 `0700` 隔离目录中通过 `git checkout-index --prefix`（禁 Split Index、禁 fsmonitor、禁外部 Hook、`GIT_NO_LAZY_FETCH=1`）生成完整恢复正文，遇到 `ENOSPC`/`EDQUOT`/smudge 失败/权限错误时绝不触碰原文件；
/// 2. 在目标同目录以 `0600`（macOS 清除继承 ACL / Windows 受限 Protected DACL）独占创建临时文件，流式写入正文、复制并核验 xattr/资源分支/ADS、按原非 Git 权限位与 Index/`core.filemode` 恢复权限、精确同步并核验 ACL（含原无 ACL 时清除继承 ACL）并 `sync_all()` 刷盘；
/// 3. 全部耗时操作完成之后、移交原子替换之前，最终复核取消令牌、会话关闭态、原文件身份、权限、xattr/ADS、ACL 以及全量流式正文长度与 SHA-256，防止耗时期间编辑器已完成的新保存被静默覆盖；
/// 4. 最终经平台安全原语原子替换原文件（Windows 走 `ReplaceFileW`，POSIX 走同目录 `renameatx_np`/`renameat2`），失败时自动清理临时文件并 100% 保留原文件。
#[allow(clippy::too_many_arguments)]
async fn restore_tracked_regular_file_isolated(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    session_closed_flag: &Arc<std::sync::atomic::AtomicBool>,
    extra_envs: &[(OsString, OsString)],
    item: &PlannedTrackedDiscard,
    tr_idx: usize,
    core_filemode: bool,
    inject_temp_file_failure: bool,
    inject_spawn_failure: bool,
    inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
    after_temp_prepared_hook: Option<Arc<dyn Fn(usize) + Send + Sync + 'static>>,
) -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
    let orig_identity = item.bound_leaf.identity.ok_or_else(|| {
        AppError::stale_state(
            format!("已跟踪文件 '{}' 缺少绑定节点身份，已中止安全恢复", item.display_label),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
    })?;
    let expected_byte_len = item.bound_leaf.byte_len.ok_or_else(|| {
        AppError::stale_state(
            format!("已跟踪文件 '{}' 缺少绑定字节长度，已中止安全恢复", item.display_label),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
    })?;
    let expected_content_sha256 = item.bound_leaf.content_sha256.clone().ok_or_else(|| {
        AppError::stale_state(
            format!("已跟踪文件 '{}' 缺少绑定内容哈希，已中止安全恢复", item.display_label),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
    })?;
    let expected_xattrs_digest = item.bound_leaf.xattrs_digest;
    let expected_acl_bytes = item.bound_leaf.acl_bytes.clone();
    let empty_xattr_sig = reader::empty_xattrs_digest();
    let requires_strict_single_link = expected_xattrs_digest.is_some_and(|d| d != empty_xattr_sig)
        || expected_acl_bytes.is_some();

    // 1. 准备 0700 私有隔离检出目录、空 Hook 目录与检出路径清单（兼容 P1-05 底层临时文件故障注入点）
    let raw_bytes_for_stdin = item.raw_bytes.clone();
    let disp_for_iso = item.display_label.clone();
    let iso_dir_res = if inject_temp_file_failure {
        Err(AppError::io_error(format!(
            "为恢复目标 '{disp_for_iso}' 创建隔离检出清单临时文件失败（测试注入底层 I/O 故障）"
        )))
    } else {
        tokio::task::spawn_blocking(move || {
            let dir = ExclusiveTempDir::new("turret-discard-iso-restore")
                .map_err(|err| AppError::io_error(format!("创建整文件安全恢复隔离目录失败: {err}")))?;
            fs::create_dir_all(dir.path().join("out"))
                .map_err(|err| AppError::io_error(format!("创建隔离检出子目录失败: {err}")))?;
            let empty_hooks = dir.path().join("empty-hooks");
            fs::create_dir_all(&empty_hooks)
                .map_err(|err| AppError::io_error(format!("创建隔离空 Hook 目录失败: {err}")))?;
            let _ = platform::set_private_dir_permissions(&empty_hooks);
            let stdin_path = dir.path().join("checkout.nul");
            let mut f = platform::create_private_file_new(&stdin_path)
                .map_err(|err| AppError::io_error(format!("创建隔离检出路径清单失败: {err}")))?;
            f.write_all(&raw_bytes_for_stdin)
                .and_then(|()| f.write_all(&[0]))
                .map_err(|err| AppError::io_error(format!("写入隔离检出路径清单失败: {err}")))?;
            Ok::<_, AppError>(dir)
        })
        .await
        .map_err(|err| AppError::internal_error(format!("准备隔离检出目录任务失败: {err}")))?
    };
    let iso_dir = iso_dir_res?;

    let out_dir = iso_dir.path().join("out");
    let empty_hooks_dir = iso_dir.path().join("empty-hooks");
    let stdin_path = iso_dir.path().join("checkout.nul");
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&stdin_path))
        .await
        .map_err(|err| AppError::internal_error(format!("打开隔离检出清单任务失败: {err}")))?
        .map_err(|err| AppError::io_error(format!("打开隔离检出清单失败: {err}")))?;

    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));
    let mut prefix_flag = OsString::from("--prefix=");
    prefix_flag.push(path_for_git_env(&out_dir));
    prefix_flag.push("/");

    let args = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.splitIndex=false"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("checkout-index"),
        prefix_flag,
        OsString::from("-z"),
        OsString::from("--stdin"),
    ];
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let d0_isolated = runner.is_d0_isolated();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    cmd.env("GIT_INDEX_FILE", path_for_git_env(&ctx.git_dir.join("index")));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    } else {
        cmd.env_remove("GIT_COMMON_DIR");
    }
    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);

    let output = if inject_spawn_failure {
        return Err(AppError::io_error(format!(
            "启动隔离 git checkout-index 恢复 '{}' 失败（测试注入进程启动故障）",
            item.display_label
        )));
    } else {
        run_command_with_stdin_file(
            &ctx.env_state,
            cmd,
            stdin_file,
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?
    };
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "整文件安全恢复已取消（原文件已完整保留）",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git checkout-index",
        ));
    }

    // 2. 在同目录以私有权限独占创建临时文件 -> 流式写入检出正文 -> 复制并核验 xattr/资源分支/ADS ->
    //    保留原非 Git 权限位并按 Index/core.filemode 处理执行位 -> 精确同步并核验 ACL（含 None 清除）-> sync_all() ->
    //    耗时准备结束后最终复核取消态、会话关闭态及原文件身份/权限/xattr/ACL/全量正文 SHA-256 -> 原子替换
    let wt_owned = ctx.worktree_root.clone();
    let rel_owned = item.rel_path.clone();
    let disp_owned = item.display_label.clone();
    let op_id_owned = ctx.operation_id.clone();
    let cancel_owned = ctx.cancel.clone();
    let session_closed_owned = Arc::clone(session_closed_flag);
    let checked_out_path = out_dir.join(&item.rel_path);
    let leaf_parent_path = wt_owned
        .join(&rel_owned)
        .parent()
        .ok_or_else(|| AppError::invalid_input("目标路径缺少父目录"))?
        .to_path_buf();
    let leaf_name = item.ancestors.leaf_name().to_os_string();
    let index_is_executable = item.mode == 0o100755;

    let published_fp = tokio::task::spawn_blocking(
        move || -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
        let out_meta = fs::symlink_metadata(&checked_out_path).map_err(|err| {
            AppError::io_error(format!(
                "读取隔离检出恢复文件 '{disp_owned}' 元数据失败（原文件已完整保留）: {err}"
            ))
        })?;
        if out_meta.file_type().is_symlink() || !out_meta.file_type().is_file() {
            return Err(AppError::invalid_input(format!(
                "隔离检出目标 '{disp_owned}' 不是常规文件，已中止替换并保留原文件"
            )));
        }

        let pinned_parent = platform::open_pinned_directory_nofollow(&leaf_parent_path).map_err(
            |err| {
                AppError::io_error(format!(
                    "整文件安全恢复 '{disp_owned}' 前钉住父目录失败（原文件已完整保留）: {err}"
                ))
            },
        )?;

        // 读取原文件当前权限、xattr/资源分支/ADS 与 ACL，供写入临时文件阶段完整保留
        let (orig_perms, orig_xattrs, orig_acl) = {
            let opened = pinned_parent
                .open_child_regular_file_nofollow_os(&leaf_name, false)
                .map_err(|err| {
                    AppError::io_error(format!(
                        "整文件安全恢复 '{disp_owned}' 前打开原文件失败（原文件已完整保留）: {err}"
                    ))
                })?;
            let Some((live_info, orig_file)) = opened else {
                return Err(AppError::stale_state(
                    format!("目标文件 '{disp_owned}' 在恢复前已消失，请刷新后重试"),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            };
            if live_info.identity != orig_identity {
                return Err(AppError::stale_state(
                    format!("目标文件 '{disp_owned}' 节点身份在恢复前已变更，已中止并保留原文件"),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            if requires_strict_single_link && live_info.nlink > 1 {
                return Err(AppError::invalid_input(format!(
                    "目标文件 '{disp_owned}' 存在多重硬链接，无法在安全保留附属属性的同时原子替换，已拒绝操作并保留原文件"
                )));
            }
            let orig_perms = orig_file
                .metadata()
                .map_err(|err| {
                    AppError::io_error(format!(
                        "读取原文件 '{disp_owned}' 权限失败（已拒绝恢复并保留原文件）: {err}"
                    ))
                })?
                .permissions();
            let orig_xattrs = platform::read_file_xattrs(&orig_file).map_err(|err| {
                AppError::io_error(format!(
                    "读取原文件 '{disp_owned}' 扩展属性、资源分支或命名数据流失败（已拒绝恢复并保留原文件）: {err}"
                ))
            })?;
            let live_xattrs_digest = reader::compute_xattrs_digest_from_list(&orig_xattrs);
            if expected_xattrs_digest != Some(live_xattrs_digest) {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{disp_owned}' 的扩展属性、资源分支或命名数据流在恢复前发生变化，已中止恢复并保留原文件"
                    ),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            let orig_acl = platform::read_file_acl(&orig_file).map_err(|err| {
                AppError::io_error(format!(
                    "读取原文件 '{disp_owned}' 文件级 ACL 失败（已拒绝恢复并保留原文件）: {err}"
                ))
            })?;
            if orig_acl != expected_acl_bytes {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{disp_owned}' 的文件级 ACL 在恢复前发生变化，已中止恢复并保留原文件"
                    ),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            (orig_perms, orig_xattrs, orig_acl)
        };

        // P1-R7-05：严格保留原文件的非 Git 权限位（如 `0600` / `0640`），仅按 Index 模式与 `core.filemode` 调整执行位，绝不因隔离检出 umask 放宽为 `0644`
        let target_perms = platform::resolve_restored_file_permissions(
            &orig_perms,
            index_is_executable,
            core_filemode,
        );

        struct RestoreTempGuard<'a> {
            pinned_parent: &'a platform::PinnedDirectoryHandle,
            tmp_name: String,
            tmp_identity: FileIdentity,
            tmp_file: Option<fs::File>,
            armed: bool,
        }
        impl Drop for RestoreTempGuard<'_> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let _ = if let Some(file) = self.tmp_file.take() {
                    self.pinned_parent.dispose_open_child_file_handle(
                        &self.tmp_name,
                        self.tmp_identity,
                        file,
                    )
                } else {
                    self.pinned_parent
                        .unlink_child_if_identity_matches(&self.tmp_name, self.tmp_identity)
                };
            }
        }

        let mut created_tmp = None;
        for _ in 0..8 {
            let cand = format!(".turret-discard-restore-{}.tmp", uuid::Uuid::new_v4().simple());
            match pinned_parent.create_child_file_exclusive_nofollow(&cand) {
                Ok((info, file)) => {
                    created_tmp = Some((cand, info.identity, file));
                    break;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "创建整文件恢复临时文件失败（原文件 '{disp_owned}' 已完整保留）: {err}"
                    )));
                }
            }
        }
        let Some((tmp_name, tmp_identity, tmp_file)) = created_tmp else {
            return Err(AppError::io_error(format!(
                "无法分配独占恢复临时文件（原文件 '{disp_owned}' 已完整保留）"
            )));
        };
        let mut tmp_guard = RestoreTempGuard {
            pinned_parent: &pinned_parent,
            tmp_name: tmp_name.clone(),
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        };

        let mut src = fs::File::open(&checked_out_path).map_err(|err| {
            AppError::io_error(format!(
                "打开隔离检出文件 '{disp_owned}' 失败（原文件已完整保留）: {err}"
            ))
        })?;
        let (published_len, published_sha) = match inject_publish_io_error {
            Some(injector) => {
                let mut fault_writer = DiscardFaultInjectingWriter {
                    inner: tmp_guard.tmp_file.as_mut().expect("tmp_file armed"),
                    remaining_quota: injector.fail_after_bytes,
                    make_error: Some(injector.make_error),
                };
                copy_discard_payload_cancellable(
                    &mut src,
                    &mut fault_writer,
                    cancel_owned.as_ref(),
                    &session_closed_owned,
                    &op_id_owned,
                    &disp_owned,
                )?
            }
            None => copy_discard_payload_cancellable(
                &mut src,
                tmp_guard.tmp_file.as_mut().expect("tmp_file armed"),
                cancel_owned.as_ref(),
                &session_closed_owned,
                &op_id_owned,
                &disp_owned,
            )?,
        };
        drop(src);

        let dst_file = tmp_guard.tmp_file.as_mut().expect("tmp_file armed");
        let published_xattrs_digest = reader::compute_xattrs_digest_from_list(&orig_xattrs);
        let published_acl_sha256 = orig_acl
            .as_deref()
            .map(crate::undo_stack::fs_safe::sha256_bytes_hex);
        let fallback_published_mode = platform::permissions_mode_fingerprint(&target_perms);
        if !orig_xattrs.is_empty() {
            platform::apply_and_verify_file_xattrs(dst_file, &orig_xattrs).map_err(|err| {
                AppError::io_error(format!(
                    "保留原文件 '{disp_owned}' 扩展属性、资源分支或命名数据流失败（已拒绝替换并保留原文件）: {err}"
                ))
            })?;
        }
        dst_file.set_permissions(target_perms).map_err(|err| {
            AppError::io_error(format!(
                "恢复目标文件 '{disp_owned}' 权限失败（原文件已完整保留）: {err}"
            ))
        })?;
        // P1-R7-04：无论原文件 ACL 为 Some 还是 None，一律精确同步并核验（原无 ACL 时显式清除共享目录继承 ACL）
        platform::apply_and_verify_file_acl(dst_file, orig_acl.as_deref()).map_err(|err| {
            AppError::io_error(format!(
                "精确同步原文件 '{disp_owned}' 文件级 ACL 失败（已拒绝替换并保留原文件）: {err}"
            ))
        })?;
        dst_file.sync_all().map_err(|err| {
            AppError::io_error(format!(
                "刷盘恢复临时文件失败（原文件 '{disp_owned}' 已完整保留）: {err}"
            ))
        })?;
        let published_permissions_mode = dst_file
            .metadata()
            .map(|m| platform::permissions_mode_fingerprint(&m.permissions()))
            .unwrap_or(fallback_published_mode);

        // 可控测试屏障：位于隔离检出、大文件复制、元数据/ACL 写回与刷盘完成后、最终复核紧邻之前（P0-R7-04 / P1-R7-08）
        if let Some(ref hook) = after_temp_prepared_hook {
            hook(tr_idx);
        }

        // P1-R7-08：耗时准备与刷盘完成后、原子替换移交前，重新确认取消令牌与仓库会话关闭状态
        if cancel_owned
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                Some(op_id_owned),
                format!("整文件恢复 '{disp_owned}' 在原子替换前已取消（原文件已完整保留）"),
                None,
                None,
            ));
        }
        if session_closed_owned.load(Ordering::Acquire) {
            return Err(AppError::stale_state(
                format!("仓库会话在整文件恢复 '{disp_owned}' 原子替换前已关闭，已中止并保留原文件"),
                Some(op_id_owned),
                None,
                None,
            ));
        }

        // P0-R7-04：耗时准备（检出/smudge/大文件复制/元数据写回/刷盘）完成后、原子替换前，
        // 最终复核原文件节点身份、权限、xattr/资源分支/ADS、ACL 以及全量流式正文长度与 SHA-256，
        // 防止准备期间编辑器以原 inode 完成的正常保存被静默覆盖！
        {
            let opened = pinned_parent
                .open_child_regular_file_nofollow_os(&leaf_name, false)
                .map_err(|err| {
                    AppError::io_error(format!(
                        "原子替换前最终复核原文件 '{disp_owned}' 失败（原文件已完整保留）: {err}"
                    ))
                })?;
            let Some((live_info, mut live_file)) = opened else {
                return Err(AppError::stale_state(
                    format!("目标文件 '{disp_owned}' 在原子替换前已消失，请刷新后重试"),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            };
            if live_info.identity != orig_identity {
                return Err(AppError::stale_state(
                    format!("目标文件 '{disp_owned}' 节点身份在耗时恢复准备期间发生变更，已中止并保留原文件"),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            if requires_strict_single_link && live_info.nlink > 1 {
                return Err(AppError::invalid_input(format!(
                    "目标文件 '{disp_owned}' 在恢复准备期间变为多重硬链接，已中止并保留原文件"
                )));
            }
            let live_perms = live_file
                .metadata()
                .map_err(|err| {
                    AppError::io_error(format!(
                        "最终复核原文件 '{disp_owned}' 权限失败（已拒绝替换并保留原文件）: {err}"
                    ))
                })?
                .permissions();
            if live_perms != orig_perms {
                return Err(AppError::stale_state(
                    format!("目标文件 '{disp_owned}' 权限在恢复准备期间发生变化，已中止并保留原文件"),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            let live_xattrs = platform::read_file_xattrs(&live_file).map_err(|err| {
                AppError::io_error(format!(
                    "最终复核原文件 '{disp_owned}' 扩展属性、资源分支或命名数据流失败（已拒绝替换并保留原文件）: {err}"
                ))
            })?;
            if reader::compute_xattrs_digest_from_list(&live_xattrs)
                != expected_xattrs_digest.unwrap_or(empty_xattr_sig)
            {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{disp_owned}' 的扩展属性、资源分支或命名数据流在恢复准备期间发生变化，已中止并保留原文件"
                    ),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            let live_acl = platform::read_file_acl(&live_file).map_err(|err| {
                AppError::io_error(format!(
                    "最终复核原文件 '{disp_owned}' 文件级 ACL 失败（已拒绝替换并保留原文件）: {err}"
                ))
            })?;
            if live_acl != expected_acl_bytes {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{disp_owned}' 的文件级 ACL 在恢复准备期间发生变化，已中止并保留原文件"
                    ),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
            let (live_len, live_sha) = hash_open_regular_file_sha256_cancellable(
                &mut live_file,
                cancel_owned.as_ref(),
                &session_closed_owned,
                &op_id_owned,
                &disp_owned,
            )?;
            if live_len != expected_byte_len || !live_sha.eq_ignore_ascii_case(&expected_content_sha256)
            {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{disp_owned}' 在耗时恢复准备期间被外部编辑保存（同 inode 正文已变化），为防止覆盖最新保存内容已中止恢复并完整保留原文件"
                    ),
                    Some(op_id_owned.clone()),
                    None,
                    None,
                ));
            }
        }

        // 最终正文哈希复核之后、临时文件所有权移交之前再次复核取消态与会话关闭态（P1-R7-08）
        if cancel_owned
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                Some(op_id_owned),
                format!("整文件恢复 '{disp_owned}' 在原子替换移交前已取消（原文件已完整保留）"),
                None,
                None,
            ));
        }
        if session_closed_owned.load(Ordering::Acquire) {
            return Err(AppError::stale_state(
                format!("仓库会话在整文件恢复 '{disp_owned}' 原子替换移交前已关闭，已中止并保留原文件"),
                Some(op_id_owned),
                None,
                None,
            ));
        }

        tmp_guard.armed = false;
        let owned_tmp = tmp_guard.tmp_file.take().expect("tmp_file present");
        pinned_parent
            .replace_existing_child_with_verified_temp_nofollow(
                &tmp_name,
                tmp_identity,
                owned_tmp,
                &leaf_name,
                orig_identity,
            )
            .map_err(|err| {
                let msg = err.to_string();
                if err.kind() == ErrorKind::AlreadyExists {
                    AppError::stale_state(
                        format!(
                            "目标文件 '{disp_owned}' 在原子替换前发生并发变更，已中止恢复并保留原文件: {msg}"
                        ),
                        Some(op_id_owned),
                        None,
                        None,
                    )
                } else {
                    AppError::io_error(format!(
                        "原子替换恢复目标文件 '{disp_owned}' 失败: {msg}"
                    ))
                }
            })?;

        drop(iso_dir);
        Ok(
            crate::undo_stack::types::CapturedWorktreeEntryFingerprint::RegularFile {
                byte_len: published_len,
                content_sha256: published_sha,
                permissions_mode: published_permissions_mode,
                xattrs_digest: published_xattrs_digest,
                acl_sha256: published_acl_sha256,
            },
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待整文件安全恢复任务失败: {err}")))??;

    Ok(published_fp)
}

/// 隔离检出并以无覆盖原子新建方式恢复“写前已删除的已跟踪常规文件”（R3-04）：
/// 1. 在 `0700` 隔离目录中通过 `git checkout-index --prefix` 生成完整恢复正文；
/// 2. 逐级安全验证并按需创建缺失的父目录（绝不跨过符号链接或重解析点），在目标父目录独占新建临时文件、
///    流式写入正文并确定性计算 `(byte_len, content_sha256)`、应用权限与清理继承 ACL 并 `sync_all()`；
/// 3. 紧邻发布前复核取消态与会话关闭态，经 `publish_new_child_from_verified_temp_no_replace_nofollow`
///    执行无覆盖原子新建发布——若准备期间用户/编辑器重新保存了同名文件，立即返回 `StaleState` 保护新保存；
/// 4. 发布成功后直接返回发布前确定计算好的精确指纹，彻底消除事后重读磁盘当作正常写后状态的窗口（R3-04）。
#[allow(clippy::too_many_arguments)]
async fn restore_missing_tracked_regular_file_isolated(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    session_closed_flag: &Arc<std::sync::atomic::AtomicBool>,
    extra_envs: &[(OsString, OsString)],
    item: &PlannedTrackedDiscard,
    tr_idx: usize,
    inject_temp_file_failure: bool,
    inject_spawn_failure: bool,
    inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
    after_temp_prepared_hook: Option<Arc<dyn Fn(usize) + Send + Sync + 'static>>,
) -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
    let raw_bytes_for_stdin = item.raw_bytes.clone();
    let disp_for_iso = item.display_label.clone();
    let iso_dir_res = if inject_temp_file_failure {
        Err(AppError::io_error(format!(
            "为恢复缺失目标 '{disp_for_iso}' 创建隔离检出清单临时文件失败（测试注入底层 I/O 故障）"
        )))
    } else {
        tokio::task::spawn_blocking(move || {
            let dir = ExclusiveTempDir::new("turret-discard-iso-missing")
                .map_err(|err| AppError::io_error(format!("创建缺失文件安全恢复隔离目录失败: {err}")))?;
            fs::create_dir_all(dir.path().join("out"))
                .map_err(|err| AppError::io_error(format!("创建隔离检出子目录失败: {err}")))?;
            let empty_hooks = dir.path().join("empty-hooks");
            fs::create_dir_all(&empty_hooks)
                .map_err(|err| AppError::io_error(format!("创建隔离空 Hook 目录失败: {err}")))?;
            let _ = platform::set_private_dir_permissions(&empty_hooks);
            let stdin_path = dir.path().join("checkout.nul");
            let mut f = platform::create_private_file_new(&stdin_path)
                .map_err(|err| AppError::io_error(format!("创建隔离检出路径清单失败: {err}")))?;
            f.write_all(&raw_bytes_for_stdin)
                .and_then(|()| f.write_all(&[0]))
                .map_err(|err| AppError::io_error(format!("写入隔离检出路径清单失败: {err}")))?;
            Ok::<_, AppError>(dir)
        })
        .await
        .map_err(|err| AppError::internal_error(format!("准备缺失文件隔离检出目录任务失败: {err}")))?
    };
    let iso_dir = iso_dir_res?;

    let out_dir = iso_dir.path().join("out");
    let empty_hooks_dir = iso_dir.path().join("empty-hooks");
    let stdin_path = iso_dir.path().join("checkout.nul");
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&stdin_path))
        .await
        .map_err(|err| AppError::internal_error(format!("打开隔离检出清单任务失败: {err}")))?
        .map_err(|err| AppError::io_error(format!("打开隔离检出清单失败: {err}")))?;

    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));
    let mut prefix_flag = OsString::from("--prefix=");
    prefix_flag.push(path_for_git_env(&out_dir));
    prefix_flag.push("/");

    let args = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.splitIndex=false"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("checkout-index"),
        prefix_flag,
        OsString::from("-z"),
        OsString::from("--stdin"),
    ];
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let d0_isolated = runner.is_d0_isolated();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    cmd.env("GIT_INDEX_FILE", path_for_git_env(&ctx.git_dir.join("index")));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    } else {
        cmd.env_remove("GIT_COMMON_DIR");
    }
    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);

    let output = if inject_spawn_failure {
        return Err(AppError::io_error(format!(
            "启动隔离 git checkout-index 恢复缺失文件 '{}' 失败（测试注入进程启动故障）",
            item.display_label
        )));
    } else {
        run_command_with_stdin_file(
            &ctx.env_state,
            cmd,
            stdin_file,
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?
    };
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "缺失跟踪文件安全恢复已取消",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git checkout-index",
        ));
    }

    let wt_owned = ctx.worktree_root.clone();
    let raw_owned = item.raw_bytes.clone();
    let disp_owned = item.display_label.clone();
    let op_id_owned = ctx.operation_id.clone();
    let cancel_owned = ctx.cancel.clone();
    let session_closed_owned = Arc::clone(session_closed_flag);
    let checked_out_path = out_dir.join(&item.rel_path);

    let published_fp = tokio::task::spawn_blocking(
        move || -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
            let out_meta = fs::symlink_metadata(&checked_out_path).map_err(|err| {
                AppError::io_error(format!(
                    "读取隔离检出缺失恢复文件 '{disp_owned}' 元数据失败: {err}"
                ))
            })?;
            if out_meta.file_type().is_symlink() || !out_meta.file_type().is_file() {
                return Err(AppError::invalid_input(format!(
                    "隔离检出缺失目标 '{disp_owned}' 不是常规文件，已中止恢复"
                )));
            }
            let target_perms = out_meta.permissions();

            let (pinned_parent, leaf_name, full_path) =
                crate::undo_stack::fs_safe::ensure_safe_parent_pinned_for_write(
                    &wt_owned,
                    &raw_owned,
                    &disp_owned,
                )?;
            if fs::symlink_metadata(&full_path).is_ok() {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{disp_owned}' 在准备恢复期间已被外部重新创建，为保护新保存内容已中止恢复"
                    ),
                    Some(op_id_owned),
                    None,
                    None,
                ));
            }

            struct MissingRestoreTempGuard<'a> {
                pinned_parent: &'a platform::PinnedDirectoryHandle,
                tmp_name: String,
                tmp_identity: FileIdentity,
                tmp_file: Option<fs::File>,
                armed: bool,
            }
            impl Drop for MissingRestoreTempGuard<'_> {
                fn drop(&mut self) {
                    if !self.armed {
                        return;
                    }
                    let _ = if let Some(file) = self.tmp_file.take() {
                        self.pinned_parent.dispose_open_child_file_handle(
                            &self.tmp_name,
                            self.tmp_identity,
                            file,
                        )
                    } else {
                        self.pinned_parent
                            .unlink_child_if_identity_matches(&self.tmp_name, self.tmp_identity)
                    };
                }
            }

            let mut created_tmp = None;
            for _ in 0..8 {
                let cand = format!(
                    ".turret-discard-missing-{}.tmp",
                    uuid::Uuid::new_v4().simple()
                );
                match pinned_parent.create_child_file_exclusive_nofollow(&cand) {
                    Ok((info, file)) => {
                        created_tmp = Some((cand, info.identity, file));
                        break;
                    }
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                    Err(err) => {
                        return Err(AppError::io_error(format!(
                            "创建缺失文件恢复临时文件失败（'{disp_owned}'）: {err}"
                        )));
                    }
                }
            }
            let Some((tmp_name, tmp_identity, tmp_file)) = created_tmp else {
                return Err(AppError::io_error(format!(
                    "无法分配独占缺失文件恢复临时文件（'{disp_owned}'）"
                )));
            };
            let mut tmp_guard = MissingRestoreTempGuard {
                pinned_parent: &pinned_parent,
                tmp_name: tmp_name.clone(),
                tmp_identity,
                tmp_file: Some(tmp_file),
                armed: true,
            };

            let mut src = fs::File::open(&checked_out_path).map_err(|err| {
                AppError::io_error(format!("打开隔离检出恢复文件 '{disp_owned}' 失败: {err}"))
            })?;
            let (published_len, published_sha) = match inject_publish_io_error {
                Some(injector) => {
                    let mut fault_writer = DiscardFaultInjectingWriter {
                        inner: tmp_guard.tmp_file.as_mut().expect("tmp_file armed"),
                        remaining_quota: injector.fail_after_bytes,
                        make_error: Some(injector.make_error),
                    };
                    copy_discard_payload_cancellable(
                        &mut src,
                        &mut fault_writer,
                        cancel_owned.as_ref(),
                        &session_closed_owned,
                        &op_id_owned,
                        &disp_owned,
                    )?
                }
                None => copy_discard_payload_cancellable(
                    &mut src,
                    tmp_guard.tmp_file.as_mut().expect("tmp_file armed"),
                    cancel_owned.as_ref(),
                    &session_closed_owned,
                    &op_id_owned,
                    &disp_owned,
                )?,
            };
            drop(src);

            let dst_file = tmp_guard.tmp_file.as_mut().expect("tmp_file armed");
            let fallback_mode = platform::permissions_mode_fingerprint(&target_perms);
            dst_file.set_permissions(target_perms).map_err(|err| {
                AppError::io_error(format!("设置恢复文件 '{disp_owned}' 权限失败: {err}"))
            })?;
            platform::apply_and_verify_file_acl(dst_file, None).map_err(|err| {
                AppError::io_error(format!("同步恢复文件 '{disp_owned}' ACL 失败: {err}"))
            })?;
            dst_file.sync_all().map_err(|err| {
                AppError::io_error(format!("刷盘恢复临时文件 '{disp_owned}' 失败: {err}"))
            })?;

            // 从准备就绪且刷盘完成的同一临时文件句柄确定性读取即将发布的精确指纹（零事后读盘窗口，R3-04）
            let published_permissions_mode = dst_file
                .metadata()
                .map(|m| platform::permissions_mode_fingerprint(&m.permissions()))
                .unwrap_or(fallback_mode);
            let published_xattrs = platform::read_file_xattrs(dst_file).map_err(|err| {
                AppError::io_error(format!("读取即将发布文件 '{disp_owned}' 扩展属性失败: {err}"))
            })?;
            let published_xattrs_digest = reader::compute_xattrs_digest_from_list(&published_xattrs);
            let published_acl = platform::read_file_acl(dst_file).map_err(|err| {
                AppError::io_error(format!("读取即将发布文件 '{disp_owned}' ACL 失败: {err}"))
            })?;
            let published_acl_sha256 = published_acl
                .as_deref()
                .map(crate::undo_stack::fs_safe::sha256_bytes_hex);

            if let Some(ref hook) = after_temp_prepared_hook {
                hook(tr_idx);
            }

            if cancel_owned
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(AppError::cancelled(
                    Some(op_id_owned),
                    format!("缺失跟踪文件 '{disp_owned}' 在无覆盖发布前已取消"),
                    None,
                    None,
                ));
            }
            if session_closed_owned.load(Ordering::Acquire) {
                return Err(AppError::stale_state(
                    format!("仓库会话在缺失文件 '{disp_owned}' 发布前已关闭，已中止恢复"),
                    Some(op_id_owned),
                    None,
                    None,
                ));
            }

            // 以 OS 原生无覆盖原子新建原语发布：若准备期间用户重新保存了同名文件，直接返回 AlreadyExists -> StaleState，绝不覆盖！
            tmp_guard.armed = false;
            let owned_tmp = tmp_guard.tmp_file.take().expect("tmp_file armed");
            pinned_parent
                .publish_new_child_from_verified_temp_no_replace_nofollow(
                    &tmp_name,
                    tmp_identity,
                    owned_tmp,
                    &leaf_name,
                )
                .map_err(|err| {
                    if err.kind() == ErrorKind::AlreadyExists {
                        AppError::stale_state(
                            format!(
                                "目标文件 '{disp_owned}' 在原子发布前已被外部新建保存，已中止覆盖并完整保留用户新文件"
                            ),
                            Some(op_id_owned),
                            None,
                            None,
                        )
                    } else {
                        AppError::io_error(format!(
                            "无覆盖原子发布缺失恢复文件 '{disp_owned}' 失败: {err}"
                        ))
                    }
                })?;

            drop(iso_dir);
            Ok(
                crate::undo_stack::types::CapturedWorktreeEntryFingerprint::RegularFile {
                    byte_len: published_len,
                    content_sha256: published_sha,
                    permissions_mode: published_permissions_mode,
                    xattrs_digest: published_xattrs_digest,
                    acl_sha256: published_acl_sha256,
                },
            )
        },
    )
    .await
    .map_err(|err| AppError::internal_error(format!("等待缺失文件安全恢复任务失败: {err}")))??;

    Ok(published_fp)
}

/// 组装部分失败、中途取消或结果不确定时的未处理路径列表
fn collect_pending_items(
    failed_or_cancelled_path: &str,
    primary_reason: &str,
    primary_trashed_path: Option<String>,
    remaining_paths: &[String],
    secondary_reason: &str,
) -> Vec<DiscardPendingItem> {
    let mut pending = Vec::with_capacity(1 + remaining_paths.len());
    pending.push(DiscardPendingItem {
        repo_path: failed_or_cancelled_path.to_string(),
        reason: primary_reason.to_string(),
        trashed_path: primary_trashed_path,
    });
    for p in remaining_paths {
        pending.push(DiscardPendingItem {
            repo_path: p.clone(),
            reason: secondary_reason.to_string(),
            trashed_path: None,
        });
    }
    pending
}

/// 统一把局部阶段错误转为直接返回 `Err`（尚无成功项）或保留此前成功回执与恢复位置的部分失败响应（P1-05）
fn fail_or_partial_summary(
    completed_results: Vec<DiscardFileResult>,
    current_path: &str,
    remaining_after: &[String],
    err: AppError,
    is_cancel: bool,
) -> Result<DiscardExecutionSummary, AppError> {
    if completed_results.is_empty() {
        return Err(err);
    }
    let reason = if is_cancel { "Cancelled" } else { "Failed" };
    let sec_reason = if is_cancel {
        "Cancelled"
    } else {
        "SkippedAfterFailure"
    };
    Ok(DiscardExecutionSummary {
        results: completed_results,
        pending_paths: collect_pending_items(current_path, reason, None, remaining_after, sec_reason),
        partial_failure: true,
        cancelled: is_cancel,
        error_message: Some(sanitize_diagnostic(&err.message)),
        refresh_failed: false,
        refresh_error: None,
        undo_outcome: Some(Err(
            "批量丢弃文件更改未全部完成，已跳过撤销记录并清理过期撤销栈顶".to_string(),
        )),
    })
}

/// 在独立入口下解析默认废纸篓目标（P0-07 / P1-N01）：
/// - 首先检查进程级隔离运行时（初始化失败 fail-closed 拒绝）；
/// - 显式隔离 `RepoHandle` 直接继承构造期单次冻结的 `IsolatedTrashPolicy`（包含 `FreezeFailed` 持久错误），绝不重新按原始路径解析；
/// - 正式桌面启动（`NotExplicitlyIsolated`）在进程隔离启用时走进程隔离目录，否则走 `TrashTarget::System`。
pub(super) fn resolve_default_trash_target(handle: &RepoHandle) -> Result<TrashTarget, AppError> {
    let process_iso = crate::get_initialized_isolated_runtime()?;
    match handle.isolated_trash_policy() {
        IsolatedTrashPolicy::FreezeFailed(err) => Err(err),
        IsolatedTrashPolicy::IsolatedDir(trash_dir) => {
            let ready = crate::desktop::ensure_isolated_trash_dir_ready(&trash_dir)?;
            Ok(TrashTarget::IsolatedDir(ready))
        }
        IsolatedTrashPolicy::NotExplicitlyIsolated => {
            if let Some(iso) = process_iso {
                let ready = crate::desktop::ensure_isolated_trash_dir_ready(&iso.trash_dir)?;
                return Ok(TrashTarget::IsolatedDir(ready));
            }
            if handle.env_state().is_d0_isolated() {
                return Err(AppError::invalid_input(
                    "当前仓库句柄处于 D0 隔离模式但未绑定可信隔离废纸篓目录，已按 fail-closed 拒绝回落真实系统废纸篓",
                ));
            }
            Ok(TrashTarget::System)
        }
    }
}

/// 在所有公开 Discard 入口（含显式传入 `TrashTarget::System`）统一复核隔离态与冻结失败错误（P0-07 / P0-R7-06，fail-closed）
fn ensure_trash_target_allowed_for_handle(
    handle: &RepoHandle,
    trash_target: &TrashTarget,
) -> Result<(), AppError> {
    let process_iso = crate::get_initialized_isolated_runtime()?;
    match handle.isolated_trash_policy() {
        IsolatedTrashPolicy::FreezeFailed(err) => return Err(err),
        IsolatedTrashPolicy::IsolatedDir(_) => {
            if matches!(trash_target, TrashTarget::System) {
                return Err(AppError::invalid_input(
                    "当前仓库句柄处于显式隔离模式，已按 fail-closed 禁止将文件移入真实系统废纸篓",
                ));
            }
        }
        IsolatedTrashPolicy::NotExplicitlyIsolated => {}
    }
    if (process_iso.is_some() || handle.env_state().is_d0_isolated())
        && matches!(trash_target, TrashTarget::System)
    {
        return Err(AppError::invalid_input(
            "当前进程或仓库实例处于 D0 隔离运行模式，已按 fail-closed 禁止将文件移入真实系统废纸篓",
        ));
    }
    Ok(())
}

/// 在单仓串行写队列内执行文件级 Discard（生产默认入口；隔离态与显式隔离句柄自动路由至隔离废纸篓）
pub async fn discard_files(
    handle: &RepoHandle,
    request: DiscardFilesRequest,
    cancel: Option<&CancellationToken>,
) -> Result<DiscardFilesResponse, AppError> {
    let target = resolve_default_trash_target(handle)?;
    let session_token = handle.session_token();
    discard_files_for_session_with_trash_target(handle, &session_token, request, target, cancel)
        .await
}

/// 在单仓串行写队列内执行文件级 Discard，并显式注入废纸篓目标（供隔离单测与 `AppState` 显式注入，绝不污染真实废纸篓）
pub async fn discard_files_with_trash_target(
    handle: &RepoHandle,
    request: DiscardFilesRequest,
    trash_target: TrashTarget,
    cancel: Option<&CancellationToken>,
) -> Result<DiscardFilesResponse, AppError> {
    let session_token = handle.session_token();
    discard_files_for_session_with_trash_target(
        handle,
        &session_token,
        request,
        trash_target,
        cancel,
    )
    .await
}

/// 在已捕获的不可变仓库会话令牌与显式废纸篓目标约束下执行文件级 Discard（P0-07 / P1-09）
pub async fn discard_files_for_session_with_trash_target(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: DiscardFilesRequest,
    trash_target: TrashTarget,
    cancel: Option<&CancellationToken>,
) -> Result<DiscardFilesResponse, AppError> {
    discard_files_internal(
        handle,
        session_token,
        request,
        trash_target,
        cancel,
        DiscardTestHooks::default(),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn discard_files_with_hooks(
    handle: &RepoHandle,
    request: DiscardFilesRequest,
    trash_target: TrashTarget,
    cancel: Option<&CancellationToken>,
    hooks: DiscardTestHooks,
) -> Result<DiscardFilesResponse, AppError> {
    let session_token = handle.session_token();
    discard_files_internal(handle, &session_token, request, trash_target, cancel, hooks).await
}

async fn discard_files_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: DiscardFilesRequest,
    trash_target: TrashTarget,
    cancel: Option<&CancellationToken>,
    mut hooks: DiscardTestHooks,
) -> Result<DiscardFilesResponse, AppError> {
    // P0-07：所有公开回收入口先统一校验隔离冻结错误与系统废纸篓禁令（fail-closed）
    ensure_trash_target_allowed_for_handle(handle, &trash_target)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_discard_files_request(&request)?;

    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{}'（代次 {}）已关闭，已拒绝执行文件 Discard",
                request.repo_id,
                session_token.session_generation()
            ),
            Some(request.operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    let validated_paths =
        validate_write_repo_paths_async(handle.worktree_root(), &request.paths).await?;

    let mut expected_map: HashMap<Vec<u8>, DiscardExpectedTarget> =
        HashMap::with_capacity(request.expected_targets.len());
    for target in request.expected_targets {
        let dec = reader::decode_repo_path_bytes(&target.repo_path)?;
        expected_map.insert(dec, target);
    }

    let write_req = WriteOpRequest::new(request.operation_id).with_expected_versions(
        Some(request.expected_state_version),
        Some(request.expected_index_version),
    );
    let extra_envs = handle.git_env_overrides();
    let handle_for_closure = handle;
    let handle_for_post = handle;
    let session_closed_flag = session_token.closed_flag();

    let outcome = handle
        .execute_write_for_session_with_post_publish(
            write_req,
            session_token,
            cancel,
            move |ctx| async move {
                check_cancelled(
                    ctx.cancel.as_ref(),
                    &ctx.operation_id,
                    "文件 Discard 操作已取消",
                )?;
                if session_token.is_closed()
                    || !handle_for_closure.is_session_token_current(session_token)
                {
                    return Err(AppError::stale_state(
                        "仓库会话已关闭，已中止文件 Discard",
                        Some(ctx.operation_id.clone()),
                        Some(ctx.base_state_version),
                        Some(ctx.base_index_version),
                    ));
                }
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                verify_write_context_identity_async(&ctx).await?;

                let runner = ProcessRunner::new(ctx.env_state.clone())
                    .with_extra_envs(ctx.git_env_overrides.clone());
                let initial_head = probe_head_signature_readonly(&runner, &ctx, &extra_envs).await?;
                let view = read_discard_authoritative_view(&runner, &ctx, &extra_envs).await?;
                // P1-R3-02：按 Index 语义内容摘要比对（忽略 git restore --worktree 引起的 stat 缓存字节刷新）
                let initial_index_semantic_digest = view.index_semantic_digest.clone();

                let mut base_snapshot = handle_for_closure.latest_snapshot();
                base_snapshot.state_version = ctx.base_state_version;
                base_snapshot.index_version = ctx.base_index_version;
                let (pub_state_ver, pub_index_ver, published_targets, prepared_targets) =
                    handle_for_closure.latest_discard_worktree_targets();
                if pub_state_ver != ctx.base_state_version
                    || pub_index_ver != ctx.base_index_version
                {
                    return Err(AppError::stale_state(
                        "当前已发布快照基线版本与写队列基线版本不一致，缺少可信确认依据，已拒绝 Discard，请刷新后重试",
                        Some(ctx.operation_id.clone()),
                        Some(pub_state_ver),
                        Some(pub_index_ver),
                    ));
                }

                let wt_for_classify = ctx.worktree_root.clone();
                let cancel_for_classify = ctx.cancel.clone();
                let expected_session_generation = session_token.session_generation();
                let (classified, mut dir_pool) = tokio::task::spawn_blocking(move || {
                    classify_and_bind_discard_items_sync(
                        &wt_for_classify,
                        validated_paths,
                        &expected_map,
                        &base_snapshot,
                        &published_targets,
                        &prepared_targets,
                        expected_session_generation,
                        &view,
                        cancel_for_classify.as_ref(),
                    )
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!("分类与绑定 Discard 目标路径失败: {err}"))
                })??;

                // P0-02：逐项确认已跟踪条目的 Index blob 真实可恢复，绝不执行不可恢复覆盖
                for item in &classified {
                    if let ClassifiedDiscardItem::Tracked(t) = item {
                        verify_index_blob_recoverable(
                            &runner,
                            &ctx,
                            &extra_envs,
                            &t.blob_oid,
                            &t.display_label,
                        )
                        .await?;
                    }
                }

                let mut tracked_items: Vec<PlannedTrackedDiscard> = Vec::new();
                let mut untracked_items: Vec<PlannedUntrackedDiscard> = Vec::new();
                let mut ordered_keys: Vec<String> = Vec::with_capacity(classified.len());
                for item in classified {
                    match item {
                        ClassifiedDiscardItem::Tracked(t) => {
                            ordered_keys.push(t.canonical_repo_path.clone());
                            tracked_items.push(t);
                        }
                        ClassifiedDiscardItem::Untracked(u) => {
                            ordered_keys.push(u.canonical_repo_path.clone());
                            untracked_items.push(u);
                        }
                    }
                }

                let case_sensitive = platform::is_dir_case_sensitive(&ctx.worktree_root);
                // d04 撤销支持：写前捕获待 Discard 路径的精确内容、权限与存在状态（受内存上限保护）
                let mut undo_capture_inputs = Vec::with_capacity(ordered_keys.len());
                for t in &tracked_items {
                    undo_capture_inputs.push(crate::undo_stack::capture::WorktreeFileCaptureInput {
                        repo_path: t.canonical_repo_path.clone(),
                        raw_path_bytes: t.raw_bytes.clone(),
                        display_path: t.display_label.clone(),
                        is_tracked: true,
                    });
                }
                for u in &untracked_items {
                    undo_capture_inputs.push(crate::undo_stack::capture::WorktreeFileCaptureInput {
                        repo_path: u.canonical_repo_path.clone(),
                        raw_path_bytes: u.raw_bytes.clone(),
                        display_path: u.display_label.clone(),
                        is_tracked: false,
                    });
                }
                let undo_pre = crate::undo_stack::capture_file_discard_pre_state(
                    handle_for_closure,
                    &ctx,
                    undo_capture_inputs,
                    ctx.cancel.as_ref(),
                )
                .await?;
                let mut completed_results: Vec<DiscardFileResult> =
                    Vec::with_capacity(ordered_keys.len());
                // P0-09：逐项在实际发布或移入废纸篓瞬间立即登记零窗口预期写后指纹，绝不等待整批结束后统一回扫
                let mut per_item_post_fps: HashMap<
                    String,
                    crate::undo_stack::types::CapturedWorktreeEntryFingerprint,
                > = HashMap::with_capacity(ordered_keys.len());
                // R2-08：若任一已完成项未能即时采集到可信写后指纹，绝不静默忽略或事后延迟重读磁盘，改为明确跳过撤销记录
                let mut post_fp_capture_error: Option<String> = None;
                // P1-R4-01 / P1-R5-02 / P1-R6-09：记录本批次已跟踪恢复成功创建的祖先目录及其“父目录物理身份 -> 子目录物理身份”，
                // 同时支持大小写不敏感卷（`Dir`/`dir`）与 APFS Unicode NFC/NFD 等价目录（`café`/`cafe\u0301`）
                let mut batch_created_ancestors = BatchCreatedAncestors::default();
                let tracked_paths_all: Vec<String> = tracked_items
                    .iter()
                    .map(|x| x.canonical_repo_path.clone())
                    .collect();
                // P2-R7-02：惰性构造剩余路径列表，仅在真实发生失败或取消时才分配，消除全成功路径 O(N²) 克隆开销
                let build_remaining_after_tracked =
                    |tr_idx: usize, untracked: &[PlannedUntrackedDiscard]| -> Vec<String> {
                        let tail = &tracked_paths_all[tr_idx + 1..];
                        let mut rem = Vec::with_capacity(tail.len() + untracked.len());
                        rem.extend(tail.iter().cloned());
                        rem.extend(untracked.iter().map(|u| u.canonical_repo_path.clone()));
                        rem
                    };
                // P1-R7-05：整批已跟踪常规文件恢复前查询一次 `core.filemode` 配置（POSIX 遵循实际配置，Windows 恒为 false）
                let repo_core_filemode = if tracked_items.iter().any(|t| {
                    t.bound_leaf.kind == DiscardTargetKind::RegularFile
                        && matches!(t.mode, 0o100644 | 0o100755)
                }) {
                    query_repo_core_filemode_readonly(&runner, &ctx, &extra_envs).await?
                } else {
                    false
                };

                // 1. 已跟踪文件：逐项恢复并在每次恢复启动前完整复核 Index 指纹、HEAD、mode、OID、ITA、祖先链（含本批次已创建目录重绑定）与叶节点（P0-02 / P0-N02 / P1-05 / P1-R4-01 / P0-R7-03）
                for (tr_idx, t) in tracked_items.iter_mut().enumerate() {
                    if tr_idx == 0 {
                        if let Some(hook) = hooks.before_restore_spawn.take() {
                            if let Err(err) = tokio::task::spawn_blocking(hook).await {
                                let remaining_after =
                                    build_remaining_after_tracked(tr_idx, &untracked_items);
                                return fail_or_partial_summary(
                                    completed_results,
                                    &t.canonical_repo_path,
                                    &remaining_after,
                                    AppError::internal_error(format!(
                                        "执行 Discard 恢复前测试钩子失败: {err}"
                                    )),
                                    false,
                                );
                            }
                        }
                    }
                    if let Some(ref mut hook) = hooks.before_restore_item {
                        hook(tr_idx);
                    }

                    let pre_restore_result: Result<(), (AppError, bool)> = async {
                        if ctx
                            .cancel
                            .as_ref()
                            .is_some_and(CancellationToken::is_cancelled)
                        {
                            return Err((
                                AppError::cancelled(
                                    Some(ctx.operation_id.clone()),
                                    "文件 Discard 恢复操作已取消",
                                    None,
                                    None,
                                ),
                                true,
                            ));
                        }
                        if session_token.is_closed()
                            || !handle_for_closure.is_session_token_current(session_token)
                        {
                            return Err((
                                AppError::stale_state(
                                    "仓库会话在恢复前已关闭，已中止文件 Discard",
                                    Some(ctx.operation_id.clone()),
                                    Some(ctx.base_state_version),
                                    Some(ctx.base_index_version),
                                ),
                                false,
                            ));
                        }
                        verify_write_context_identity_async(&ctx)
                            .await
                            .map_err(|e| (e, false))?;
                        ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)
                            .map_err(|e| (e, false))?;

                        // 核对实时 HEAD 未在恢复前发生外部变更
                        let live_head = probe_head_signature_readonly(&runner, &ctx, &extra_envs)
                            .await
                            .map_err(|e| {
                                let is_cancel = e.code == crate::ipc::AppErrorCode::Cancelled;
                                (e, is_cancel)
                            })?;
                        if live_head != initial_head {
                            return Err((
                                AppError::stale_state(
                                    format!(
                                        "恢复 '{}' 前检测到仓库 HEAD 发生外部变更，已中止 Discard，请刷新后重试",
                                        t.display_label
                                    ),
                                    Some(ctx.operation_id.clone()),
                                    Some(ctx.base_state_version),
                                    Some(ctx.base_index_version),
                                ),
                                false,
                            ));
                        }

                        // P0-02 / P1-R3-02：重读权威 Index 语义内容（含 ce_flags），忽略 stat 缓存刷新但拦截任何条目 OID/mode/stage/增删/标志变化
                        let live_view =
                            read_discard_authoritative_view(&runner, &ctx, &extra_envs)
                                .await
                                .map_err(|e| {
                                    let is_cancel = e.code == crate::ipc::AppErrorCode::Cancelled;
                                    (e, is_cancel)
                                })?;
                        if live_view.index_semantic_digest != initial_index_semantic_digest {
                            return Err((
                                AppError::stale_state(
                                    format!(
                                        "恢复 '{}' 前检测到仓库 Index 语义内容（条目 OID、模式、标志或增删）发生外部变更，为防止恢复到错误暂存版本已中止 Discard，请刷新后重试",
                                        t.display_label
                                    ),
                                    Some(ctx.operation_id.clone()),
                                    Some(ctx.base_state_version),
                                    Some(ctx.base_index_version),
                                ),
                                false,
                            ));
                        }
                        if live_view.unmerged_paths.contains(&t.raw_bytes) {
                            return Err((
                                AppError::repo_conflict(
                                    format!(
                                        "文件 '{}' 在恢复前进入冲突状态，已中止 Discard",
                                        t.display_label
                                    ),
                                    Some(ctx.operation_id.clone()),
                                    None,
                                    None,
                                ),
                                false,
                            ));
                        }
                        let live_is_ita = live_view.intent_to_add_paths.contains(&t.raw_bytes)
                            || (!case_sensitive
                                && live_view.intent_to_add_paths.iter().any(|p| {
                                    fold_path_case_key(p) == fold_path_case_key(&t.raw_bytes)
                                }));
                        if live_is_ita {
                            return Err((
                                AppError::stale_state(
                                    format!(
                                        "文件 '{}' 在恢复前变为 git add -N（intent-to-add）意图新增条目，为保护工作区唯一副本已中止 Discard",
                                        t.display_label
                                    ),
                                    Some(ctx.operation_id.clone()),
                                    Some(ctx.base_state_version),
                                    Some(ctx.base_index_version),
                                ),
                                false,
                            ));
                        }
                        match live_view.stage0_entries.get(&t.raw_bytes) {
                            Some((live_mode, live_oid))
                                if *live_mode == t.mode && *live_oid == t.blob_oid => {}
                            _ => {
                                return Err((
                                    AppError::stale_state(
                                        format!(
                                            "文件 '{}' 在 Index 中的模式或 blob OID 在恢复前发生变化，已中止 Discard，请刷新后重试",
                                            t.display_label
                                        ),
                                        Some(ctx.operation_id.clone()),
                                        Some(ctx.base_state_version),
                                        Some(ctx.base_index_version),
                                    ),
                                    false,
                                ));
                            }
                        }
                        verify_index_blob_recoverable(
                            &runner,
                            &ctx,
                            &extra_envs,
                            &t.blob_oid,
                            &t.display_label,
                        )
                        .await
                        .map_err(|e| {
                            let is_cancel = e.code == crate::ipc::AppErrorCode::Cancelled;
                            (e, is_cancel)
                        })?;

                        // P1-R4-01 / P1-R5-02 / P1-R5-11：按卷大小写语义将本批次前序恢复已创建的共享祖先目录重新绑定为可信钉住父目录
                        t.ancestors
                            .rebind_batch_created_ancestors(
                                &ctx.worktree_root,
                                &batch_created_ancestors,
                                case_sensitive,
                                &mut dir_pool,
                                &t.display_label,
                            )
                            .map_err(|e| (e, false))?;
                        // 恢复紧邻前复核父目录钉住链与叶节点身份/全量内容未漂移（P0-03 / P0-04 / P0-05；对原本缺失的叶节点仍复核保持缺失）
                        t.ancestors
                            .verify_unchanged(&ctx.worktree_root, &t.display_label)
                            .map_err(|e| (e, false))?;
                        let live_leaf = capture_bound_leaf_sync(
                            &ctx.worktree_root,
                            &t.ancestors,
                            &mut dir_pool,
                            &t.raw_bytes,
                            &t.rel_path,
                            &t.display_label,
                            ctx.cancel.as_ref(),
                        )
                        .map_err(|e| {
                            let is_cancel = e.code == crate::ipc::AppErrorCode::Cancelled;
                            (e, is_cancel)
                        })?;
                        if live_leaf != t.bound_leaf {
                            return Err((
                                AppError::stale_state(
                                    format!(
                                        "已跟踪文件 '{}' 在恢复执行前发生外部内容、类型或附属属性（xattr/资源分支/ACL）变更，已中止恢复以保护最新内容，请刷新后重试",
                                        t.display_label
                                    ),
                                    Some(ctx.operation_id.clone()),
                                    None,
                                    None,
                                ),
                                false,
                            ));
                        }
                        Ok(())
                    }
                    .await;

                    if let Err((err, is_cancel)) = pre_restore_result {
                        let remaining_after =
                            build_remaining_after_tracked(tr_idx, &untracked_items);
                        return fail_or_partial_summary(
                            completed_results,
                            &t.canonical_repo_path,
                            &remaining_after,
                            err,
                            is_cancel,
                        );
                    }

                    // 记录本次恢复前仍缺失的各级祖先相对路径，恢复成功后登记为本批次可信创建的祖先目录（P1-R4-01）
                    let pending_created_rels =
                        t.ancestors.missing_ancestor_rel_paths(&ctx.worktree_root);

                    // P0-R7-03 / P0-R7-02 / P0-R7-04 / P1-R7-04 / P1-R7-05 / P1-R7-08：
                    // 所有已存在的已跟踪常规文件（无论是否带有 xattr/资源分支/ACL/Windows ADS）统一走隔离检出、完整流式写入、
                    // 精确权限/ACL/附属属性同步、刷盘、耗时后最终正文/取消复核与原子替换，彻底杜绝可返回 I/O 错误破坏原文件！
                    let use_isolated_atomic_regular_restore =
                        t.bound_leaf.kind == DiscardTargetKind::RegularFile
                            && (t.mode == 0o100644 || t.mode == 0o100755);

                    if use_isolated_atomic_regular_restore {
                        let publish_injector = match hooks
                            .inject_restore_publish_io_error_at_tracked_item
                            .as_ref()
                        {
                            Some((idx, _)) if *idx == tr_idx => hooks
                                .inject_restore_publish_io_error_at_tracked_item
                                .take()
                                .map(|(_, inj)| inj),
                            _ => None,
                        };
                        let published_fp = match restore_tracked_regular_file_isolated(
                            &runner,
                            &ctx,
                            &session_closed_flag,
                            &extra_envs,
                            t,
                            tr_idx,
                            repo_core_filemode,
                            hooks.inject_temp_file_failure_at_tracked_item == Some(tr_idx),
                            hooks.inject_spawn_failure_at_tracked_item == Some(tr_idx),
                            publish_injector,
                            hooks.after_restore_temp_prepared.clone(),
                        )
                        .await
                        {
                            Ok(fp) => fp,
                            Err(err) => {
                                let is_cancel = err.code == crate::ipc::AppErrorCode::Cancelled;
                                let remaining_after =
                                    build_remaining_after_tracked(tr_idx, &untracked_items);
                                return fail_or_partial_summary(
                                    completed_results,
                                    &t.canonical_repo_path,
                                    &remaining_after,
                                    err,
                                    is_cancel,
                                );
                            }
                        };
                        per_item_post_fps.insert(t.canonical_repo_path.clone(), published_fp);
                        completed_results.push(DiscardFileResult {
                            repo_path: t.canonical_repo_path.clone(),
                            kind: DiscardFileOutcomeKind::RestoredTracked,
                            trashed_path: None,
                        });
                        continue;
                    }

                    // R3-04：写前已删除的跟踪常规文件同样走隔离检出 + 无覆盖原子新建发布，
                    // 发布前即确定性算得写后指纹，彻底消除 `git restore --worktree` 完成后事后重读磁盘窗口！
                    let use_isolated_atomic_missing_regular_restore =
                        t.bound_leaf.kind == DiscardTargetKind::Missing
                            && (t.mode == 0o100644 || t.mode == 0o100755);

                    if use_isolated_atomic_missing_regular_restore {
                        let publish_injector = match hooks
                            .inject_restore_publish_io_error_at_tracked_item
                            .as_ref()
                        {
                            Some((idx, _)) if *idx == tr_idx => hooks
                                .inject_restore_publish_io_error_at_tracked_item
                                .take()
                                .map(|(_, inj)| inj),
                            _ => None,
                        };
                        let published_fp = match restore_missing_tracked_regular_file_isolated(
                            &runner,
                            &ctx,
                            &session_closed_flag,
                            &extra_envs,
                            t,
                            tr_idx,
                            hooks.inject_temp_file_failure_at_tracked_item == Some(tr_idx),
                            hooks.inject_spawn_failure_at_tracked_item == Some(tr_idx),
                            publish_injector,
                            hooks.after_restore_temp_prepared.clone(),
                        )
                        .await
                        {
                            Ok(fp) => fp,
                            Err(err) => {
                                let is_cancel = err.code == crate::ipc::AppErrorCode::Cancelled;
                                let remaining_after =
                                    build_remaining_after_tracked(tr_idx, &untracked_items);
                                return fail_or_partial_summary(
                                    completed_results,
                                    &t.canonical_repo_path,
                                    &remaining_after,
                                    err,
                                    is_cancel,
                                );
                            }
                        };
                        // 记录本次隔离恢复新建的各级祖先目录物理身份（P1-R4-01）
                        for rel_dir in pending_created_rels {
                            let full_dir = ctx.worktree_root.join(&rel_dir);
                            let parent_full = full_dir.parent().unwrap_or(&ctx.worktree_root);
                            if let Ok(meta) = fs::symlink_metadata(&full_dir) {
                                let is_reparse =
                                    platform::is_symlink_or_reparse_point(&full_dir).unwrap_or(true);
                                if !meta.file_type().is_symlink()
                                    && !is_reparse
                                    && meta.file_type().is_dir()
                                {
                                    if let Ok(canon) = fs::canonicalize(&full_dir) {
                                        if canon.starts_with(&ctx.worktree_root) {
                                            if let (Ok(parent_id), Ok(dir_id)) = (
                                                platform::symlink_file_identity(parent_full),
                                                platform::symlink_file_identity(&full_dir),
                                            ) {
                                                batch_created_ancestors.record(
                                                    &rel_dir,
                                                    parent_id,
                                                    dir_id,
                                                    case_sensitive,
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        per_item_post_fps.insert(t.canonical_repo_path.clone(), published_fp);
                        completed_results.push(DiscardFileResult {
                            repo_path: t.canonical_repo_path.clone(),
                            kind: DiscardFileOutcomeKind::RestoredTracked,
                            trashed_path: None,
                        });
                        continue;
                    }

                    // P1-05 / P2-R4-02：故障注入仅改变底层创建 Result，后续完全复用生产 match 错误处理分支
                    let pathspec_res =
                        if hooks.inject_temp_file_failure_at_tracked_item == Some(tr_idx) {
                            Err(AppError::io_error(format!(
                                "为恢复目标 '{}' 创建临时 pathspec 文件失败（测试注入底层 I/O 故障）",
                                t.display_label
                            )))
                        } else {
                            write_nul_paths_temp_file_async(
                                "turret-discard-paths",
                                vec![t.raw_bytes.clone()],
                            )
                            .await
                        };
                    let pathspec_guard = match pathspec_res {
                        Ok(guard) => guard,
                        Err(err) => {
                            let is_cancel = err.code == crate::ipc::AppErrorCode::Cancelled;
                            let remaining_after =
                                build_remaining_after_tracked(tr_idx, &untracked_items);
                            return fail_or_partial_summary(
                                completed_results,
                                &t.canonical_repo_path,
                                &remaining_after,
                                err,
                                is_cancel,
                            );
                        }
                    };

                    let empty_hooks_dir = match tokio::task::spawn_blocking(
                        platform::ensure_verified_empty_hooks_dir,
                    )
                    .await
                    .map_err(|err| {
                        AppError::internal_error(format!(
                            "核验整文件恢复禁用外部 Hook 空目录任务失败: {err}"
                        ))
                    })
                    .and_then(|res| {
                        res.map_err(|err| {
                            AppError::io_error(format!(
                                "创建或核验整文件恢复禁用外部 Hook 的隔离空目录失败: {err}"
                            ))
                        })
                    }) {
                        Ok(dir) => dir,
                        Err(err) => {
                            drop(pathspec_guard);
                            let remaining_after =
                                build_remaining_after_tracked(tr_idx, &untracked_items);
                            return fail_or_partial_summary(
                                completed_results,
                                &t.canonical_repo_path,
                                &remaining_after,
                                err,
                                false,
                            );
                        }
                    };
                    let mut hooks_kv = OsString::from("core.hooksPath=");
                    hooks_kv.push(path_for_git_env(&empty_hooks_dir));
                    let mut pathspec_flag = OsString::from("--pathspec-from-file=");
                    pathspec_flag.push(path_for_git_env(pathspec_guard.file_path()));
                    let args = vec![
                        OsString::from("--literal-pathspecs"),
                        OsString::from("-c"),
                        OsString::from("core.fsmonitor=false"),
                        OsString::from("-c"),
                        hooks_kv,
                        OsString::from("-c"),
                        OsString::from("color.ui=false"),
                        OsString::from("-c"),
                        OsString::from("core.quotePath=false"),
                        OsString::from("restore"),
                        OsString::from("--worktree"),
                        pathspec_flag,
                        OsString::from("--pathspec-file-nul"),
                    ];
                    let cmd = match build_write_git_command_with_auth_and_envs(
                        &runner,
                        &ctx,
                        &args,
                        false,
                        AuthMode::BackgroundNonInteractive,
                        &extra_envs,
                    ) {
                        Ok(cmd) => cmd,
                        Err(err) => {
                            drop(pathspec_guard);
                            let remaining_after =
                                build_remaining_after_tracked(tr_idx, &untracked_items);
                            return fail_or_partial_summary(
                                completed_results,
                                &t.canonical_repo_path,
                                &remaining_after,
                                err,
                                false,
                            );
                        }
                    };
                    // P1-05 / P2-R4-02：故障注入仅改变底层启动 Result，后续完全复用生产 match 错误处理分支
                    let run_res = if hooks.inject_spawn_failure_at_tracked_item == Some(tr_idx) {
                        Err(AppError::io_error(format!(
                            "启动 git restore --worktree 恢复 '{}' 失败（测试注入进程启动故障）",
                            t.display_label
                        )))
                    } else {
                        runner
                            .run_command(cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
                            .await
                    };
                    let output = match run_res {
                        Ok(out) => out,
                        Err(err) => {
                            drop(pathspec_guard);
                            let is_cancel = err.code == crate::ipc::AppErrorCode::Cancelled;
                            let remaining_after =
                                build_remaining_after_tracked(tr_idx, &untracked_items);
                            return fail_or_partial_summary(
                                completed_results,
                                &t.canonical_repo_path,
                                &remaining_after,
                                err,
                                is_cancel,
                            );
                        }
                    };
                    drop(pathspec_guard);

                    if output.cancelled {
                        let cancel_err = AppError::cancelled(
                            Some(ctx.operation_id.clone()),
                            "git restore --worktree 已取消",
                            None,
                            None,
                        );
                        let remaining_after =
                            build_remaining_after_tracked(tr_idx, &untracked_items);
                        return fail_or_partial_summary(
                            completed_results,
                            &t.canonical_repo_path,
                            &remaining_after,
                            cancel_err,
                            true,
                        );
                    }
                    if !output.success {
                        let git_err = classify_git_write_error(
                            &output,
                            &ctx.git_dir,
                            &ctx.operation_id,
                            "git restore --worktree",
                        );
                        let remaining_after =
                            build_remaining_after_tracked(tr_idx, &untracked_items);
                        return fail_or_partial_summary(
                            completed_results,
                            &t.canonical_repo_path,
                            &remaining_after,
                            git_err,
                            false,
                        );
                    }

                    // P1-R4-01 / P1-R5-02 / P1-R6-09：记录本批次本次 `git restore` 刚刚重建的各级祖先目录及其父目录物理身份，
                    // 完整支持大小写不敏感别名与 APFS Unicode NFC/NFD 等价父目录
                    for rel_dir in pending_created_rels {
                        let full_dir = ctx.worktree_root.join(&rel_dir);
                        let parent_full = full_dir.parent().unwrap_or(&ctx.worktree_root);
                        if let Ok(meta) = fs::symlink_metadata(&full_dir) {
                            let is_reparse =
                                platform::is_symlink_or_reparse_point(&full_dir).unwrap_or(true);
                            if !meta.file_type().is_symlink()
                                && !is_reparse
                                && meta.file_type().is_dir()
                            {
                                if let Ok(canon) = fs::canonicalize(&full_dir) {
                                    if canon.starts_with(&ctx.worktree_root) {
                                        if let (Ok(parent_id), Ok(dir_id)) = (
                                            platform::symlink_file_identity(parent_full),
                                            platform::symlink_file_identity(&full_dir),
                                        ) {
                                            batch_created_ancestors.record(
                                                &rel_dir,
                                                parent_id,
                                                dir_id,
                                                case_sensitive,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // R3-04：凡走通用 `git restore --worktree` 分支的目标，严禁在 Git 结束后事后重读磁盘当作正常写后指纹！
                    // 无法确定发布结果归属时跳过本次撤销记录并给出明确原因，绝不将发布后用户新保存误记为写后基线。
                    post_fp_capture_error.get_or_insert_with(|| {
                        format!(
                            "路径「{}」通过通用 git restore --worktree 恢复，无法在不事后重读磁盘的前提下证明写后内容归属，为防止撤销时覆盖外部新保存已跳过本次撤销记录",
                            t.display_label
                        )
                    });

                    completed_results.push(DiscardFileResult {
                        repo_path: t.canonical_repo_path.clone(),
                        kind: DiscardFileOutcomeKind::RestoredTracked,
                        trashed_path: None,
                    });
                }

                // 2. 逐项将未跟踪条目基于已钉住父目录句柄安全移入废纸篓（P0-05 / P1-04 / P1-05 / P1-09 / P1-N04 / P1-R4-04）
                //    P1-R4-04：不按固定文件名猜测忽略规则来源（如 `include.path` 引入任意配置覆盖文件）；
                //    凡前序已恢复已跟踪文件，或刚回收了任意未跟踪目标，在处理下一个未跟踪项前无条件重新核对实时 Git 可见性！
                let mut current_live_view: Option<DiscardAuthoritativeView> = None;
                let mut need_refresh_live_view = !tracked_items.is_empty();
                let untracked_paths_all: Vec<String> = untracked_items
                    .iter()
                    .map(|u| u.canonical_repo_path.clone())
                    .collect();

                for (ut_idx, item) in untracked_items.into_iter().enumerate() {
                    let remaining_after = &untracked_paths_all[ut_idx + 1..];

                    if let Some(ref mut hook) = hooks.before_trash_item {
                        hook(ut_idx);
                    }

                    if need_refresh_live_view {
                        match read_discard_authoritative_view(&runner, &ctx, &extra_envs).await {
                            Ok(v) => {
                                current_live_view = Some(v);
                                need_refresh_live_view = false;
                            }
                            Err(err) => {
                                let is_cancel = err.code == crate::ipc::AppErrorCode::Cancelled;
                                return fail_or_partial_summary(
                                    completed_results,
                                    &item.canonical_repo_path,
                                    remaining_after,
                                    err,
                                    is_cancel,
                                );
                            }
                        }
                    }

                    let pre_check_err: Option<(AppError, bool)> = if ctx
                        .cancel
                        .as_ref()
                        .is_some_and(CancellationToken::is_cancelled)
                    {
                        Some((
                            AppError::cancelled(
                                Some(ctx.operation_id.clone()),
                                "未跟踪文件移入废纸篓操作已取消",
                                None,
                                None,
                            ),
                            true,
                        ))
                    } else if session_token.is_closed()
                        || !handle_for_closure.is_session_token_current(session_token)
                    {
                        Some((
                            AppError::stale_state(
                                "仓库会话已关闭，已中止未跟踪文件移入废纸篓",
                                Some(ctx.operation_id.clone()),
                                Some(ctx.base_state_version),
                                Some(ctx.base_index_version),
                            ),
                            false,
                        ))
                    } else if let Err(err) = verify_write_context_identity_async(&ctx).await {
                        Some((err, false))
                    } else if let Some(ref refreshed_view) = current_live_view {
                        reaudit_untracked_item_against_live_view(
                            &ctx.worktree_root,
                            &item,
                            refreshed_view,
                            case_sensitive,
                        )
                        .err()
                        .map(|e| (e, false))
                    } else {
                        None
                    };

                    if let Some((err, is_cancel)) = pre_check_err {
                        return fail_or_partial_summary(
                            completed_results,
                            &item.canonical_repo_path,
                            remaining_after,
                            err,
                            is_cancel,
                        );
                    }

                    // P0-05 / P1-09：在单个阻塞任务内持续持有已钉住父目录句柄，完成最终复核、取消检查与 dir-fd 相对移动
                    let wt_for_move = ctx.worktree_root.clone();
                    let target_owned = trash_target.clone();
                    let op_id_for_move = ctx.operation_id.clone();
                    let cancel_for_move = ctx.cancel.clone();
                    let session_closed_for_move = Arc::clone(&session_closed_flag);
                    let canonical_repo_path = item.canonical_repo_path.clone();
                    let display_label = item.display_label.clone();

                    let commit_hook_for_item = hooks.before_trash_commit.clone();
                    let inject_join_panic =
                        hooks.inject_trash_join_failure_at_untracked_item == Some(ut_idx);

                    enum BlockingTrashStepResult {
                        Disposition(TrashMoveDisposition),
                        PreMoveError { err: AppError, is_cancel: bool },
                    }

                    // P1-05 / P2-R4-02：在真实阻塞任务内触发 panic 产生真实 JoinError，后续完全复用生产 match 分支
                    let join_res = tokio::task::spawn_blocking(move || {
                        if inject_join_panic {
                            panic!(
                                "测试注入废纸篓阻塞任务 Join 异常（目标 '{}'）",
                                item.display_label
                            );
                        }
                        if cancel_for_move
                            .as_ref()
                            .is_some_and(CancellationToken::is_cancelled)
                        {
                            return BlockingTrashStepResult::PreMoveError {
                                err: AppError::cancelled(
                                    Some(op_id_for_move),
                                    "未跟踪文件移入废纸篓操作在阻塞任务内已取消",
                                    None,
                                    None,
                                ),
                                is_cancel: true,
                            };
                        }
                        if session_closed_for_move.load(Ordering::Acquire) {
                            return BlockingTrashStepResult::PreMoveError {
                                err: AppError::stale_state(
                                    "仓库会话在移入废纸篓前已关闭，已中止移动",
                                    Some(op_id_for_move),
                                    None,
                                    None,
                                ),
                                is_cancel: false,
                            };
                        }

                        if let Err(err) = item
                            .ancestors
                            .verify_unchanged(&wt_for_move, &item.display_label)
                        {
                            return BlockingTrashStepResult::PreMoveError {
                                err,
                                is_cancel: false,
                            };
                        }
                        let mut local_pool = PinnedAncestorDirPool::new(case_sensitive);
                        let live_leaf = match capture_bound_leaf_sync(
                            &wt_for_move,
                            &item.ancestors,
                            &mut local_pool,
                            &item.raw_bytes,
                            &item.rel_path,
                            &item.display_label,
                            cancel_for_move.as_ref(),
                        ) {
                            Ok(leaf) => leaf,
                            Err(err) => {
                                let is_cancel = err.code == crate::ipc::AppErrorCode::Cancelled;
                                return BlockingTrashStepResult::PreMoveError { err, is_cancel };
                            }
                        };
                        if live_leaf != item.bound_leaf {
                            return BlockingTrashStepResult::PreMoveError {
                                err: AppError::stale_state(
                                    format!(
                                        "未跟踪路径 '{}' 在移入废纸篓前发生外部内容、可执行位、附属属性或身份变化，已中止移动以保护最新内容",
                                        item.display_label
                                    ),
                                    Some(op_id_for_move),
                                    None,
                                    None,
                                ),
                                is_cancel: false,
                            };
                        }

                        let pinned_parent = match item
                            .ancestors
                            .open_verified_leaf_parent_standalone(&wt_for_move, &item.display_label)
                        {
                            Ok(Some(parent)) => parent,
                            Ok(None) => {
                                return BlockingTrashStepResult::PreMoveError {
                                    err: AppError::stale_state(
                                        format!(
                                            "未跟踪路径 '{}' 缺少已核验的父目录句柄，已拒绝移动",
                                            item.display_label
                                        ),
                                        Some(op_id_for_move),
                                        None,
                                        None,
                                    ),
                                    is_cancel: false,
                                };
                            }
                            Err(err) => {
                                return BlockingTrashStepResult::PreMoveError {
                                    err,
                                    is_cancel: false,
                                };
                            }
                        };
                        drop(local_pool);
                        let Some(leaf_identity) = item.bound_leaf.identity else {
                            return BlockingTrashStepResult::PreMoveError {
                                err: AppError::stale_state(
                                    format!(
                                        "未跟踪路径 '{}' 缺少已绑定的底层文件节点身份，已拒绝移动",
                                        item.display_label
                                    ),
                                    Some(op_id_for_move),
                                    None,
                                    None,
                                ),
                                is_cancel: false,
                            };
                        };

                        let full_target = wt_for_move.join(&item.rel_path);
                        let is_dir = item.bound_leaf.kind == DiscardTargetKind::Directory;
                        let is_symlink = item.bound_leaf.kind == DiscardTargetKind::Symlink;

                        // P0-05 / P1-09：基于已钉住父目录句柄直接发起相对移动，并在不可逆移动瞬间再次复核取消与会话状态
                        let cancel_in_barrier = cancel_for_move.clone();
                        let session_in_barrier = Arc::clone(&session_closed_for_move);
                        let disposition =
                            platform::move_pinned_child_to_trash_with_target_and_barrier(
                                &pinned_parent,
                                item.ancestors.leaf_name(),
                                leaf_identity,
                                is_dir,
                                is_symlink,
                                &full_target,
                                &target_owned,
                                move || {
                                    if let Some(ref h) = commit_hook_for_item {
                                        h(ut_idx);
                                    }
                                    if cancel_in_barrier
                                        .as_ref()
                                        .is_some_and(CancellationToken::is_cancelled)
                                    {
                                        return Err(std::io::Error::new(
                                            ErrorKind::Interrupted,
                                            "未跟踪文件移入废纸篓操作在不可逆移动前已取消",
                                        ));
                                    }
                                    if session_in_barrier.load(Ordering::Acquire) {
                                        return Err(std::io::Error::new(
                                            ErrorKind::Interrupted,
                                            "仓库会话在不可逆移动前已关闭",
                                        ));
                                    }
                                    Ok(())
                                },
                            );

                        BlockingTrashStepResult::Disposition(disposition)
                    })
                    .await;
                    let step_result = match join_res {
                        Ok(res) => res,
                        Err(err) => {
                            return fail_or_partial_summary(
                                completed_results,
                                &canonical_repo_path,
                                remaining_after,
                                AppError::internal_error(format!(
                                    "等待废纸篓移动任务失败: {err}"
                                )),
                                false,
                            );
                        }
                    };

                    match step_result {
                        BlockingTrashStepResult::PreMoveError { err, is_cancel } => {
                            return fail_or_partial_summary(
                                completed_results,
                                &canonical_repo_path,
                                remaining_after,
                                err,
                                is_cancel,
                            );
                        }
                        BlockingTrashStepResult::Disposition(
                            TrashMoveDisposition::ConfirmedRecycled(move_outcome),
                        ) => {
                            // P0-09：确认已移入废纸篓的路径以 Missing 作为预期写后指纹，后续外部同名新建必然触发二改告警
                            per_item_post_fps.insert(
                                canonical_repo_path.clone(),
                                crate::undo_stack::types::CapturedWorktreeEntryFingerprint::Missing,
                            );
                            completed_results.push(DiscardFileResult {
                                repo_path: canonical_repo_path,
                                kind: DiscardFileOutcomeKind::TrashedUntracked,
                                trashed_path: move_outcome
                                    .trashed_path
                                    .map(|p| p.to_string_lossy().into_owned()),
                            });
                            if !remaining_after.is_empty() {
                                // P1-R4-04：无论移走的未跟踪文件名称为何（含 include.path 覆盖配置等），只要还有后续未跟踪项均无条件刷新权威可见/忽略视图
                                need_refresh_live_view = true;
                            }
                        }
                        BlockingTrashStepResult::Disposition(
                            TrashMoveDisposition::ConfirmedNotMoved(io_err),
                        ) => {
                            let is_cancel = io_err.kind() == ErrorKind::Interrupted
                                && ctx
                                    .cancel
                                    .as_ref()
                                    .is_some_and(CancellationToken::is_cancelled);
                            let err = if is_cancel {
                                AppError::cancelled(
                                    Some(ctx.operation_id.clone()),
                                    format!("未跟踪路径 '{display_label}' 移入废纸篓操作已取消（原文件已保留）"),
                                    None,
                                    None,
                                )
                            } else {
                                AppError::io_error(format!(
                                    "将未跟踪路径 '{display_label}' 移入废纸篓失败（已确认原文件未被移动且未永久删除）: {io_err}"
                                ))
                            };
                            if completed_results.is_empty() {
                                return Err(err);
                            }
                            let reason = if is_cancel { "Cancelled" } else { "Failed" };
                            let sec_reason = if is_cancel {
                                "Cancelled"
                            } else {
                                "SkippedAfterFailure"
                            };
                            return Ok(DiscardExecutionSummary {
                                results: completed_results,
                                pending_paths: collect_pending_items(
                                    &canonical_repo_path,
                                    reason,
                                    None,
                                    remaining_after,
                                    sec_reason,
                                ),
                                partial_failure: true,
                                cancelled: is_cancel,
                                error_message: Some(sanitize_diagnostic(&err.message)),
                                refresh_failed: false,
                                refresh_error: None,
                                undo_outcome: Some(Err(
                                    "批量丢弃未跟踪路径未全部完成，已跳过撤销记录并清理过期撤销栈顶"
                                        .to_string(),
                                )),
                            });
                        }
                        BlockingTrashStepResult::Disposition(
                            TrashMoveDisposition::Uncertain {
                                confirmed_recycled_receipt,
                                trashed_path,
                                error,
                            },
                        ) => {
                            // P1-N04：已收到回收回执或终态不可确认时，绝不声称原文件已保留，必须保留逐项回收路径与诊断
                            let trashed_str =
                                trashed_path.map(|p| p.to_string_lossy().into_owned());
                            let msg = if confirmed_recycled_receipt {
                                format!(
                                    "未跟踪路径 '{display_label}' 已收到系统回收回执但最终状态校验失败，结果不确定（请核对回收站目标位置）: {error}"
                                )
                            } else {
                                format!(
                                    "未跟踪路径 '{display_label}' 移入废纸篓后最终状态不确定（未能确认原文件是否仍在原位，请刷新并核对回收站）: {error}"
                                )
                            };
                            return Ok(DiscardExecutionSummary {
                                results: completed_results,
                                pending_paths: collect_pending_items(
                                    &canonical_repo_path,
                                    "UncertainOutcome",
                                    trashed_str,
                                    remaining_after,
                                    "SkippedAfterFailure",
                                ),
                                partial_failure: true,
                                cancelled: false,
                                error_message: Some(sanitize_diagnostic(&msg)),
                                refresh_failed: false,
                                refresh_error: None,
                                undo_outcome: Some(Err(
                                    "批量丢弃存在不确定回收终态，已跳过撤销记录并清理过期撤销栈顶"
                                        .to_string(),
                                )),
                            });
                        }
                    }
                }

                // 释放批次共享目录句柄池，避免延后关闭目录 FD
                drop(dir_pool);
                // 全量成功时按原始请求去重顺序排列结果
                let mut result_by_path: HashMap<String, DiscardFileResult> = completed_results
                    .into_iter()
                    .map(|r| (r.repo_path.clone(), r))
                    .collect();
                let mut ordered_results = Vec::with_capacity(ordered_keys.len());
                for key in ordered_keys {
                    if let Some(res) = result_by_path.remove(&key) {
                        ordered_results.push(res);
                    }
                }

                let undo_outcome = Some(if let Some(fp_err) = post_fp_capture_error {
                    Err(fp_err)
                } else {
                    crate::undo_stack::capture::flatten_finalize_outcome(
                        "丢弃文件更改",
                        crate::undo_stack::finalize_file_discard_undo_record(
                            handle_for_closure,
                            &ctx,
                            undo_pre,
                            &ordered_results,
                            &per_item_post_fps,
                        )
                        .await,
                    )
                });

                if let Some(hook) = hooks.after_discard_before_rescan.take() {
                    tokio::task::spawn_blocking(hook).await.map_err(|err| {
                        AppError::internal_error(format!(
                            "执行 Discard 重扫前测试钩子失败: {err}"
                        ))
                    })?;
                }

                Ok(DiscardExecutionSummary {
                    results: ordered_results,
                    pending_paths: Vec::new(),
                    partial_failure: false,
                    cancelled: false,
                    error_message: None,
                    refresh_failed: false,
                    refresh_error: None,
                    undo_outcome,
                })
            },
            // P1-05 / P2-04：操作完成后在写锁内同步交付撤销栈与快照；若写后重扫失败，保留已完成结果并清理过期撤销栈顶
            |mut value, snapshot, rescan_err| async move {
                let has_rescan_err = rescan_err.is_some();
                if let Some(err) = rescan_err {
                    value.refresh_failed = true;
                    value.refresh_error = Some(sanitize_diagnostic(&err.message));
                }
                if let Some(undo_outcome) = value.undo_outcome.take() {
                    let effective_outcome = if has_rescan_err {
                        Err("丢弃文件更改后写后重扫失败，已跳过撤销记录并清理过期撤销栈顶"
                            .to_string())
                    } else {
                        undo_outcome
                    };
                    crate::undo_stack::capture::commit_captured_undo_outcome(
                        handle_for_post,
                        effective_outcome,
                    );
                }
                Ok((value, snapshot))
            },
        )
        .await?;

    Ok(DiscardFilesResponse {
        snapshot: outcome.snapshot,
        results: outcome.value.results,
        pending_paths: outcome.value.pending_paths,
        partial_failure: outcome.value.partial_failure,
        cancelled: outcome.value.cancelled,
        error_message: outcome.value.error_message,
        refresh_failed: outcome.value.refresh_failed,
        refresh_error: outcome.value.refresh_error,
    })
}
