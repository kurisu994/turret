//! Git 纯只读扫描引擎：工作区/暂存区两列状态解析、Index 只读指纹、固定快照与原始 Diff（含 LFS / Filter 精准只读兜底）

mod amend_baseline;
mod amend_policy;
mod attributes;
mod binding;
mod caches;
mod commands;
mod commit_diff;
mod commit_meta;
mod diff_api;
mod diff_cache;
mod diff_fetch;
mod diff_fingerprint;
mod diff_lines;
mod diff_parse;
mod diff_response;
mod diff_worktree;
mod file_diff;
mod filter_config;
mod filter_recovery;
mod fingerprint;
mod fixed_diff;
mod history;
mod history_cursor;
mod history_meta;
mod hunk_anchor;
mod hunk_conversion;
mod hunk_source;
mod image_blob;
mod image_diff;
mod image_format;
mod image_gif_ico;
mod image_limits;
mod image_parse;
mod image_preview;
mod image_tracked;
mod image_worktree;
mod lfs;
mod live_anchor;
mod object;
mod oversized_chunk;
mod oversized_index;
mod pair_diff;
mod path_codec;
mod paths;
mod preview_resolve;
mod probe;
mod raw_diff;
mod reconstruct;
mod refs;
mod remotes;
mod sha256;
mod snapshot;
mod stash;
mod stash_diff;
mod status;
mod svg_audit;
mod svg_parse;
mod svg_rules;
mod tags;
mod tracked_raw;
mod types;
mod upstream;
mod worktree_file;

