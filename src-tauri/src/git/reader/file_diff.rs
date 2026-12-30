//! 文件 Diff 主流程与缓存响应组装。

use super::{
    attach_fresh_image_preview_leases, bind_source_anchor, build_cached_from_parsed,
    build_cached_from_untracked, build_response_from_cached,
    check_raw_entry_content_changed_unfiltered, check_tracked_numstat_changed_unfiltered,
    detect_image_format_by_extension_bytes, ensure_not_git_admin_path, evict_diff_caches_for_path,
    fetch_tracked_file_diff_payload, fetch_tracked_raw_diff_entries, format_git_diff_path,
    format_repo_and_display_path, get_cached_file_diff, insert_cached_file_diff,
    is_non_regular_mode_pair, make_stale_state_error, parse_single_file_unified_diff,
    probe_and_verify_live_source_anchor, probe_and_verify_live_source_anchor_internal,
    probe_binary_byte_size_readonly, read_commit_file_diff_with_env_internal,
    read_tracked_image_sides, read_untracked_structured_diff_direct, read_worktree_image_source,
    record_diff_verified_worktree_target, try_build_cached_image_diff,
    validate_and_resolve_repo_path, validate_diff_request_versions, validate_repo_path_syntax,
    verify_active_repo_session, verify_bound_source_anchor,
    verify_live_repo_paths_match_handle_async, verify_live_repo_paths_match_handle_sync,
    CachedFileDiff, CachedFileDiffPayload, DiffFingerprintPayload, DiffSessionCacheKey,
    DiffSourceAnchorKey, GitRepoBinding, ImageDiffBuildInput, LiveAnchorProbeCtx,
    LiveDiffTargetAnchor, ParsedUnifiedDiff, PostReadHook, RawDiffBasis, TrackedDiffFetchCtx,
    TrackedImageReadCtx, TrackedRawDiffEntry, WorktreeTargetFingerprint,
};
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::validate_commit_diff_request;
use crate::ipc::AppError;
use crate::ipc::DiffBasis;
use crate::ipc::DiffKind;
use crate::ipc::DiffRequest;
use crate::ipc::DiffResponse;
use crate::ipc::FileChangeStatus;
use crate::repo_manager::RepoHandle;
use std::sync::Arc;

