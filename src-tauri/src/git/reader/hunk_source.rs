//! 写队列内单文件原始 Diff 来源重验与指纹重算（与 `file_diff.rs` 完全同源）

use super::hunk_anchor::{
    capture_hunk_write_source_anchor, is_path_intent_to_add,
    resolve_untracked_stage_equivalent_bytes, verify_cached_source_anchors_for_hunk,
    verify_untracked_path_live_visible, HunkWriteSourceAnchor,
};
use super::hunk_conversion::verify_tracked_discard_conversion_roundtrip_safe;
use super::{
    check_raw_entry_content_changed_unfiltered, check_tracked_numstat_changed_unfiltered,
    compute_diff_source_fingerprint, detect_image_format_by_extension_bytes,
    ensure_not_git_admin_path, fetch_tracked_file_diff_payload, fetch_tracked_raw_diff_entries,
    format_git_diff_path, format_repo_and_display_path, is_non_regular_mode_pair,
    is_path_tracked_in_index, parse_single_file_unified_diff, read_tracked_image_sides,
    read_untracked_structured_diff_direct, read_worktree_image_source, try_build_cached_image_diff,
    validate_and_resolve_repo_path, CachedFileDiff, CachedFileDiffPayload, DiffFingerprintMeta,
    DiffFingerprintPayload, FixedIndexSnapshot, GitRepoBinding, ImageDiffBuildInput,
    LiveDiffSourceAnchor, LiveDiffTargetAnchor, RawDiffBasis, TrackedDiffFetchCtx,
    TrackedImageReadCtx, TrackedRawDiffEntry, UntrackedDirectOutcome, WorktreeTargetFingerprint,
};
use crate::env_fix::{CancellationToken, EnvFixState, ProcessRunner};
use crate::git::patcher::build_untracked_file_unified_diff;
use crate::git::state;
use crate::ipc::{AppError, DiffBasis, DiffKind, DiffRequest, HunkAction, RepoSnapshot};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;

/// 写前队列内重验单文件原始 Diff 来源的结果分类
#[allow(clippy::large_enum_variant)]
pub(crate) enum LiveHunkDiffSource {
    /// 目标文件在当前基准下已不存在或无任何差异
    MissingOrEmpty,
    /// 可用于 `patcher` 构造单 Hunk 补丁的原始文本 Diff
    Text {
        canonical_repo_path: String,
        source_fingerprint: String,
        raw_diff_bytes: Vec<u8>,
        is_untracked_file: bool,
        is_intent_to_add: bool,
        source_anchor: HunkWriteSourceAnchor,
    },
    /// 二进制、图片、纯权限变更、纯重命名或超大未跟踪文件等不支持文本 Hunk 局部写入的来源
    UnsupportedKind {
        source_fingerprint: String,
        reason: String,
    },
    /// 请求携带的来源指纹与开启 `ignoreWhitespace = true` 时计算出的指纹一致（忽略空白视图禁写）
    MatchesIgnoreWhitespaceView,
}

/// 写前重验单文件原始 Diff 来源的输入上下文
pub(crate) struct LiveHunkSourceCheckInput<'a> {
    pub(crate) worktree_root: &'a Path,
    pub(crate) git_dir: &'a Path,
    pub(crate) common_dir: &'a Path,
    pub(crate) is_linked_worktree: bool,
    pub(crate) env_state: &'a EnvFixState,
    pub(crate) extra_envs: &'a [(OsString, OsString)],
    pub(crate) snapshot: &'a RepoSnapshot,
    pub(crate) fixed: &'a FixedIndexSnapshot,
    pub(crate) session_generation: u64,
    pub(crate) published_worktree_targets: &'a HashMap<String, WorktreeTargetFingerprint>,
    pub(crate) repo_path: &'a str,
    pub(crate) basis: DiffBasis,
    pub(crate) action: HunkAction,
    pub(crate) expected_source_fingerprint: &'a str,
    pub(crate) cancel: Option<&'a CancellationToken>,
}

