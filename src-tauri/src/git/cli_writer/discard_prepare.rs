//! 只读文件 Discard 确认数据准备命令（P1-R3-05 / P2-R3-02）：
//! 仅凭正式 IPC 按请求路径实时按需计算确认锚点与同版本工作区指纹基线，绝不依赖扫描缓存上限、绝不修改磁盘或废纸篓。

use super::discard_guard::{
    audit_untracked_directory_visibility, capture_bound_leaf_sync, format_identity_token,
    reject_case_alias_or_tracked_dir_collision, PinnedAncestorDirPool, PinnedWorktreeAncestorChain,
    SnapshotLookupIndex,
};
use super::discard_index::{
    fold_path_case_key, read_discard_authoritative_view_readonly,
    verify_index_blob_recoverable_readonly, DiscardAuthoritativeView,
};
use super::stage_paths_guard::validate_write_repo_paths_async;
use super::stage_state::ValidatedWritePath;
use super::write_support::verify_request_repo_id;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{self, WorktreeTargetFingerprint};
use crate::ipc::{
    AppError, DiscardExpectedTarget, DiscardTargetKind, FileChangeStatus,
    PrepareDiscardFilesRequest, PrepareDiscardFilesResponse, RepoSnapshot,
};
use crate::ipc_m12::{check_no_overlapping_repo_paths, validate_prepare_discard_files_request};
use crate::platform;
use crate::repo_manager::{RepoHandle, RepoSessionToken};
use std::collections::{HashMap, HashSet};
use std::path::Path;

struct PreparedDiscardResult {
    expected_targets: Vec<DiscardExpectedTarget>,
    prepared_worktree_targets: HashMap<String, WorktreeTargetFingerprint>,
    tracked_blobs_to_verify: Vec<(String, String)>,
}