pub(super) async fn read_file_diff_with_env_internal(
    handle: &RepoHandle,
    request: DiffRequest,
    env_state: &EnvFixState,
    mut after_last_async_read_hook: Option<PostReadHook>,
) -> Result<DiffResponse, AppError> {
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "diff read")?;

    let snapshot = handle.latest_snapshot();
    let fixed = handle.latest_fixed_index_snapshot();
    let (cur_state, cur_index) = handle.current_versions();

    if request.repo_id.trim().is_empty() || request.repo_id != snapshot.repo_id {
        return Err(AppError::invalid_input(format!(
            "Repository id mismatch: requested '{}', handle has '{}'",
            request.repo_id, snapshot.repo_id
        )));
    }

    // Commit 基准先执行冻结参数契约校验（缺失 commitOid 等参数错误返回 InvalidInput）
    if request.basis == DiffBasis::Commit {
        validate_commit_diff_request(&request)?;
    }

    // 先做纯内存词法安全校验与 `.git` 管理目录阻断，提前拦截空路径、绝对路径、盘符前缀、`..` 穿越与 `.git/`
    let (raw_syntax_bytes, rel_path) = validate_repo_path_syntax(&request.repo_path)?;
    ensure_not_git_admin_path(&raw_syntax_bytes)?;

    if request.hunk_index.is_none() && request.chunk_index.is_some_and(|ci| ci > 0) {
        return Err(AppError::invalid_input(
            "chunk_index requires hunk_index to be specified when non-zero",
        ));
    }

    // P1-13：Staged / Unstaged / Commit 统一复用版本一致性校验，严禁在版本校验前分流
    validate_diff_request_versions(handle, &snapshot, cur_state, cur_index, &request)?;

    if request.basis == DiffBasis::Commit {
        return read_commit_file_diff_with_env_internal(
            handle,
            &session_token,
            &snapshot,
            &fixed,
            request,
            raw_syntax_bytes,
            rel_path,
            env_state,
            after_last_async_read_hook,
        )
        .await;
    }

    let raw_basis = match request.basis {
        DiffBasis::Staged => RawDiffBasis::Staged,
        DiffBasis::Unstaged => RawDiffBasis::Unstaged,
        DiffBasis::Commit => unreachable!("Commit basis handled above"),
    };

    // 校验目标路径不穿过符号链接父目录且不逃出工作区（同时校验实时仓库规范身份）
    let expected_wt = handle.worktree_root().to_path_buf();
    let expected_git = handle.git_dir().to_path_buf();
    let expected_common = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let repo_id_owned = snapshot.repo_id.clone();
    let repo_path_owned = request.repo_path.clone();
    let validated = tokio::task::spawn_blocking(move || {
        let (_paths, canon_wt, _canon_git, _canon_common) =
            verify_live_repo_paths_match_handle_sync(
                &expected_wt,
                &expected_git,
                &expected_common,
                expected_linked,
                &repo_id_owned,
                (cur_state, cur_index),
            )?;
        validate_and_resolve_repo_path(&canon_wt, &repo_path_owned)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining diff path validation: {err}"))
    })??;

    let (canonical_repo_path, display_path) = format_repo_and_display_path(&validated.raw_bytes);
    let target_git_path = format_git_diff_path(&validated.raw_bytes);

    // P1-04：按当前快照的可往返路径标识精确校验目标范围（拒绝目录、被忽略的未跟踪文件、快照外未跟踪文件；保留已跟踪忽略文件）
    let in_fixed_index = fixed
        .entries
        .iter()
        .any(|entry| entry.repo_path == canonical_repo_path);
    let snapshot_entry = snapshot
        .files
        .iter()
        .find(|entry| entry.repo_path == canonical_repo_path);
    if !in_fixed_index && snapshot_entry.is_none() {
        return Err(AppError::invalid_input(format!(
            "Target path '{}' is not within the tracked or snapshot-scoped changed/untracked file set",
            request.repo_path
        )));
    }
    let is_snapshot_untracked = !in_fixed_index
        && snapshot_entry.is_some_and(|entry| entry.worktree_status == FileChangeStatus::Untracked);

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let anchor_probe_ctx = LiveAnchorProbeCtx {
        handle,
        runner: &runner,
        snapshot: &snapshot,
        fixed: &fixed,
        validated: &validated,
        canonical_repo_path: &canonical_repo_path,
        basis: raw_basis,
        cancel: None,
    };

    // P1-05 读前实时来源一致性校验：核对规范 git_dir、HEAD、.git/index 指纹与目标文件来源
    let (paths, before_anchor) = probe_and_verify_live_source_anchor(&anchor_probe_ctx).await?;

    let anchor_key = DiffSourceAnchorKey {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.clone(),
        basis: raw_basis,
    };
    if !verify_bound_source_anchor(&anchor_key, &before_anchor) {
        evict_diff_caches_for_path(
            &snapshot.repo_id,
            snapshot.state_version,
            snapshot.index_version,
            &canonical_repo_path,
            raw_basis,
        );
        return Err(make_stale_state_error(
            handle,
            format!(
                "Diff source changed since initial summary for '{}' at version (state={}, index={})",
                request.repo_path, snapshot.state_version, snapshot.index_version
            ),
        ));
    }

    let cache_key = DiffSessionCacheKey {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.clone(),
        basis: raw_basis,
        ignore_whitespace: request.ignore_whitespace,
    };

    // P1-08：命中同来源缓存时复用解析产物与共享图片字节，并在所有校验通过后为本次消费签发独立租约句柄
    if let Some(cached) = get_cached_file_diff(&cache_key) {
        if cached.source_anchor != before_anchor {
            evict_diff_caches_for_path(
                &snapshot.repo_id,
                snapshot.state_version,
                snapshot.index_version,
                &canonical_repo_path,
                raw_basis,
            );
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Cached diff source drifted for '{}'; refresh repository snapshot before retrying",
                    request.repo_path
                ),
            ));
        }

        let needs_post_disk_recheck = matches!(
            cached.payload,
            CachedFileDiffPayload::OversizedUntracked { .. }
        ) && request.hunk_index.is_some();
        let mut response = build_response_from_cached(&cached, &snapshot, &request, handle).await?;
        if needs_post_disk_recheck {
            let (_after_paths, after_anchor) = probe_and_verify_live_source_anchor_internal(
                &anchor_probe_ctx,
                after_last_async_read_hook.take(),
            )
            .await?;
            if after_anchor != before_anchor {
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Target source changed while reading diff chunk for '{}'",
                        request.repo_path
                    ),
                ));
            }
        } else {
            if let Some(hook) = after_last_async_read_hook.take() {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining cached diff post-read test hook: {err}"
                    ))
                })?;
            }
            // 即使命中内存缓存也在返回前按冻结规范身份复核工作区 `.git`，防止目录/指针漂移后继续返回旧仓数据
            verify_live_repo_paths_match_handle_async(handle, &snapshot.repo_id).await?;
        }
        let (after_state, after_index) = handle.current_versions();
        if after_state != snapshot.state_version || after_index != snapshot.index_version {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository state changed while reading diff for '{}': requested (state={}, index={}), current (state={}, index={})",
                    request.repo_path,
                    request.state_version,
                    request.index_version,
                    after_state,
                    after_index,
                ),
            ));
        }
        verify_active_repo_session(handle, &session_token, "cached diff read")?;
        // P1-R4-02：缓存命中且全部校验通过后同样确保按需登记已核验工作区目标指纹
        if let LiveDiffTargetAnchor::Unstaged(ref wt_fp) = before_anchor.target {
            if !record_diff_verified_worktree_target(
                &snapshot,
                &fixed,
                session_token.session_generation(),
                &before_anchor.canonical_worktree_root,
                &before_anchor.canonical_git_dir,
                &canonical_repo_path,
                wt_fp.clone(),
            ) {
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Worktree target fingerprint drifted for '{}' at version (state={}, index={}); refresh repository snapshot before retrying",
                        request.repo_path, snapshot.state_version, snapshot.index_version
                    ),
                ));
            }
        }
        // P1-R5-10：来源锚点可能因 256 容量淘汰而先于解析缓存失效；缓存命中并完成全部来源/版本/会话核验后必须同步重绑锚点，确保后续 Hunk 写入可用
        bind_source_anchor(anchor_key, before_anchor);
        // 所有来源、版本与活跃会话复核全部通过后，为本次消费方签发独立图片预览租约（P1-07 / P1-08）
        attach_fresh_image_preview_leases(
            &cached,
            handle,
            &session_token,
            &snapshot,
            &mut response,
        );
        verify_active_repo_session(handle, &session_token, "cached diff read")?;
        return Ok(response);
    }

    // 缓存未命中：按分支构造结构化 Diff（未跟踪文件先按扩展名+魔数双重校验识别图片，再回落直构文本/二进制）
    let built_cached = if raw_basis == RawDiffBasis::Unstaged && is_snapshot_untracked {
        let maybe_ext_fmt = detect_image_format_by_extension_bytes(&validated.raw_bytes);
        let maybe_image_cached = if let Some(expected_fmt) = maybe_ext_fmt {
            let wt_owned = before_anchor.canonical_worktree_root.clone();
            let rel_owned = validated.rel_path.clone();
            let snapshot_cloned = snapshot.clone();
            let request_cloned = request.clone();
            let canonical_repo_path_cloned = canonical_repo_path.clone();
            let display_path_cloned = display_path.clone();
            let anchor_cloned = before_anchor.clone();
            let target_git_path_cloned = target_git_path.clone();
            tokio::task::spawn_blocking(move || -> Result<Option<CachedFileDiff>, AppError> {
                let Some((mode, source)) = read_worktree_image_source(&wt_owned, &rel_owned, None)?
                else {
                    return Ok(None);
                };
                let mode_str = format!("{mode:06o}");
                Ok(try_build_cached_image_diff(ImageDiffBuildInput {
                    snapshot: &snapshot_cloned,
                    request: &request_cloned,
                    canonical_repo_path: canonical_repo_path_cloned,
                    display_path: display_path_cloned,
                    source_anchor: anchor_cloned,
                    expected_format: expected_fmt,
                    old_source: None,
                    new_source: Some(source),
                    old_mode: None,
                    new_mode: Some(mode_str),
                    old_path: None,
                    new_path: Some(target_git_path_cloned),
                }))
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining untracked image read/audit task: {err}"
                ))
            })??
        } else {
            None
        };

        if let Some(image_cached) = maybe_image_cached {
            image_cached
        } else {
            let wt_owned = before_anchor.canonical_worktree_root.clone();
            let rel_owned = validated.rel_path.clone();
            let untracked = tokio::task::spawn_blocking(move || {
                read_untracked_structured_diff_direct(&wt_owned, &rel_owned, None)
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining direct untracked diff build task: {err}"
                ))
            })??;

            build_cached_from_untracked(
                &snapshot,
                &request,
                canonical_repo_path.clone(),
                display_path,
                &target_git_path,
                before_anchor.clone(),
                untracked,
            )
        }
    } else if raw_basis == RawDiffBasis::Unstaged && !in_fixed_index {
        // 暂存删除且快照认定工作区不存在（非未跟踪）：校验工作区仍为缺失状态，若外部重新创建则报 StaleState
        if !matches!(
            before_anchor.target,
            LiveDiffTargetAnchor::Unstaged(WorktreeTargetFingerprint::Missing)
        ) {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Staged-deleted file '{}' reappeared in worktree after snapshot was captured",
                    request.repo_path
                ),
            ));
        }
        let empty_parsed = ParsedUnifiedDiff {
            kind: DiffKind::Text,
            old_mode: None,
            new_mode: None,
            old_path: None,
            new_path: None,
            hunks: Vec::new(),
            binary_notice: None,
        };
        build_cached_from_parsed(
            &snapshot,
            &request,
            canonical_repo_path.clone(),
            display_path,
            before_anchor.clone(),
            empty_parsed,
            None,
            DiffFingerprintPayload::RawDiffBytes(Vec::new()),
        )
    } else {
        let repo_binding = GitRepoBinding::from_handle(handle);
        let fetch_ctx = TrackedDiffFetchCtx {
            runner: &runner,
            paths: &paths,
            binding: &repo_binding,
            snapshot: &snapshot,
            validated: &validated,
            canonical_repo_path: &canonical_repo_path,
            cancel: None,
        };

        // P1-06 / P1-09 / P1-10：在完整拉取文本 git diff 前，先执行极轻量 `--raw -z`（不含 `-w`，保留原始路径字节、mode 与原始 blob OID）
        let raw_entries = fetch_tracked_raw_diff_entries(&fetch_ctx, raw_basis).await?;
        let matching_raw_entries: Vec<&TrackedRawDiffEntry> = raw_entries
            .iter()
            .filter(|entry| {
                entry.new_encoded_path == canonical_repo_path
                    || entry.old_encoded_path == canonical_repo_path
            })
            .collect();

        // 若快照认定目标文件在工作区未修改，而实时 Unstaged `--raw` 非空，说明工作区已被外部修改
        let snapshot_worktree_unmodified = snapshot_entry
            .is_none_or(|entry| entry.worktree_status == FileChangeStatus::Unmodified);
        if raw_basis == RawDiffBasis::Unstaged
            && snapshot_worktree_unmodified
            && !matching_raw_entries.is_empty()
        {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Tracked file '{}' was modified externally in worktree after snapshot was captured",
                    request.repo_path
                ),
            ));
        }

        // 仅当匹配单条普通文件记录（排除 TypeChange 双区段与 symlink/submodule 特殊 mode）时，启用前置图片与纯元数据分流（P1-06）
        let single_raw_entry = if matching_raw_entries.len() == 1 {
            let entry = matching_raw_entries[0];
            if entry.status_code != b'T'
                && !is_non_regular_mode_pair(entry.old_mode.as_deref(), entry.new_mode.as_deref())
            {
                Some(entry)
            } else {
                None
            }
        } else {
            None
        };

        let mut pre_resolved_cached: Option<CachedFileDiff> = None;
        let mut unfiltered_content_changed_cache: Option<bool> = None;

        if let Some(raw_entry) = single_raw_entry {
            let mode_changed = raw_entry.old_mode.is_some()
                && raw_entry.new_mode.is_some()
                && raw_entry.old_mode != raw_entry.new_mode;
            let path_changed = raw_entry.status_code == b'R'
                && raw_entry.old_path_bytes != raw_entry.new_path_bytes;
            let candidate_img_fmt = detect_image_format_by_extension_bytes(&validated.raw_bytes)
                .or_else(|| detect_image_format_by_extension_bytes(&raw_entry.old_path_bytes));

            // P1-07：对所有普通文件（文本/图片/二进制），只要发生改名、权限变更或命中候选图片格式，
            // 均先基于未过滤原始 OID/字节核对内容是否真正变化：
            // - 同 blob 纯改名或“同时改名 + chmod”复合纯元数据 -> RenameOnly（同时保留双侧路径与双侧 Mode，不误入空文本或二进制，不伪造文本 patch）；
            // - 同 blob 仅改权限 -> ModeOnly；
            // - 内容确实变化且为候选图片 -> 有界流式读取双侧并审计。
            if mode_changed || path_changed || candidate_img_fmt.is_some() {
                let content_changed =
                    check_raw_entry_content_changed_unfiltered(&fetch_ctx, raw_basis, raw_entry)
                        .await?;
                unfiltered_content_changed_cache = Some(content_changed);

                if !content_changed && path_changed {
                    let rename_or_compound = ParsedUnifiedDiff {
                        kind: DiffKind::RenameOnly,
                        old_mode: raw_entry.old_mode.clone(),
                        new_mode: raw_entry.new_mode.clone(),
                        old_path: Some(format_git_diff_path(&raw_entry.old_path_bytes)),
                        new_path: Some(format_git_diff_path(&raw_entry.new_path_bytes)),
                        hunks: Vec::new(),
                        binary_notice: None,
                    };
                    pre_resolved_cached = Some(build_cached_from_parsed(
                        &snapshot,
                        &request,
                        canonical_repo_path.clone(),
                        display_path.clone(),
                        before_anchor.clone(),
                        rename_or_compound,
                        None,
                        DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                    ));
                } else if !content_changed && mode_changed {
                    let meta_path = Some(format_git_diff_path(&raw_entry.new_path_bytes));
                    let mode_only = ParsedUnifiedDiff {
                        kind: DiffKind::ModeOnly,
                        old_mode: raw_entry.old_mode.clone(),
                        new_mode: raw_entry.new_mode.clone(),
                        old_path: meta_path.clone(),
                        new_path: meta_path,
                        hunks: Vec::new(),
                        binary_notice: None,
                    };
                    pre_resolved_cached = Some(build_cached_from_parsed(
                        &snapshot,
                        &request,
                        canonical_repo_path.clone(),
                        display_path.clone(),
                        before_anchor.clone(),
                        mode_only,
                        None,
                        DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                    ));
                } else if content_changed {
                    if let Some(expected_fmt) = candidate_img_fmt {
                        // P1-06：确认存在内容变更的候选图片，直接在完整文本 diff 前按有界流式方式读取双侧并评估
                        let image_ctx = TrackedImageReadCtx {
                            runner: &runner,
                            binding: &repo_binding,
                            snapshot: &snapshot,
                            fixed: &fixed,
                            validated: &validated,
                            canonical_repo_path: &canonical_repo_path,
                            snapshot_entry,
                            raw_entry: Some(raw_entry),
                            basis: raw_basis,
                            cancel: None,
                        };
                        let (old_source, new_source) = read_tracked_image_sides(&image_ctx).await?;
                        let old_path_meta = if raw_entry.status_code == b'A' {
                            None
                        } else {
                            Some(format_git_diff_path(&raw_entry.old_path_bytes))
                        };
                        let new_path_meta = if raw_entry.status_code == b'D' {
                            None
                        } else {
                            Some(format_git_diff_path(&raw_entry.new_path_bytes))
                        };

                        let snapshot_cloned = snapshot.clone();
                        let request_cloned = request.clone();
                        let canonical_repo_path_cloned = canonical_repo_path.clone();
                        let display_path_cloned = display_path.clone();
                        let anchor_cloned = before_anchor.clone();
                        let old_mode_cloned = raw_entry.old_mode.clone();
                        let new_mode_cloned = raw_entry.new_mode.clone();

                        pre_resolved_cached = tokio::task::spawn_blocking(move || {
                            try_build_cached_image_diff(ImageDiffBuildInput {
                                snapshot: &snapshot_cloned,
                                request: &request_cloned,
                                canonical_repo_path: canonical_repo_path_cloned,
                                display_path: display_path_cloned,
                                source_anchor: anchor_cloned,
                                expected_format: expected_fmt,
                                old_source,
                                new_source,
                                old_mode: old_mode_cloned,
                                new_mode: new_mode_cloned,
                                old_path: old_path_meta,
                                new_path: new_path_meta,
                            })
                        })
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining tracked image audit task: {err}"
                            ))
                        })?;
                    }
                }
            }
        }

        if let Some(resolved) = pre_resolved_cached {
            resolved
        } else {
            let raw_bytes =
                fetch_tracked_file_diff_payload(&fetch_ctx, raw_basis, request.ignore_whitespace)
                    .await?;

            if raw_basis == RawDiffBasis::Unstaged
                && snapshot_worktree_unmodified
                && !raw_bytes.is_empty()
            {
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Tracked file '{}' was modified externally in worktree after snapshot was captured",
                        request.repo_path
                    ),
                ));
            }

            let mut parsed = parse_single_file_unified_diff(&raw_bytes, &target_git_path, false);

            // P1-09：忽略空白仅作用于显示层；先核对原始 blob OID 与未过滤内容是否真正一致，
            // 若真实内容存在差异（如混合 Mode/Rename + 缩进空白改动），严禁误归类为 ModeOnly / RenameOnly
            if request.ignore_whitespace
                && matches!(parsed.kind, DiffKind::ModeOnly | DiffKind::RenameOnly)
            {
                let content_actually_changed = match unfiltered_content_changed_cache {
                    Some(v) => v,
                    None => match single_raw_entry {
                        Some(raw_entry) => {
                            check_raw_entry_content_changed_unfiltered(
                                &fetch_ctx, raw_basis, raw_entry,
                            )
                            .await?
                        }
                        None => {
                            check_tracked_numstat_changed_unfiltered(&fetch_ctx, raw_basis).await?
                        }
                    },
                };
                if content_actually_changed {
                    parsed.kind = DiffKind::Text;
                }
            }

            // 纯重命名在 Git 输出中不含 mode 行，尽量从 Index 补齐一致的 old_mode / new_mode 元数据
            if parsed.kind == DiffKind::RenameOnly
                && parsed.old_mode.is_none()
                && parsed.new_mode.is_none()
            {
                if let Some(entry) = fixed
                    .entries
                    .iter()
                    .find(|item| item.stage == 0 && item.repo_path == canonical_repo_path)
                {
                    let mode_str = format!("{:06o}", entry.mode);
                    parsed.old_mode = Some(mode_str.clone());
                    parsed.new_mode = Some(mode_str);
                }
            }

            let known_binary_bytes = if parsed.kind == DiffKind::Binary {
                probe_binary_byte_size_readonly(
                    &runner,
                    &repo_binding,
                    &snapshot,
                    &fixed,
                    &validated,
                    &canonical_repo_path,
                    raw_basis,
                )
                .await
            } else {
                None
            };

            build_cached_from_parsed(
                &snapshot,
                &request,
                canonical_repo_path.clone(),
                display_path,
                before_anchor.clone(),
                parsed,
                known_binary_bytes,
                DiffFingerprintPayload::RawDiffBytes(raw_bytes),
            )
        }
    };

    let cached_arc = Arc::new(built_cached);
    let mut response = build_response_from_cached(&cached_arc, &snapshot, &request, handle).await?;

    // P1-05 / P1-01 读后二次实时来源一致性校验 + 最终规范身份复核（严格位于最后一次异步读取之后）+ 内存版本号复核
    let (_after_paths, after_anchor) = probe_and_verify_live_source_anchor_internal(
        &anchor_probe_ctx,
        after_last_async_read_hook.take(),
    )
    .await?;
    if after_anchor != before_anchor {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository or target source changed while reading diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let (after_state, after_index) = handle.current_versions();
    if after_state != snapshot.state_version || after_index != snapshot.index_version {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository state changed while reading diff for '{}': requested (state={}, index={}), current (state={}, index={})",
                request.repo_path,
                request.state_version,
                request.index_version,
                after_state,
                after_index,
            ),
        ));
    }
    verify_active_repo_session(handle, &session_token, "diff read")?;

    // P1-R4-02：读前读后来源、版本与活跃会话均复核通过后，按需登记经正式 Diff 验证的目标工作区指纹（解除 16,384 扫描缓存上限卡死 Hunk 写入）
    if let LiveDiffTargetAnchor::Unstaged(ref wt_fp) = before_anchor.target {
        if !record_diff_verified_worktree_target(
            &snapshot,
            &fixed,
            session_token.session_generation(),
            &before_anchor.canonical_worktree_root,
            &before_anchor.canonical_git_dir,
            &canonical_repo_path,
            wt_fp.clone(),
        ) {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Worktree target fingerprint drifted for '{}' at version (state={}, index={}); refresh repository snapshot before retrying",
                    request.repo_path, snapshot.state_version, snapshot.index_version
                ),
            ));
        }
    }

    // 读前读后来源、版本与活跃会话均复核通过后，再绑定会话锚点、写入缓存并签发图片预览租约句柄（P1-07 / P1-08）
    bind_source_anchor(anchor_key, before_anchor);
    insert_cached_file_diff(cache_key, Arc::clone(&cached_arc));
    attach_fresh_image_preview_leases(
        &cached_arc,
        handle,
        &session_token,
        &snapshot,
        &mut response,
    );
    verify_active_repo_session(handle, &session_token, "diff read")?;

    Ok(response)
}