fn build_synthetic_diff_request(
    snapshot: &RepoSnapshot,
    repo_path: &str,
    basis: DiffBasis,
    ignore_whitespace: bool,
) -> DiffRequest {
    DiffRequest {
        repo_id: snapshot.repo_id.clone(),
        repo_path: repo_path.to_string(),
        basis,
        ignore_whitespace,
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        request_id: None,
        hunk_index: None,
        chunk_index: None,
        commit_oid: None,
        parent_oid: None,
    }
}

fn dummy_anchor_for_image_fp(
    binding: &GitRepoBinding,
    snapshot: &RepoSnapshot,
) -> LiveDiffSourceAnchor {
    LiveDiffSourceAnchor {
        canonical_worktree_root: binding.worktree_root.clone(),
        canonical_git_dir: binding.git_dir.clone(),
        canonical_common_dir: binding.common_dir.clone(),
        is_linked_worktree: binding.is_linked_worktree,
        head_kind: snapshot.head_kind,
        head_branch: snapshot.head_branch.clone(),
        head_oid: snapshot.head_oid.clone(),
        index_exists: false,
        index_byte_len: 0,
        index_content_hash: String::new(),
        target: LiveDiffTargetAnchor::Unstaged(WorktreeTargetFingerprint::Missing),
    }
}

/// 基于已构出的图片 `CachedFileDiff` 复用同源元信息重算 `ignoreWhitespace = true` 指纹（零字节拷贝）
fn compute_ws_image_fingerprint_from_cached(
    cached: &CachedFileDiff,
    snapshot: &RepoSnapshot,
    req_ws: &DiffRequest,
) -> String {
    let CachedFileDiffPayload::Image {
        old_side, new_side, ..
    } = &cached.payload
    else {
        return String::new();
    };
    let fp_meta = DiffFingerprintMeta {
        kind: DiffKind::Image,
        old_mode: cached.old_mode.as_deref(),
        new_mode: cached.new_mode.as_deref(),
        old_path: cached.old_path.as_deref(),
        new_path: cached.new_path.as_deref(),
    };
    let fp_payload = DiffFingerprintPayload::ImagePair {
        old_fingerprint: old_side.as_ref().map(|s| s.metadata.fingerprint.clone()),
        old_byte_size: old_side.as_ref().map_or(0, |s| s.metadata.byte_size),
        new_fingerprint: new_side.as_ref().map(|s| s.metadata.fingerprint.clone()),
        new_byte_size: new_side.as_ref().map_or(0, |s| s.metadata.byte_size),
    };
    compute_diff_source_fingerprint(
        snapshot,
        req_ws,
        &cached.canonical_repo_path,
        &fp_meta,
        &fp_payload,
    )
}