pub use amend_baseline::{get_amend_baseline, get_amend_baseline_with_env};
pub(crate) use amend_policy::{can_amend_message_only, check_amend_allowed, AmendBlockReason};
use amend_policy::{
    probe_can_amend_message_only_live, probe_remote_upstream_for_branch, RemoteUpstreamProbe,
};
use attributes::{discover_attributes_filters, read_regular_file_bounded_within_root};
pub(crate) use binding::verify_live_handle_paths_and_binding;
use binding::{
    canonicalize_path, check_cancelled, make_stale_state_error,
    resolve_stale_versions_for_repo_hint, verify_active_repo_session,
    verify_live_binding_matches_async, verify_live_repo_paths_match_handle_async,
    verify_live_repo_paths_match_handle_sync,
};
#[cfg(test)]
pub(crate) use caches::{
    clear_diff_source_anchors_for_repo_for_test, clear_diff_source_anchors_only_for_repo_for_test,
    clear_diff_verified_worktree_targets_only_for_repo_for_test, ScopedScanWorktreeCapGuard,
};
pub(crate) use caches::{
    compute_file_xattrs_digest, compute_symlink_xattrs_digest_nofollow,
    compute_xattrs_digest_from_list, empty_xattrs_digest, is_worktree_fingerprint_verifiable,
    lookup_diff_verified_worktree_target_fp, lookup_scan_worktree_target_fp,
    probe_worktree_target_fingerprint_cancellable,
    probe_worktree_target_fingerprint_single_read_with_consumer,
    record_published_scan_worktree_targets, WorktreeTargetFingerprint,
};
use caches::{
    bind_source_anchor, effective_scan_worktree_tracked_files_cap, evict_diff_caches_for_path,
    get_cached_file_diff, insert_cached_file_diff, lock_std_mutex,
    record_diff_verified_worktree_target, verify_bound_source_anchor,
    verify_bound_source_anchor_required, BuiltHunkChunks, CachedFileDiff, CachedFileDiffPayload,
    CachedImageSide, DiffSessionCacheKey, DiffSourceAnchorKey, LiveDiffSourceAnchor,
    LiveDiffTargetAnchor, OversizedChunkSpan, StagedIndexEntrySig, NEXT_CACHE_ACCESS_SEQ,
};
use commands::{
    build_readonly_git_command, run_readonly_git, run_readonly_git_c_locale,
    run_readonly_git_checked, run_readonly_git_no_repo,
};
pub(crate) use commands::GitRepoBinding;
use commit_diff::read_commit_file_diff_with_env_internal;
use commit_meta::{fetch_commit_tree_raw_entries, read_commit_detail_meta_readonly};
pub use commit_meta::{get_commit_detail, get_commit_detail_with_env};
use diff_api::validate_diff_request_versions;
pub use diff_api::{read_file_diff, read_file_diff_with_env};
use diff_cache::{build_cached_from_parsed, build_cached_from_untracked};
use diff_fetch::{
    fetch_tracked_file_diff_payload, read_untracked_structured_diff_direct, ParsedDiffHunk,
    ParsedUnifiedDiff, RawParsedSection,
};
use diff_fingerprint::{
    compute_diff_source_fingerprint, format_binary_summary_text, DiffFingerprintMeta,
    DiffFingerprintPayload,
};
use diff_lines::{floor_utf8_char_boundary, slice_hunk_into_chunks, unquote_git_diff_path};
use diff_parse::{parse_single_file_unified_diff, split_raw_lines};
use diff_response::build_response_from_cached;
use diff_worktree::{
    build_added_bytes_diff, build_deleted_bytes_diff, build_raw_diff_args, format_git_diff_path,
    is_path_tracked_in_index, read_untracked_file_raw_diff, read_worktree_file_for_diff, short_oid,
    WorktreeFileForDiff, BINARY_SNIFF_LEN, NO_NEWLINE_TEXT,
};
use file_diff::read_file_diff_with_env_internal;
use filter_config::{collect_all_filter_configs, FilterDriverConfig};
use filter_recovery::{is_valid_filter_name, run_readonly_git_with_filter_recovery};
pub use fingerprint::compute_index_fingerprint;
#[cfg(test)]
pub(crate) use fingerprint::{
    hash_open_file_full_cancellable_with_chunk_hook,
    read_open_file_bounded_cancellable_with_chunk_hook,
};
pub(crate) use fingerprint::{
    hash_open_file_full_cancellable, read_open_file_bounded_cancellable,
};
use fingerprint::{
    compute_fixed_snapshot_id, compute_worktree_fingerprint_with_targets,
    hash_regular_file_full_cancellable, read_up_to,
};
use fixed_diff::{
    read_raw_diff_for_fixed_snapshot_internal, read_raw_diff_for_fixed_snapshot_with_envs_internal,
    PostReadHook, MAX_READONLY_DIFF_FILE_BYTES,
};
pub use history::{list_history, list_history_with_env};
use history_cursor::{
    evict_history_cursor_anchors_for_repo, lookup_history_cursor_anchor,
    record_history_cursor_anchor, HistoryCursorAnchorKey,
};
use history_meta::{
    is_commit_ancestor_readonly, parse_decorate_badges, parse_nul_delimited_log_records,
    read_commit_parent_oids_readonly, read_remote_symref_names_readonly,
    resolve_commit_oid_readonly, select_commit_parent_base, split_commit_message_raw,
    validate_git_rev_arg, validate_handle_repo_id, validate_non_empty_token,
};
pub(crate) use hunk_anchor::{
    verify_hunk_write_source_anchor_unchanged, HunkWriteSourceAnchor, HunkWriteTargetAnchor,
    RawWorktreeFileAnchor,
};
pub(crate) use hunk_source::{
    read_live_hunk_diff_source_for_write, LiveHunkDiffSource, LiveHunkSourceCheckInput,
};
use image_blob::read_git_blob_image_source_required;
use image_diff::{
    try_build_cached_image_diff, ImageDiffBuildInput, ParsedImageMetrics, RawImageSource,
};
pub use image_format::{detect_image_format_by_extension, has_image_magic, ImageFormat};
use image_format::{detect_image_format_by_extension_bytes, is_non_regular_mode_pair};
use image_gif_ico::{parse_gif_dimensions, parse_ico_dimensions};
use image_limits::{
    IMAGE_HEADER_SNIFF_BYTES, MAX_GIF_FRAMES, MAX_ICO_DIRECTORY_ENTRIES,
    MAX_IMAGE_PREVIEW_CACHE_BYTES, MAX_IMAGE_PREVIEW_ENTRIES, MAX_IMAGE_PREVIEW_LEASES,
    MAX_OVERSIZED_IMAGE_HASH_BYTES, MAX_SVG_ATTRIBUTES, MAX_SVG_AUDIT_BYTES, MAX_SVG_ELEMENTS,
    MAX_SVG_ENTITY_SCAN_WINDOW, MAX_SVG_STYLE_BLOCKS, MAX_SVG_STYLE_TOTAL_BYTES,
};
pub use image_limits::{
    MAX_IMAGE_DECODE_DIMENSION, MAX_IMAGE_DECODE_PIXELS, MAX_IMAGE_DECODE_RGBA_BYTES,
    MAX_IMAGE_PREVIEW_BYTES,
};
use image_parse::{parse_dimensions_for_format, parse_png_dimensions};
pub use image_preview::ImagePreviewPayload;
use image_preview::{
    attach_fresh_image_preview_leases, inspect_shared_session_for_lease, ImagePreviewBlob,
    IMAGE_PREVIEW_STORE,
};
use image_tracked::{is_regular_git_mode_str, read_tracked_image_sides, TrackedImageReadCtx};
use image_worktree::read_worktree_image_source;
use lfs::{
    contains_subslice, detect_lfs_pointer_for_basis, trim_ascii_bytes, LFS_HEAD_PEEK_BYTES,
    LFS_POINTER_VERSION_PREFIX, MAX_LFS_POINTER_BYTES,
};
use live_anchor::{
    probe_and_verify_live_source_anchor, probe_and_verify_live_source_anchor_internal,
    probe_live_staged_index_entries, LiveAnchorProbeCtx,
};
use object::{
    read_git_blob_by_oid_for_fixed_snapshot, read_git_blob_prefix_if_small, read_git_object_size,
    read_git_object_size_os, read_git_object_size_strict, read_head_tree_entries, TreeBlobEntry,
};
use oversized_chunk::{
    build_untracked_text_parsed_diff, probe_binary_byte_size_readonly,
    read_oversized_untracked_chunk_span,
};
use oversized_index::{index_oversized_untracked_file, MAX_OVERSIZED_UNTRACKED_INDEX_BYTES};
use pair_diff::{
    build_fixed_pair_diff, diff_two_byte_slices_with_git_no_index, select_empty_tree_oid,
};
pub use path_codec::{decode_repo_path_bytes, encode_repo_path_bytes};
use paths::{
    ensure_leaf_not_escaping_symlink, ensure_no_symlink_parent_traversal,
    ensure_not_git_admin_path, format_repo_and_display_path, validate_and_resolve_repo_path,
    validate_repo_path_syntax, ValidatedRepoPath,
};
pub use preview_resolve::{
    invalidate_image_previews_for_version, release_image_preview_handle,
    release_image_previews_for_repo, resolve_image_preview_handle,
    resolve_image_preview_handle_strict,
};
use probe::{
    is_valid_oid_bytes, probe_head_state_readonly, probe_operation_state_readonly,
    probe_sequencer_todo_operation,
};
use raw_diff::read_raw_diff_resolved;
pub use raw_diff::{
    read_raw_diff, read_raw_diff_for_fixed_snapshot, read_raw_diff_for_handle_fixed_snapshot,
};
use reconstruct::{reconstruct_fixed_single_unstaged_diff, reconstruct_fixed_staged_diff};
use refs::MidReadAttemptHook;
pub use refs::{list_refs, list_refs_for_session_with_env, list_refs_with_env};
#[cfg(test)]
pub(crate) use refs::list_refs_for_session_with_env_internal;
pub(crate) use remotes::{
    apply_git_url_rewrite_bytes, compute_expected_inherited_push_url_bytes,
    read_detailed_remotes_snapshot_readonly_for_binding, read_remotes_snapshot_readonly_for_binding,
    sanitize_remote_url_for_display, DetailedRemoteSnapshot, DetailedRemoteUrlEntry,
    DetailedRemotesSnapshot, RawRemoteUrlConfigSlot, RawUrlRewriteRule,
};
pub use remotes::{list_remotes, list_remotes_for_session_with_env, list_remotes_with_env};
pub(crate) use sha256::Sha256;
pub use snapshot::scan_repo_snapshot;
pub use stash::{
    get_stash_detail, get_stash_detail_for_session_with_env, get_stash_detail_with_env,
    list_stashes, list_stashes_for_session_with_env, list_stashes_with_env,
};
#[cfg(test)]
pub(crate) use tags::classify_verify_tag_output;
pub(crate) use tags::is_unwritable_non_utf8_tag_identity;
#[cfg(test)]
pub(crate) use tags::{list_tags_for_session_with_hooks, TagListTestHooks};
pub(crate) use tags::read_tags_readonly_for_binding;
#[cfg(test)]
pub(crate) use tags::resolve_frozen_tag_final_target;
pub use tags::{list_tags, list_tags_for_session_with_env, list_tags_with_env};
#[cfg(test)]
pub(crate) use stash::{
    get_stash_detail_for_session_with_hook_for_test, list_stashes_for_session_with_hook_for_test,
};
pub(crate) use stash::{
    inspect_stash_index_only_paths_readonly, parse_stash_reflog_selector,
    read_single_stash_entry_summary_for_session, StashExpectedIndexEntry,
    StashSecondParentInspection,
};
#[cfg(test)]
pub(crate) use stash_diff::extract_exact_target_diff_sections;
use snapshot::RepoConsistencyAnchor;
pub(crate) use snapshot::{
    scan_repo_snapshot_with_expected_identity, scan_repo_snapshot_with_expected_identity_and_envs,
};
pub(crate) use status::{
    parse_ls_files_stage_debug_z, IndexDebugEntry, CE_INTENT_TO_ADD_FLAG, CE_SEMANTIC_FLAGS_MASK,
    CE_SKIP_WORKTREE_FLAG, CE_VALID_FLAG,
};
use status::{parse_ls_files_stage_z, parse_porcelain_v1_z_entries};
use svg_audit::parse_and_audit_svg;
use svg_parse::{
    f64_px_to_u32, find_xml_tag_close, has_svg_root_element, parse_svg_length_px,
    parse_svg_viewbox, parse_xml_tag_attributes, parse_xml_tag_attributes_bounded, skip_xml_prolog,
    SvgInspection,
};
use svg_rules::{
    contains_disallowed_uri_scheme, contains_external_css_url, contains_external_url_scheme,
    decode_xml_entities_for_audit, is_allowed_xml_namespace_uri, is_disallowed_svg_element,
    is_event_handler_attr, is_reference_attr, normalize_css_for_audit,
};
use tracked_raw::{
    check_raw_entry_content_changed_unfiltered, check_tracked_numstat_changed_unfiltered,
    collect_tracked_path_specs, fetch_tracked_raw_diff_entries, normalize_raw_oid,
    parse_git_diff_raw_z, TrackedDiffFetchCtx, TrackedRawDiffEntry, UntrackedDirectOutcome,
};
pub(crate) use types::FrozenRepoIdentity;
use types::{
    is_non_conflict_staged_change, EMPTY_TREE_OID_SHA256, MAX_SCAN_CONSISTENCY_RETRIES,
    READONLY_GIT_TIMEOUT,
};
pub use types::{
    is_partially_staged, FixedIndexEntry, FixedIndexSnapshot, IndexFingerprint, RawDiffBasis,
    RawDiffFallback, RawDiffOutput, RepoScanResult, EMPTY_TREE_OID,
};
use upstream::{
    compute_rev_list_ahead_behind, parse_upstream_track_c_locale, read_configured_remotes_readonly,
    read_effective_remote_fetch_refspecs_readonly, read_fetch_head_timestamp_ms,
    resolve_remote_tracking_metadata_for_ref, UpstreamTrackParse,
};
use worktree_file::{open_regular_worktree_file_safely, verify_opened_worktree_file_identity};

#[cfg(test)]
use amend_baseline::get_amend_baseline_with_env_internal;
#[cfg(test)]
use attributes::collect_attributes_filters_from_files_safe;
#[cfg(test)]
use attributes::MAX_GITATTRIBUTES_FILE_BYTES;
#[cfg(test)]
use commands::path_for_git_env;
#[cfg(test)]
use path_codec::RAW_PATH_HEX_PREFIX;
#[cfg(test)]
use refs::list_refs_with_env_internal;

#[cfg(test)]
mod tests;