/// 在阻塞任务内按请求路径实时按需计算 `DiscardExpectedTarget` 与 `WorktreeTargetFingerprint`（不依赖 16,384 扫描缓存上限，P1-R3-05 / P2-R3-02）
#[allow(clippy::too_many_arguments)]
fn build_prepared_discard_targets_sync(
    canonical_worktree_root: &Path,
    validated_paths: Vec<ValidatedWritePath>,
    snapshot: &RepoSnapshot,
    published_targets: &HashMap<String, WorktreeTargetFingerprint>,
    view: &DiscardAuthoritativeView,
    cancel: Option<&CancellationToken>,
) -> Result<PreparedDiscardResult, AppError> {
    let case_sensitive = platform::is_dir_case_sensitive(canonical_worktree_root);
    let all_raw: Vec<Vec<u8>> = validated_paths.iter().map(|v| v.raw_bytes.clone()).collect();
    check_no_overlapping_repo_paths(&all_raw, !case_sensitive)?;

    let mut dir_pool = PinnedAncestorDirPool::new(case_sensitive);
    // P2-R7-02：一次性建立快照路径与未跟踪目录祖先查找表，消除准备阶段对 snapshot.files 的二次遍历
    let snapshot_index = SnapshotLookupIndex::build(snapshot);
    let empty_xattr_sig = reader::empty_xattrs_digest();
    let mut expected_targets = Vec::with_capacity(validated_paths.len());
    let mut prepared_worktree_targets: HashMap<String, WorktreeTargetFingerprint> = HashMap::new();
    let mut tracked_blobs_to_verify: Vec<(String, String)> = Vec::new();

    for item in validated_paths {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "准备文件 Discard 确认数据已取消",
                None,
                None,
            ));
        }

        let canonical_repo_path = reader::encode_repo_path_bytes(&item.raw_bytes);
        let display_label = String::from_utf8_lossy(&item.raw_bytes).into_owned();

        // 1. 冲突条目禁止 Discard
        if view.unmerged_paths.contains(&item.raw_bytes) {
            return Err(AppError::repo_conflict(
                format!(
                    "文件 '{display_label}' 处于未解决合并冲突状态，禁止直接 Discard，请先解决冲突或中止当前操作"
                ),
                None,
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        }

        // 2. P0-02：识别全部形态的 intent-to-add 占位条目（直接来自 Index CE_INTENT_TO_ADD 标志）
        let is_ita = view.intent_to_add_paths.contains(&item.raw_bytes)
            || (!case_sensitive
                && view
                    .intent_to_add_paths
                    .iter()
                    .any(|p| fold_path_case_key(p) == fold_path_case_key(&item.raw_bytes)));
        if is_ita {
            return Err(AppError::invalid_input(format!(
                "文件 '{display_label}' 为 git add -N（intent-to-add）意图新增条目，Index 中不存在可恢复的暂存内容，无法准备 Discard"
            )));
        }

        // 3. 已跟踪 stage 0 条目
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

            // P0-R7-02：在预览阶段同样拦截无法安全转移独立附属内容的整文件恢复（Index 为符号链接而工作区为带附属属性的常规文件，或工作区为带自身 xattr 的符号链接）
            let has_non_empty_xattrs = bound_leaf
                .xattrs_digest
                .is_some_and(|d| d != empty_xattr_sig);
            let has_explicit_acl = bound_leaf.acl_bytes.is_some();
            if bound_leaf.kind == DiscardTargetKind::RegularFile
                && !matches!(*mode, 0o100644 | 0o100755)
                && (has_non_empty_xattrs || has_explicit_acl)
            {
                return Err(AppError::invalid_input(format!(
                    "已跟踪路径 '{display_label}' 当前在工作区为带有独立扩展属性、资源分支、ACL 或命名数据流的常规文件，而 Index 中为非普通文件（mode {:06o}，如符号链接），无法在整文件恢复时安全转移附属内容，已拒绝准备整文件恢复并保留原文件",
                    *mode
                )));
            }
            if bound_leaf.kind == DiscardTargetKind::Symlink && has_non_empty_xattrs {
                return Err(AppError::invalid_input(format!(
                    "已跟踪符号链接 '{display_label}' 自身带有独立扩展属性或资源分支，整文件恢复无法安全转移符号链接上的附属内容，已拒绝准备恢复并保留原符号链接"
                )));
            }

            let snap_entry = snapshot_index.get(&canonical_repo_path);
            let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                canonical_worktree_root,
                &item.rel_path,
                cancel,
            )?;

            match snap_entry {
                None | Some(crate::ipc::FileStatusEntry {
                    worktree_status: FileChangeStatus::Unmodified,
                    ..
                }) => {
                    if view.worktree_changed_tracked.contains(&item.raw_bytes) {
                        return Err(AppError::stale_state(
                            format!(
                                "文件 '{display_label}' 在快照发布后产生了工作区外部改动，请刷新仓库状态后重新确认"
                            ),
                            None,
                            Some(snapshot.state_version),
                            Some(snapshot.index_version),
                        ));
                    }
                    if let Some(pub_fp) = published_targets.get(&canonical_repo_path) {
                        if pub_fp != &live_fp {
                            return Err(AppError::stale_state(
                                format!(
                                    "已跟踪文件 '{display_label}' 已与当前已发布快照不一致，请刷新仓库状态后重新确认"
                                ),
                                None,
                                Some(snapshot.state_version),
                                Some(snapshot.index_version),
                            ));
                        }
                    }
                }
                Some(_) => {
                    if let Some(pub_fp) = published_targets.get(&canonical_repo_path) {
                        if pub_fp != &live_fp {
                            return Err(AppError::stale_state(
                                format!(
                                    "已跟踪文件 '{display_label}' 的工作区内容、权限或附属属性在快照发布后已被外部修改，请刷新仓库状态后重新确认"
                                ),
                                None,
                                Some(snapshot.state_version),
                                Some(snapshot.index_version),
                            ));
                        }
                    }
                }
            }
            // P1-R6-01 / P0-R6-05：所有已扫描及未扫描预览目标均登记准备代次与最新基线指纹（含 xattr/资源分支摘要）
            prepared_worktree_targets.insert(canonical_repo_path.clone(), live_fp);

            tracked_blobs_to_verify.push((blob_oid.clone(), display_label));
            expected_targets.push(DiscardExpectedTarget {
                repo_path: canonical_repo_path,
                kind: bound_leaf.kind,
                content_sha256: bound_leaf.content_sha256,
                byte_len: bound_leaf.byte_len,
                identity_token: bound_leaf.identity.map(format_identity_token),
                directory_entries: None,
                preparation_token: String::new(),
            });
            continue;
        }

        // 4. 拒绝包含已跟踪文件的目录前缀
        if view.dir_prefixes.contains(&item.raw_bytes) {
            return Err(AppError::invalid_input(format!(
                "目录 '{display_label}' 下存在已被 Git 追踪的文件，禁止整目录 Discard"
            )));
        }

        // 5. 未跟踪文件 / 符号链接 / 未跟踪目录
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
                "路径 '{display_label}' 在工作区与索引中均不存在，无法准备 Discard"
            )));
        }

        reject_case_alias_or_tracked_dir_collision(
            canonical_worktree_root,
            &item.raw_bytes,
            &bound_leaf,
            view,
            case_sensitive,
            &display_label,
        )?;

        if bound_leaf.kind == DiscardTargetKind::Directory {
            audit_untracked_directory_visibility(
                &item.raw_bytes,
                &bound_leaf,
                view,
                case_sensitive,
                &display_label,
            )?;

            let mut live_member_set: HashSet<&str> =
                HashSet::with_capacity(bound_leaf.directory_file_entries.len());
            for member_encoded in &bound_leaf.directory_file_entries {
                live_member_set.insert(member_encoded.as_str());
                let snap_entry = snapshot_index
                    .get(member_encoded)
                    .filter(|f| f.worktree_status == FileChangeStatus::Untracked);
                if snap_entry.is_none() {
                    return Err(AppError::stale_state(
                        format!(
                            "未跟踪目录 '{display_label}' 包含不在当前已发布快照范围内的文件 '{member_encoded}'，请刷新仓库状态后重新确认"
                        ),
                        None,
                        Some(snapshot.state_version),
                        Some(snapshot.index_version),
                    ));
                }
                let member_raw = reader::decode_repo_path_bytes(member_encoded)?;
                let member_rel = platform::path_buf_from_raw_bytes(&member_raw)
                    .map_err(|err| AppError::invalid_input(format!("成员路径解码失败: {err}")))?;
                let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                    canonical_worktree_root,
                    &member_rel,
                    cancel,
                )?;
                if let Some(pub_fp) = published_targets.get(member_encoded) {
                    if pub_fp != &live_fp {
                        return Err(AppError::stale_state(
                            format!(
                                "未跟踪目录 '{display_label}' 中的文件 '{member_encoded}' 在快照发布后已被外部修改，请刷新仓库状态后重新确认"
                            ),
                            None,
                            Some(snapshot.state_version),
                            Some(snapshot.index_version),
                        ));
                    }
                }
                // P1-R6-01：所有已扫描与未扫描目录成员均登记准备代次
                prepared_worktree_targets.insert(member_encoded.clone(), live_fp);
            }
            for &snap_member in snapshot_index.untracked_descendants(&item.raw_bytes) {
                if !live_member_set.contains(snap_member) {
                    return Err(AppError::stale_state(
                        format!(
                            "未跟踪目录 '{display_label}' 中原快照包含的文件 '{snap_member}' 已发生变化或不存在，请刷新仓库状态后重新确认"
                        ),
                        None,
                        Some(snapshot.state_version),
                        Some(snapshot.index_version),
                    ));
                }
            }

            expected_targets.push(DiscardExpectedTarget {
                repo_path: canonical_repo_path,
                kind: DiscardTargetKind::Directory,
                content_sha256: bound_leaf.content_sha256,
                byte_len: None,
                identity_token: bound_leaf.identity.map(format_identity_token),
                directory_entries: Some(bound_leaf.directory_entries),
                preparation_token: String::new(),
            });
            continue;
        }

        // 单个未跟踪文件 / 符号链接
        if view.is_path_ignored(&item.raw_bytes, case_sensitive) {
            return Err(AppError::invalid_input(format!(
                "路径 '{display_label}' 为被 Git 忽略的文件，不在工作区可见未跟踪变更范围内，无法准备 Discard"
            )));
        }
        if !view.visible_untracked_files.contains(&item.raw_bytes) {
            return Err(AppError::invalid_input(format!(
                "路径 '{display_label}' 不在当前实时可见未跟踪文件清单中，无法准备 Discard"
            )));
        }
        let snap_entry = snapshot_index.get(&canonical_repo_path);
        let Some(entry) = snap_entry else {
            return Err(AppError::stale_state(
                format!(
                    "未跟踪路径 '{display_label}' 不在当前已发布快照范围内，请刷新仓库状态后重新确认"
                ),
                None,
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        };
        if entry.worktree_status != FileChangeStatus::Untracked {
            return Err(AppError::stale_state(
                format!(
                    "路径 '{display_label}' 在已发布快照中不是未跟踪条目，请刷新仓库状态后重新确认"
                ),
                None,
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        }

        let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
            canonical_worktree_root,
            &item.rel_path,
            cancel,
        )?;
        if let Some(pub_fp) = published_targets.get(&canonical_repo_path) {
            if pub_fp != &live_fp {
                return Err(AppError::stale_state(
                    format!(
                        "未跟踪文件 '{display_label}' 在快照发布后已被外部修改，请刷新仓库状态后重新确认"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
        }
        // P1-R6-01：所有已扫描与未扫描未跟踪文件均登记准备代次
        prepared_worktree_targets.insert(canonical_repo_path.clone(), live_fp);

        expected_targets.push(DiscardExpectedTarget {
            repo_path: canonical_repo_path,
            kind: bound_leaf.kind,
            content_sha256: bound_leaf.content_sha256,
            byte_len: bound_leaf.byte_len,
            identity_token: bound_leaf.identity.map(format_identity_token),
            directory_entries: None,
            preparation_token: String::new(),
        });
    }

    Ok(PreparedDiscardResult {
        expected_targets,
        prepared_worktree_targets,
        tracked_blobs_to_verify,
    })
}

/// 纯只读准备文件 Discard 确认数据（默认捕获当前活动会话令牌，供测试或直接调用）
pub async fn prepare_discard_files(
    handle: &RepoHandle,
    request: PrepareDiscardFilesRequest,
    cancel: Option<&CancellationToken>,
) -> Result<PrepareDiscardFilesResponse, AppError> {
    let session_token = handle.session_token();
    prepare_discard_files_for_session(handle, &session_token, request, cancel).await
}

/// 在已捕获的不可变仓库会话令牌约束下，纯只读按需计算 `repo_discard_files` 所需的确认目标数据与版本号（P1-R3-05 / P2-R3-02）：
/// - 绝不修改工作区、Index 或废纸篓，不占用写锁；
/// - 按请求路径实时按需计算并登记同版本确认基线，不受扫描指纹表 16,384 条上限截断影响；
/// - 任何会话关闭、仓库身份漂移、Index 变化或已发布基线漂移均 fail-closed 返回 `StaleState`。
pub async fn prepare_discard_files_for_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: PrepareDiscardFilesRequest,
    cancel: Option<&CancellationToken>,
) -> Result<PrepareDiscardFilesResponse, AppError> {
    verify_request_repo_id(handle, &request.repo_id)?;
    validate_prepare_discard_files_request(&request)?;

    if cancel.is_some_and(CancellationToken::is_cancelled) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::cancelled(
            None,
            "准备文件 Discard 确认数据已取消",
            Some(cur_state),
            Some(cur_index),
        ));
    }

    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{}'（代次 {}）已关闭，已拒绝准备文件 Discard 确认数据",
                request.repo_id,
                session_token.session_generation()
            ),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    if handle.needs_recovery() {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            "仓库当前处于待恢复状态，请先刷新仓库快照后再准备 Discard 确认数据",
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    handle.verify_live_worktree_identity_async(None).await?;

    let snapshot = handle.latest_snapshot();
    // P2-R5-03：仅取只读 Arc 已发布指纹表，避免预览阶段无意义克隆整张按需准备表
    let (state_version, index_version, published_targets) =
        handle.latest_published_worktree_targets();
    let expected_index_fp = handle.latest_index_fingerprint();
    if snapshot.state_version != state_version || snapshot.index_version != index_version {
        return Err(AppError::stale_state(
            "仓库快照版本正在更新，请稍后重试准备 Discard 确认数据",
            None,
            Some(state_version),
            Some(index_version),
        ));
    }

    let validated_paths =
        validate_write_repo_paths_async(handle.worktree_root(), &request.paths).await?;

    // 只读复核磁盘 `.git/index` 尚未偏离已发布快照
    let git_dir_for_fp = handle.git_dir().to_path_buf();
    let live_index_fp =
        tokio::task::spawn_blocking(move || reader::compute_index_fingerprint(&git_dir_for_fp))
            .await
            .map_err(|err| AppError::internal_error(format!("复核索引指纹任务失败: {err}")))??;
    if !live_index_fp.content_equals(&expected_index_fp) {
        return Err(AppError::stale_state(
            "仓库索引在快照发布后已发生外部变动，请先刷新仓库状态后再准备 Discard 确认数据",
            None,
            Some(state_version),
            Some(index_version),
        ));
    }

    let extra_envs = handle.git_env_overrides();
    let runner = ProcessRunner::new(handle.env_state().clone()).with_extra_envs(extra_envs.clone());
    let view = read_discard_authoritative_view_readonly(
        &runner,
        handle.worktree_root(),
        handle.git_dir(),
        handle.common_dir(),
        &extra_envs,
        cancel,
        "prepare-discard",
    )
    .await?;

    let wt_for_build = handle.worktree_root().to_path_buf();
    let cancel_for_build = cancel.cloned();
    let prepared = tokio::task::spawn_blocking(move || {
        build_prepared_discard_targets_sync(
            &wt_for_build,
            validated_paths,
            &snapshot,
            &published_targets,
            &view,
            cancel_for_build.as_ref(),
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("按需计算 Discard 确认目标任务失败: {err}"))
    })??;

    // 同步核验已跟踪目标对应的 Index blob 可恢复，与正式写路径口径保持一致
    for (blob_oid, display_label) in &prepared.tracked_blobs_to_verify {
        verify_index_blob_recoverable_readonly(
            &runner,
            handle.worktree_root(),
            handle.git_dir(),
            handle.common_dir(),
            &extra_envs,
            blob_oid,
            display_label,
            cancel,
            "prepare-discard",
        )
        .await?;
    }

    // P1-R5-03 / P1-R6-01：为本次预览的全部目标（含已扫描与未扫描目标、混合批次）统一登记准备基线并签发唯一不可复用准备代次凭据，
    // 彻底杜绝同版本连续预览或 LRU 淘汰后的旧确认重放。
    let mut expected_targets = prepared.expected_targets;
    let prep_token = handle.register_prepared_worktree_targets(
        session_token.session_generation(),
        state_version,
        index_version,
        prepared.prepared_worktree_targets,
    )?;
    for target in &mut expected_targets {
        target.preparation_token = prep_token.clone();
    }

    // 返回前复核会话活跃性、仓库实时身份与版本号仍与本次准备严格一致
    if session_token.is_closed() || !handle.is_session_token_current(session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            "仓库会话在准备 Discard 确认数据期间已关闭",
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }
    handle.verify_live_worktree_identity_async(None).await?;
    let (after_state, after_index) = handle.current_versions();
    if after_state != state_version || after_index != index_version {
        return Err(AppError::stale_state(
            "仓库状态在准备 Discard 确认数据期间已更新，请刷新后重新准备",
            None,
            Some(after_state),
            Some(after_index),
        ));
    }

    Ok(PrepareDiscardFilesResponse {
        repo_id: request.repo_id,
        state_version,
        index_version,
        expected_targets,
    })
}