/// 在仓库串行写队列内实时重新读取指定文件的原始差异并按 `compute_diff_source_fingerprint` 同源算法重算指纹
pub(crate) async fn read_live_hunk_diff_source_for_write(
    input: LiveHunkSourceCheckInput<'_>,
) -> Result<LiveHunkDiffSource, AppError> {
    let raw_basis = match input.basis {
        DiffBasis::Unstaged => RawDiffBasis::Unstaged,
        DiffBasis::Staged => RawDiffBasis::Staged,
        DiffBasis::Commit => {
            return Err(AppError::invalid_input(
                "Commit 历史只读基准不支持执行 Hunk 局部写入操作",
            ));
        }
    };

    let wt_owned = input.worktree_root.to_path_buf();
    let repo_path_owned = input.repo_path.to_string();
    let validated = tokio::task::spawn_blocking(move || {
        let valid = validate_and_resolve_repo_path(&wt_owned, &repo_path_owned)?;
        ensure_not_git_admin_path(&valid.raw_bytes)?;
        Ok::<_, AppError>(valid)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("校验 Hunk 目标路径任务失败: {err}")))??;

    let (canonical_repo_path, display_path) = format_repo_and_display_path(&validated.raw_bytes);
    let target_git_path = format_git_diff_path(&validated.raw_bytes);

    let binding = GitRepoBinding {
        worktree_root: input.worktree_root.to_path_buf(),
        git_dir: input.git_dir.to_path_buf(),
        common_dir: input.common_dir.to_path_buf(),
        is_linked_worktree: input.is_linked_worktree,
    };
    let paths = state::RepoGitPaths {
        worktree_root: binding.worktree_root.clone(),
        git_dir: binding.git_dir.clone(),
        common_dir: binding.common_dir.clone(),
        is_linked_worktree: binding.is_linked_worktree,
    };
    let runner =
        ProcessRunner::new(input.env_state.clone()).with_extra_envs(input.extra_envs.to_vec());

    let req_raw = build_synthetic_diff_request(input.snapshot, input.repo_path, input.basis, false);
    let req_ws = build_synthetic_diff_request(input.snapshot, input.repo_path, input.basis, true);

    // P1-02：读前立即采集实时工作区全量原始字节、HEAD 与 Index 锚点（不受 Git 行尾归一化掩盖，绝不采样）
    let anchor_before = capture_hunk_write_source_anchor(
        &runner,
        &paths,
        &binding,
        &validated,
        &canonical_repo_path,
        raw_basis,
        input.cancel,
    )
    .await?;

    // 实时核实目标路径当前是否存在于 Index 中（区分未跟踪文件与已跟踪文件）
    let tracked_in_index = is_path_tracked_in_index(
        &runner,
        &binding,
        validated.os_path_spec.as_os_str(),
        input.cancel,
    )
    .await?;

    if raw_basis == RawDiffBasis::Unstaged && !tracked_in_index {
        // 未跟踪工作区文件：按与 `file_diff.rs` 完全一致的图片/文本/二进制分类重算来源指纹
        if let Some(expected_fmt) = detect_image_format_by_extension_bytes(&validated.raw_bytes) {
            let wt = binding.worktree_root.clone();
            let rel = validated.rel_path.clone();
            let snapshot_c = input.snapshot.clone();
            let req_raw_c = req_raw.clone();
            let req_ws_c = req_ws.clone();
            let canon_p = canonical_repo_path.clone();
            let disp_p = display_path.clone();
            let git_p = target_git_path.clone();
            let dummy_anchor = dummy_anchor_for_image_fp(&binding, input.snapshot);
            let cancel_img = input.cancel.cloned();

            let maybe_img_fps = tokio::task::spawn_blocking(move || {
                let Some((mode, source)) =
                    read_worktree_image_source(&wt, &rel, cancel_img.as_ref())?
                else {
                    return Ok::<Option<(String, String)>, AppError>(None);
                };
                let mode_str = format!("{mode:06o}");
                let built_raw = try_build_cached_image_diff(ImageDiffBuildInput {
                    snapshot: &snapshot_c,
                    request: &req_raw_c,
                    canonical_repo_path: canon_p,
                    display_path: disp_p,
                    source_anchor: dummy_anchor,
                    expected_format: expected_fmt,
                    old_source: None,
                    new_source: Some(source),
                    old_mode: None,
                    new_mode: Some(mode_str),
                    old_path: None,
                    new_path: Some(git_p),
                });
                let Some(cached_raw) = built_raw else {
                    return Ok(None);
                };
                let fp_ws =
                    compute_ws_image_fingerprint_from_cached(&cached_raw, &snapshot_c, &req_ws_c);
                Ok(Some((cached_raw.source_fingerprint, fp_ws)))
            })
            .await
            .map_err(|err| AppError::internal_error(format!("检测未跟踪图片失败: {err}")))??;

            if let Some((fp_raw, fp_ws)) = maybe_img_fps {
                if input.expected_source_fingerprint == fp_ws
                    && input.expected_source_fingerprint != fp_raw
                {
                    return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                }
                return Ok(LiveHunkDiffSource::UnsupportedKind {
                    source_fingerprint: fp_raw,
                    reason: "图片文件不支持文本 Hunk 局部写入，请改用文件级操作".to_string(),
                });
            }
        }

        let wt = binding.worktree_root.clone();
        let rel = validated.rel_path.clone();
        let cancel_owned = input.cancel.cloned();
        let untracked = tokio::task::spawn_blocking(move || {
            read_untracked_structured_diff_direct(&wt, &rel, cancel_owned.as_ref())
        })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!("读取未跟踪文件来源失败: {err}"))
                })??;

        return match untracked {
            UntrackedDirectOutcome::Missing => Ok(LiveHunkDiffSource::MissingOrEmpty),
            UntrackedDirectOutcome::Binary {
                mode,
                byte_len,
                content_hash,
            } => {
                let new_mode = format!("{mode:06o}");
                let fp_meta = DiffFingerprintMeta {
                    kind: DiffKind::Binary,
                    old_mode: None,
                    new_mode: Some(&new_mode),
                    old_path: None,
                    new_path: Some(&target_git_path),
                };
                let fp_payload = DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len: byte_len as u64,
                    sha256_hex: content_hash,
                };
                let fp_raw = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_raw,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                let fp_ws = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_ws,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                if input.expected_source_fingerprint == fp_ws
                    && input.expected_source_fingerprint != fp_raw
                {
                    return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                }
                Ok(LiveHunkDiffSource::UnsupportedKind {
                    source_fingerprint: fp_raw,
                    reason: "二进制文件不支持文本 Hunk 局部写入，请改用文件级操作".to_string(),
                })
            }
            UntrackedDirectOutcome::Text {
                mode,
                bytes,
                content_hash,
            } => {
                let new_mode = format!("{mode:06o}");
                let fp_meta = DiffFingerprintMeta {
                    kind: DiffKind::Text,
                    old_mode: None,
                    new_mode: Some(&new_mode),
                    old_path: None,
                    new_path: Some(&target_git_path),
                };
                let fp_payload = DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len: bytes.len() as u64,
                    sha256_hex: content_hash,
                };
                let fp_raw = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_raw,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                if fp_raw != input.expected_source_fingerprint {
                    let fp_ws = compute_diff_source_fingerprint(
                        input.snapshot,
                        &req_ws,
                        &canonical_repo_path,
                        &fp_meta,
                        &fp_payload,
                    );
                    if fp_ws == input.expected_source_fingerprint {
                        return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                    }
                    let raw_diff_bytes =
                        build_untracked_file_unified_diff(&validated.raw_bytes, mode, &bytes);
                    return Ok(LiveHunkDiffSource::Text {
                        canonical_repo_path,
                        source_fingerprint: fp_raw,
                        raw_diff_bytes,
                        is_untracked_file: true,
                        is_intent_to_add: false,
                        source_anchor: anchor_before,
                    });
                }

                // P1-02 / P1-R4-02：核验读取期间实时全量原始字节/HEAD/Index 锚点未漂移，且与已缓存来源锚点及已发布/Diff 按需验证基线一致
                verify_cached_source_anchors_for_hunk(
                    &binding,
                    input.snapshot,
                    input.fixed,
                    input.session_generation,
                    input.published_worktree_targets,
                    &validated,
                    &canonical_repo_path,
                    raw_basis,
                    &anchor_before,
                    input.cancel,
                )
                .await?;

                // P1-03 / P1-04 / P1-N02：仅在 Stage 构造新增补丁前核验实时可见性、解析与常规 `git add` 逐字节一致的 blob 字节及条目模式，并冻结转换规则锚点；
                // Discard 保留原始路径交由 patcher 明确拒绝（避免绕过废纸篓）
                let (patch_source_bytes, patch_entry_mode, conversion_anchor) =
                    if input.action == HunkAction::Stage {
                        verify_untracked_path_live_visible(
                            &runner,
                            &binding,
                            validated.os_path_spec.as_os_str(),
                            &canonical_repo_path,
                            input.cancel,
                        )
                        .await?;
                        let (eq_bytes, conv_anchor) = resolve_untracked_stage_equivalent_bytes(
                            &runner,
                            &binding,
                            validated.os_path_spec.as_os_str(),
                            mode,
                            &bytes,
                            input.cancel,
                        )
                        .await?;
                        let entry_mode = conv_anchor.expected_entry_mode;
                        (eq_bytes, entry_mode, Some(conv_anchor))
                    } else {
                        (bytes, mode, None)
                    };
                let mut anchor_after = capture_hunk_write_source_anchor(
                    &runner,
                    &paths,
                    &binding,
                    &validated,
                    &canonical_repo_path,
                    raw_basis,
                    input.cancel,
                )
                .await?;
                if anchor_after != anchor_before {
                    return Err(AppError::stale_state(
                        format!(
                            "未跟踪文件 '{}' 在校验来源期间发生外部变动，已拒绝写入，请刷新后重试",
                            input.repo_path
                        ),
                        None,
                        Some(input.snapshot.state_version),
                        Some(input.snapshot.index_version),
                    ));
                }
                anchor_after.untracked_stage_conversion = conversion_anchor;

                let raw_diff_bytes = build_untracked_file_unified_diff(
                    &validated.raw_bytes,
                    patch_entry_mode,
                    &patch_source_bytes,
                );
                Ok(LiveHunkDiffSource::Text {
                    canonical_repo_path,
                    source_fingerprint: fp_raw,
                    raw_diff_bytes,
                    is_untracked_file: true,
                    is_intent_to_add: false,
                    source_anchor: anchor_after,
                })
            }
            UntrackedDirectOutcome::OversizedText {
                mode,
                byte_len,
                content_hash,
                ..
            }
            | UntrackedDirectOutcome::GiantTextSummary {
                mode,
                byte_len,
                content_hash,
            } => {
                let new_mode = format!("{mode:06o}");
                let fp_meta = DiffFingerprintMeta {
                    kind: DiffKind::Text,
                    old_mode: None,
                    new_mode: Some(&new_mode),
                    old_path: None,
                    new_path: Some(&target_git_path),
                };
                let fp_payload = DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                };
                let fp_raw = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_raw,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                let fp_ws = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_ws,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                if input.expected_source_fingerprint == fp_ws
                    && input.expected_source_fingerprint != fp_raw
                {
                    return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                }
                Ok(LiveHunkDiffSource::UnsupportedKind {
                    source_fingerprint: fp_raw,
                    reason: "超大未跟踪文件不支持单块 Hunk 补丁构造，请改用文件级暂存操作"
                        .to_string(),
                })
            }
        };
    }

    // P0-02：直接读取 Index 条目 ce_flags 检测 CE_INTENT_TO_ADD（覆盖 assume-unchanged / skip-worktree 导致 diff 为空的组合）
    let tracked_is_intent_to_add = if raw_basis == RawDiffBasis::Unstaged {
        is_path_intent_to_add(
            &runner,
            &binding,
            validated.os_path_spec.as_os_str(),
            &canonical_repo_path,
            input.cancel,
        )
        .await?
    } else {
        false
    };
    if tracked_is_intent_to_add && input.action == HunkAction::Discard {
        return Err(AppError::invalid_input(format!(
            "目标文件 '{}' 是 git add -N（intent-to-add）占位条目，索引中无真实可恢复内容，已拒绝丢弃并保留工作区文件",
            input.repo_path
        )));
    }

    // 已跟踪文件（Staged 或 Unstaged）：先查 `--raw -z` 与前置纯元数据/图片分流，完全对齐 `file_diff.rs`
    let fetch_ctx = TrackedDiffFetchCtx {
        runner: &runner,
        paths: &paths,
        binding: &binding,
        snapshot: input.snapshot,
        validated: &validated,
        canonical_repo_path: &canonical_repo_path,
        cancel: input.cancel,
    };
    let snapshot_entry = input
        .snapshot
        .files
        .iter()
        .find(|entry| entry.repo_path == canonical_repo_path);

    let raw_entries = fetch_tracked_raw_diff_entries(&fetch_ctx, raw_basis).await?;
    let matching_raw_entries: Vec<&TrackedRawDiffEntry> = raw_entries
        .iter()
        .filter(|entry| {
            entry.new_encoded_path == canonical_repo_path
                || entry.old_encoded_path == canonical_repo_path
        })
        .collect();

    if matching_raw_entries.is_empty() {
        return Ok(LiveHunkDiffSource::MissingOrEmpty);
    }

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

    if let Some(raw_entry) = single_raw_entry {
        let mode_changed = raw_entry.old_mode.is_some()
            && raw_entry.new_mode.is_some()
            && raw_entry.old_mode != raw_entry.new_mode;
        let path_changed =
            raw_entry.status_code == b'R' && raw_entry.old_path_bytes != raw_entry.new_path_bytes;
        let candidate_img_fmt = detect_image_format_by_extension_bytes(&validated.raw_bytes)
            .or_else(|| detect_image_format_by_extension_bytes(&raw_entry.old_path_bytes));

        if mode_changed || path_changed || candidate_img_fmt.is_some() {
            let content_changed =
                check_raw_entry_content_changed_unfiltered(&fetch_ctx, raw_basis, raw_entry)
                    .await?;

            if !content_changed && path_changed {
                let old_p = format_git_diff_path(&raw_entry.old_path_bytes);
                let new_p = format_git_diff_path(&raw_entry.new_path_bytes);
                let fp_meta = DiffFingerprintMeta {
                    kind: DiffKind::RenameOnly,
                    old_mode: raw_entry.old_mode.as_deref(),
                    new_mode: raw_entry.new_mode.as_deref(),
                    old_path: Some(&old_p),
                    new_path: Some(&new_p),
                };
                let fp_payload = DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed());
                let fp_raw = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_raw,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                let fp_ws = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_ws,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                if input.expected_source_fingerprint == fp_ws
                    && input.expected_source_fingerprint != fp_raw
                {
                    return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                }
                return Ok(LiveHunkDiffSource::UnsupportedKind {
                    source_fingerprint: fp_raw,
                    reason: "纯重命名文件不包含文本 Hunk，请改用文件级操作".to_string(),
                });
            }

            if !content_changed && mode_changed {
                let meta_p = format_git_diff_path(&raw_entry.new_path_bytes);
                let fp_meta = DiffFingerprintMeta {
                    kind: DiffKind::ModeOnly,
                    old_mode: raw_entry.old_mode.as_deref(),
                    new_mode: raw_entry.new_mode.as_deref(),
                    old_path: Some(&meta_p),
                    new_path: Some(&meta_p),
                };
                let fp_payload = DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed());
                let fp_raw = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_raw,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                let fp_ws = compute_diff_source_fingerprint(
                    input.snapshot,
                    &req_ws,
                    &canonical_repo_path,
                    &fp_meta,
                    &fp_payload,
                );
                if input.expected_source_fingerprint == fp_ws
                    && input.expected_source_fingerprint != fp_raw
                {
                    return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                }
                return Ok(LiveHunkDiffSource::UnsupportedKind {
                    source_fingerprint: fp_raw,
                    reason: "纯文件权限变更不包含文本 Hunk，请改用文件级操作".to_string(),
                });
            }

            if content_changed {
                if let Some(expected_fmt) = candidate_img_fmt {
                    let image_ctx = TrackedImageReadCtx {
                        runner: &runner,
                        binding: &binding,
                        snapshot: input.snapshot,
                        fixed: input.fixed,
                        validated: &validated,
                        canonical_repo_path: &canonical_repo_path,
                        snapshot_entry,
                        raw_entry: Some(raw_entry),
                        basis: raw_basis,
                        cancel: input.cancel,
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
                    let snapshot_c = input.snapshot.clone();
                    let req_raw_c = req_raw.clone();
                    let req_ws_c = req_ws.clone();
                    let canon_p = canonical_repo_path.clone();
                    let disp_p = display_path.clone();
                    let dummy_anchor = dummy_anchor_for_image_fp(&binding, input.snapshot);
                    let old_m = raw_entry.old_mode.clone();
                    let new_m = raw_entry.new_mode.clone();

                    let maybe_img_fps = tokio::task::spawn_blocking(move || {
                        let built_raw = try_build_cached_image_diff(ImageDiffBuildInput {
                            snapshot: &snapshot_c,
                            request: &req_raw_c,
                            canonical_repo_path: canon_p,
                            display_path: disp_p,
                            source_anchor: dummy_anchor,
                            expected_format: expected_fmt,
                            old_source,
                            new_source,
                            old_mode: old_m,
                            new_mode: new_m,
                            old_path: old_path_meta,
                            new_path: new_path_meta,
                        })?;
                        let fp_ws = compute_ws_image_fingerprint_from_cached(
                            &built_raw,
                            &snapshot_c,
                            &req_ws_c,
                        );
                        Some((built_raw.source_fingerprint, fp_ws))
                    })
                    .await
                    .map_err(|err| {
                        AppError::internal_error(format!("检测已跟踪图片失败: {err}"))
                    })?;

                    if let Some((fp_raw, fp_ws)) = maybe_img_fps {
                        if input.expected_source_fingerprint == fp_ws
                            && input.expected_source_fingerprint != fp_raw
                        {
                            return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
                        }
                        return Ok(LiveHunkDiffSource::UnsupportedKind {
                            source_fingerprint: fp_raw,
                            reason: "图片文件不支持文本 Hunk 局部写入，请改用文件级操作"
                                .to_string(),
                        });
                    }
                }
            }
        }
    }

    let raw_bytes = fetch_tracked_file_diff_payload(&fetch_ctx, raw_basis, false).await?;
    if raw_bytes.is_empty() {
        return Ok(LiveHunkDiffSource::MissingOrEmpty);
    }

    let mut parsed = parse_single_file_unified_diff(&raw_bytes, &target_git_path, false);
    if parsed.kind == DiffKind::RenameOnly && parsed.old_mode.is_none() && parsed.new_mode.is_none()
    {
        if let Some(entry) = input
            .fixed
            .entries
            .iter()
            .find(|item| item.stage == 0 && item.repo_path == canonical_repo_path)
        {
            let mode_str = format!("{:06o}", entry.mode);
            parsed.old_mode = Some(mode_str.clone());
            parsed.new_mode = Some(mode_str);
        }
    }

    let fp_meta = DiffFingerprintMeta {
        kind: parsed.kind,
        old_mode: parsed.old_mode.as_deref(),
        new_mode: parsed.new_mode.as_deref(),
        old_path: parsed.old_path.as_deref(),
        new_path: parsed.new_path.as_deref(),
    };
    let fp_raw = compute_diff_source_fingerprint(
        input.snapshot,
        &req_raw,
        &canonical_repo_path,
        &fp_meta,
        &DiffFingerprintPayload::RawDiffBytes(raw_bytes.clone()),
    );

    // 若原始指纹不匹配，额外核验一次 `ignoreWhitespace = true` 视图指纹以精准拦截忽略空白写请求
    if fp_raw != input.expected_source_fingerprint {
        let ws_raw_bytes = fetch_tracked_file_diff_payload(&fetch_ctx, raw_basis, true).await?;
        let mut ws_parsed = parse_single_file_unified_diff(&ws_raw_bytes, &target_git_path, false);
        if matches!(ws_parsed.kind, DiffKind::ModeOnly | DiffKind::RenameOnly) {
            let content_changed = match single_raw_entry {
                Some(raw_entry) => {
                    check_raw_entry_content_changed_unfiltered(&fetch_ctx, raw_basis, raw_entry)
                        .await?
                }
                None => check_tracked_numstat_changed_unfiltered(&fetch_ctx, raw_basis).await?,
            };
            if content_changed {
                ws_parsed.kind = DiffKind::Text;
            }
        }
        let ws_fp_meta = DiffFingerprintMeta {
            kind: ws_parsed.kind,
            old_mode: ws_parsed.old_mode.as_deref(),
            new_mode: ws_parsed.new_mode.as_deref(),
            old_path: ws_parsed.old_path.as_deref(),
            new_path: ws_parsed.new_path.as_deref(),
        };
        let fp_ws = compute_diff_source_fingerprint(
            input.snapshot,
            &req_ws,
            &canonical_repo_path,
            &ws_fp_meta,
            &DiffFingerprintPayload::RawDiffBytes(ws_raw_bytes),
        );
        if fp_ws == input.expected_source_fingerprint {
            return Ok(LiveHunkDiffSource::MatchesIgnoreWhitespaceView);
        }
    }

    match parsed.kind {
        DiffKind::Text => {
            // P0-02：识别全部形态的 `git add -N`（intent-to-add）条目（含 assume-unchanged / skip-worktree / 重命名组合）
            let is_intent_to_add = tracked_is_intent_to_add
                || (raw_basis == RawDiffBasis::Unstaged
                    && single_raw_entry.is_some_and(|e| e.status_code == b'A'));

            if fp_raw == input.expected_source_fingerprint {
                // P1-02 / P1-R4-02：指纹命中后再核验未归一化的工作区全量原始字节锚点与读取前后一致性
                verify_cached_source_anchors_for_hunk(
                    &binding,
                    input.snapshot,
                    input.fixed,
                    input.session_generation,
                    input.published_worktree_targets,
                    &validated,
                    &canonical_repo_path,
                    raw_basis,
                    &anchor_before,
                    input.cancel,
                )
                .await?;
                // P0-R4-01：已跟踪文件单块 Discard 前核验整文件转换往返严格无损，防止过滤器或有损 EOL 转换永久删除未选内容
                let tracked_discard_attr_raw = if raw_basis == RawDiffBasis::Unstaged
                    && input.action == HunkAction::Discard
                    && !is_intent_to_add
                {
                    Some(
                        verify_tracked_discard_conversion_roundtrip_safe(
                            &runner,
                            input.env_state,
                            &binding,
                            &validated,
                            input.cancel,
                        )
                        .await?,
                    )
                } else {
                    None
                };
                let mut anchor_after = capture_hunk_write_source_anchor(
                    &runner,
                    &paths,
                    &binding,
                    &validated,
                    &canonical_repo_path,
                    raw_basis,
                    input.cancel,
                )
                .await?;
                if anchor_after != anchor_before {
                    return Err(AppError::stale_state(
                        format!(
                            "目标文件 '{}' 在来源校验期间发生并发变动，已拒绝写入，请刷新后重试",
                            input.repo_path
                        ),
                        None,
                        Some(input.snapshot.state_version),
                        Some(input.snapshot.index_version),
                    ));
                }
                anchor_after.tracked_discard_conversion_attr_raw = tracked_discard_attr_raw;
                return Ok(LiveHunkDiffSource::Text {
                    canonical_repo_path,
                    source_fingerprint: fp_raw,
                    raw_diff_bytes: raw_bytes,
                    is_untracked_file: false,
                    is_intent_to_add,
                    source_anchor: anchor_after,
                });
            }

            Ok(LiveHunkDiffSource::Text {
                canonical_repo_path,
                source_fingerprint: fp_raw,
                raw_diff_bytes: raw_bytes,
                is_untracked_file: false,
                is_intent_to_add,
                source_anchor: anchor_before,
            })
        }
        DiffKind::Binary => Ok(LiveHunkDiffSource::UnsupportedKind {
            source_fingerprint: fp_raw,
            reason: "二进制文件不支持文本 Hunk 局部写入，请改用文件级操作".to_string(),
        }),
        DiffKind::ModeOnly => Ok(LiveHunkDiffSource::UnsupportedKind {
            source_fingerprint: fp_raw,
            reason: "纯文件权限变更不包含文本 Hunk，请改用文件级操作".to_string(),
        }),
        DiffKind::RenameOnly => Ok(LiveHunkDiffSource::UnsupportedKind {
            source_fingerprint: fp_raw,
            reason: "纯重命名文件不包含文本 Hunk，请改用文件级操作".to_string(),
        }),
        DiffKind::Image => Ok(LiveHunkDiffSource::UnsupportedKind {
            source_fingerprint: fp_raw,
            reason: "图片文件不支持文本 Hunk 局部写入，请改用文件级操作".to_string(),
        }),
    }
}
