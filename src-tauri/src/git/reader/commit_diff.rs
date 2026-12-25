//! 提交内单文件 Diff 只读读取。

use super::{
    attach_fresh_image_preview_leases, build_cached_from_parsed, build_response_from_cached,
    compute_index_fingerprint, detect_image_format_by_extension_bytes,
    fetch_commit_tree_raw_entries, format_git_diff_path, format_repo_and_display_path,
    is_non_regular_mode_pair, is_regular_git_mode_str, is_valid_oid_bytes, make_stale_state_error,
    parse_single_file_unified_diff, probe_head_state_readonly, read_commit_parent_oids_readonly,
    read_git_blob_image_source_required, read_git_object_size, resolve_commit_oid_readonly,
    run_readonly_git, select_commit_parent_base, try_build_cached_image_diff,
    verify_active_repo_session, verify_live_handle_paths_and_binding, CachedFileDiff,
    DiffFingerprintPayload, FixedIndexSnapshot, ImageDiffBuildInput, LiveDiffSourceAnchor,
    LiveDiffTargetAnchor, ParsedUnifiedDiff, PostReadHook, TrackedRawDiffEntry,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::EnvFixState;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::DiffKind;
use crate::ipc::DiffRequest;
use crate::ipc::DiffResponse;
use crate::ipc::HeadKind;
use crate::ipc::RepoSnapshot;
use crate::platform;
use crate::repo_manager::RepoHandle;
use crate::repo_manager::RepoSessionToken;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;

/// 纯只读读取指定历史提交与所选父提交（根提交对比空树）之间的单文件结构化 Diff（支持文本、图片、ModeOnly、RenameOnly、Binary、忽略空白与分块切片）
/// - P1-13：复用统一版本校验并在读前/读后复核实时 HEAD、Index 指纹、符号引用解析结果与句柄版本未漂移；
/// - P1-15：保留 `120000` 符号链接单条原始记录用于新旧双路径与 `RenameOnly` 判定，仅在图片与纯权限分支限制普通文件模式；
/// - P1-07：绑定并校验同一活跃未关闭会话令牌，关闭后绝不签发图片预览租约。
#[allow(clippy::too_many_arguments)]
pub(super) async fn read_commit_file_diff_with_env_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    request: DiffRequest,
    raw_syntax_bytes: Vec<u8>,
    rel_path: PathBuf,
    env_state: &EnvFixState,
    mut after_last_async_read_hook: Option<PostReadHook>,
) -> Result<DiffResponse, AppError> {
    verify_active_repo_session(handle, session_token, "commit diff read")?;

    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    // P1-13：读前复核实时 `.git/index` 指纹与实时 HEAD 与当前版本快照一致，
    // 防止外部推进 HEAD 后旧版本请求以 `commitOid=HEAD` 读到另一提交内容
    let git_dir_before = binding.git_dir.clone();
    let before_index_fp =
        tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_before))
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining commit diff pre-read index fingerprint check: {err}"
                ))
            })??;
    if !before_index_fp.content_equals(&fixed.index_fingerprint) {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Git index changed externally before reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let (before_head_kind, before_head_branch, before_head_oid) =
        probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
    if before_head_kind != snapshot.head_kind
        || before_head_branch != snapshot.head_branch
        || before_head_oid != snapshot.head_oid
    {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository HEAD changed externally before reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let raw_commit_oid = request
        .commit_oid
        .as_deref()
        .ok_or_else(|| AppError::invalid_input("Commit basis DiffRequest requires commitOid"))?;
    let is_symbolic_commit_ref = !is_valid_oid_bytes(raw_commit_oid.as_bytes());

    // 若请求使用 `HEAD` / `@` 符号引用，严格按已核验的版本一致快照解析出具体提交 OID
    let resolved_commit_oid = if matches!(raw_commit_oid, "HEAD" | "@") {
        if snapshot.head_kind == HeadKind::Unborn {
            return Err(AppError::invalid_input(format!(
                "Unable to resolve commitOid '{raw_commit_oid}' on an unborn HEAD"
            )));
        }
        snapshot.head_oid.clone().ok_or_else(|| {
            AppError::invalid_input(format!(
                "Unable to resolve commitOid '{raw_commit_oid}' to a valid commit"
            ))
        })?
    } else {
        resolve_commit_oid_readonly(&runner, &binding, raw_commit_oid, "commitOid").await?
    };

    let parent_oids =
        read_commit_parent_oids_readonly(&runner, &binding, &resolved_commit_oid).await?;
    let (selected_parent_oid, base_oid) = select_commit_parent_base(
        &runner,
        &binding,
        &live_paths,
        &resolved_commit_oid,
        &parent_oids,
        request.parent_oid.as_deref(),
    )
    .await?;

    let (canonical_repo_path, display_path) = format_repo_and_display_path(&raw_syntax_bytes);
    let target_git_path = format_git_diff_path(&raw_syntax_bytes);

    let mut normalized_request = request.clone();
    normalized_request.commit_oid = Some(resolved_commit_oid.clone());
    normalized_request.parent_oid = selected_parent_oid.clone();

    let commit_anchor = LiveDiffSourceAnchor {
        canonical_worktree_root: binding.worktree_root.clone(),
        canonical_git_dir: binding.git_dir.clone(),
        canonical_common_dir: binding.common_dir.clone(),
        is_linked_worktree: binding.is_linked_worktree,
        head_kind: snapshot.head_kind,
        head_branch: snapshot.head_branch.clone(),
        head_oid: snapshot.head_oid.clone(),
        index_exists: fixed.index_fingerprint.exists,
        index_byte_len: fixed.index_fingerprint.byte_len,
        index_content_hash: fixed.index_fingerprint.content_hash.clone(),
        target: LiveDiffTargetAnchor::Staged(Vec::new()),
    };

    let raw_entries =
        fetch_commit_tree_raw_entries(&runner, &binding, &base_oid, &resolved_commit_oid).await?;
    let mut matching_raw_entries: Vec<&TrackedRawDiffEntry> = raw_entries
        .iter()
        .filter(|entry| entry.new_encoded_path == canonical_repo_path)
        .collect();
    if matching_raw_entries.is_empty() {
        matching_raw_entries = raw_entries
            .iter()
            .filter(|entry| entry.old_encoded_path == canonical_repo_path)
            .collect();
    }

    let built_cached = if matching_raw_entries.is_empty() {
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
            snapshot,
            &normalized_request,
            canonical_repo_path.clone(),
            display_path,
            commit_anchor,
            empty_parsed,
            None,
            DiffFingerprintPayload::RawDiffBytes(Vec::new()),
        )
    } else {
        // P1-15：保留 `120000` 符号链接（及非 TypeChange 单条目）用于选择新旧双路径与判定 RenameOnly，
        // 仅在图片与纯权限 ModeOnly 分支限制普通文件模式
        let single_raw_entry = if matching_raw_entries.len() == 1 {
            let entry = matching_raw_entries[0];
            if entry.status_code != b'T' {
                Some(entry)
            } else {
                None
            }
        } else {
            None
        };

        let mut pre_resolved_cached: Option<CachedFileDiff> = None;
        let mut entry_content_changed = true;

        if let Some(raw_entry) = single_raw_entry {
            let is_non_regular = is_non_regular_mode_pair(
                raw_entry.old_mode.as_deref(),
                raw_entry.new_mode.as_deref(),
            );
            let mode_changed = raw_entry.old_mode.is_some()
                && raw_entry.new_mode.is_some()
                && raw_entry.old_mode != raw_entry.new_mode;
            let path_changed = raw_entry.status_code == b'R'
                && raw_entry.old_path_bytes != raw_entry.new_path_bytes;
            let content_changed = matches!(raw_entry.status_code, b'A' | b'D')
                || raw_entry.old_oid != raw_entry.new_oid;
            entry_content_changed = content_changed;

            let candidate_img_fmt = if !is_non_regular {
                detect_image_format_by_extension_bytes(&raw_entry.new_path_bytes)
                    .or_else(|| detect_image_format_by_extension_bytes(&raw_entry.old_path_bytes))
            } else {
                None
            };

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
                    snapshot,
                    &normalized_request,
                    canonical_repo_path.clone(),
                    display_path.clone(),
                    commit_anchor.clone(),
                    rename_or_compound,
                    None,
                    DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                ));
            } else if !content_changed && mode_changed && !is_non_regular {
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
                    snapshot,
                    &normalized_request,
                    canonical_repo_path.clone(),
                    display_path.clone(),
                    commit_anchor.clone(),
                    mode_only,
                    None,
                    DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                ));
            } else if content_changed && !is_non_regular {
                if let Some(expected_fmt) = candidate_img_fmt {
                    let old_source = if raw_entry.status_code != b'A'
                        && is_regular_git_mode_str(raw_entry.old_mode.as_deref())
                    {
                        if let Some(old_oid) = raw_entry.old_oid.as_deref() {
                            Some(
                                read_git_blob_image_source_required(
                                    &runner, &binding, old_oid, "old", None,
                                )
                                .await?,
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let new_source = if raw_entry.status_code != b'D'
                        && is_regular_git_mode_str(raw_entry.new_mode.as_deref())
                    {
                        if let Some(new_oid) = raw_entry.new_oid.as_deref() {
                            Some(
                                read_git_blob_image_source_required(
                                    &runner, &binding, new_oid, "new", None,
                                )
                                .await?,
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };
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
                    let request_cloned = normalized_request.clone();
                    let canonical_repo_path_cloned = canonical_repo_path.clone();
                    let display_path_cloned = display_path.clone();
                    let anchor_cloned = commit_anchor.clone();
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
                            "Failed joining commit image diff audit task: {err}"
                        ))
                    })?;
                }
            }
        }

        if let Some(resolved) = pre_resolved_cached {
            resolved
        } else {
            let mut path_specs: Vec<OsString> = Vec::with_capacity(2);
            let mut detect_copies = false;
            if let Some(raw_entry) = single_raw_entry {
                if matches!(raw_entry.status_code, b'R' | b'C') {
                    detect_copies = raw_entry.status_code == b'C';
                    if let Ok(old_p) = platform::path_buf_from_raw_bytes(&raw_entry.old_path_bytes)
                    {
                        path_specs.push(old_p.into_os_string());
                    }
                }
                if let Ok(new_p) = platform::path_buf_from_raw_bytes(&raw_entry.new_path_bytes) {
                    path_specs.push(new_p.into_os_string());
                }
            }
            if path_specs.is_empty() {
                path_specs.push(rel_path.into_os_string());
            }

            let mut diff_args = vec![
                OsString::from("diff"),
                OsString::from("--no-color"),
                OsString::from("--no-ext-diff"),
                OsString::from("--no-textconv"),
                OsString::from("--src-prefix=a/"),
                OsString::from("--dst-prefix=b/"),
                OsString::from(if detect_copies { "-C" } else { "-M" }),
            ];
            if normalized_request.ignore_whitespace {
                diff_args.push(OsString::from("-w"));
            }
            diff_args.push(OsString::from(&base_oid));
            diff_args.push(OsString::from(&resolved_commit_oid));
            diff_args.push(OsString::from("--"));
            diff_args.extend(path_specs);

            let diff_out = run_readonly_git(
                &runner,
                &binding,
                &[],
                &diff_args,
                None,
                READONLY_GIT_TIMEOUT,
            )
            .await?;
            if diff_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "Commit file diff cancelled",
                    None,
                    None,
                ));
            }
            if !diff_out.success {
                return Err(diff_out.to_git_error(
                    &format!("git diff failed for commit '{resolved_commit_oid}' vs '{base_oid}'"),
                    None,
                ));
            }

            let mut parsed =
                parse_single_file_unified_diff(&diff_out.stdout, &target_git_path, false);

            if normalized_request.ignore_whitespace
                && matches!(parsed.kind, DiffKind::ModeOnly | DiffKind::RenameOnly)
                && entry_content_changed
            {
                parsed.kind = DiffKind::Text;
            }

            if parsed.kind == DiffKind::RenameOnly
                && parsed.old_mode.is_none()
                && parsed.new_mode.is_none()
            {
                if let Some(raw_entry) = single_raw_entry {
                    parsed.old_mode = raw_entry.old_mode.clone();
                    parsed.new_mode = raw_entry.new_mode.clone();
                }
            }

            let known_binary_bytes = if parsed.kind == DiffKind::Binary {
                let probe_oid = single_raw_entry.and_then(|e| {
                    if is_non_regular_mode_pair(e.old_mode.as_deref(), e.new_mode.as_deref()) {
                        None
                    } else {
                        e.new_oid.as_deref().or(e.old_oid.as_deref())
                    }
                });
                match probe_oid {
                    Some(oid) => read_git_object_size(&runner, &binding, oid, None)
                        .await
                        .ok()
                        .flatten()
                        .map(|sz| usize::try_from(sz).unwrap_or(usize::MAX)),
                    None => None,
                }
            } else {
                None
            };

            build_cached_from_parsed(
                snapshot,
                &normalized_request,
                canonical_repo_path,
                display_path,
                commit_anchor,
                parsed,
                known_binary_bytes,
                DiffFingerprintPayload::RawDiffBytes(diff_out.stdout),
            )
        }
    };

    let cached_arc = Arc::new(built_cached);
    let mut response =
        build_response_from_cached(&cached_arc, snapshot, &normalized_request, handle).await?;
    response.commit_oid = Some(resolved_commit_oid.clone());
    response.parent_oid = selected_parent_oid;

    if let Some(hook) = after_last_async_read_hook.take() {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining commit diff post-read test hook: {err}"
            ))
        })?;
    }

    // P1-07 / P1-13：返回前复核会话仍活跃、路径身份未漂移、HEAD/Index 未漂移、符号引用未漂移且版本号未推进
    verify_active_repo_session(handle, session_token, "commit diff read")?;
    let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
    if after_binding != binding {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository identity drifted while reading commit diff for '{}'",
                request.repo_path
            ),
        ));
    }

    let git_dir_after = after_binding.git_dir.clone();
    let after_index_fp =
        tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_after))
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining commit diff post-read index fingerprint check: {err}"
                ))
            })??;
    if !after_index_fp.content_equals(&fixed.index_fingerprint) {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Git index changed while reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let (after_head_kind, after_head_branch, after_head_oid) =
        probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
    if after_head_kind != snapshot.head_kind
        || after_head_branch != snapshot.head_branch
        || after_head_oid != snapshot.head_oid
    {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository HEAD changed while reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    if is_symbolic_commit_ref && !matches!(raw_commit_oid, "HEAD" | "@") {
        let re_resolved =
            resolve_commit_oid_readonly(&runner, &after_binding, raw_commit_oid, "commitOid")
                .await
                .ok();
        if re_resolved.as_deref() != Some(resolved_commit_oid.as_str()) {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Symbolic commitOid '{raw_commit_oid}' drifted while reading commit diff for '{}'",
                    request.repo_path
                ),
            ));
        }
    }

    let (after_state, after_index) = handle.current_versions();
    if after_state != snapshot.state_version || after_index != snapshot.index_version {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository state changed while reading commit diff for '{}': requested (state={}, index={}), current (state={}, index={})",
                request.repo_path,
                request.state_version,
                request.index_version,
                after_state,
                after_index,
            ),
        ));
    }
    verify_active_repo_session(handle, session_token, "commit diff read")?;

    attach_fresh_image_preview_leases(&cached_arc, handle, session_token, snapshot, &mut response);
    verify_active_repo_session(handle, session_token, "commit diff read")?;

    Ok(response)
}
