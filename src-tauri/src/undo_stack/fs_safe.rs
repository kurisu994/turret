//! 撤销栈工作区安全路径校验、元数据捕获、流式指纹采集与逐项重验原子恢复（P0-05 / P0-06 / P0-10 / P0-11 / P1-08 / P1-10）
//!
//! 关键安全保证：
//! - 每次读取、写入或删除前均逐段校验祖先目录，拒绝任意符号链接或 Windows 重解析点逃逸（P0-05）；
//! - 绝不对工作区路径调用 `fs::remove_dir_all`，文件恢复遇目标目录一律判定为类型冲突并拒绝（P0-06）；
//! - 完整保留、应用并读回核验标准 `Permissions`、扩展属性/资源分支、文件级 ACL 及符号链接目标，权限设置失败一律报错拒绝发布（P0-10 / P1-10）；
//! - 多文件批量恢复与删除在每项发布/删除前均复核取消令牌、仓库会话状态、物理仓库身份与当前磁盘实时指纹（P0-11）。

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::env_fix::CancellationToken;
use crate::git::reader::{self, Sha256};
use crate::ipc::AppError;
use crate::platform::{self, FileIdentity, PinnedDirectoryHandle};
use crate::repo_manager::{RepoHandle, RepoSessionToken};

use super::store::UndoStackStore;
use super::types::{
    CapturedDirChildFile, CapturedDirChildSymlink, CapturedDirSubdir, CapturedFileUndoItem,
    CapturedWorktreeEntryFingerprint, CapturedWorktreeEntryState,
};

/// 流式文件指纹读取分块大小（64 KiB）
const FILE_HASH_CHUNK_BYTES: usize = 64 * 1024;

/// 多文件工作区撤销执行期的逐项安全护栏上下文（P0-11）
pub(crate) struct WorktreeRestoreGuard {
    pub(crate) worktree_root: PathBuf,
    pub(crate) operation_id: String,
    pub(crate) cancel: Option<CancellationToken>,
    pub(crate) session_token: Arc<RepoSessionToken>,
    pub(crate) expected_worktree_identity: FileIdentity,
    pub(crate) expected_live_fingerprints: HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
}

impl WorktreeRestoreGuard {
    /// 从当前活动句柄与重验评估结果构造护栏上下文
    pub(crate) fn new(
        handle: &RepoHandle,
        session_token: &Arc<RepoSessionToken>,
        operation_id: String,
        cancel: Option<CancellationToken>,
        expected_live_fingerprints: HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
    ) -> Self {
        Self {
            worktree_root: handle.worktree_root().to_path_buf(),
            operation_id,
            cancel,
            session_token: Arc::clone(session_token),
            expected_worktree_identity: handle.physical_identity().worktree_identity,
            expected_live_fingerprints,
        }
    }

    /// 在每一项恢复/删除前检查取消态、会话关闭态与工作区根目录物理身份（P0-11）
    pub(crate) fn check_pre_item(
        &self,
        current_display: &str,
        completed_paths: &[String],
        remaining_paths: &[String],
    ) -> Result<(), AppError> {
        if self
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                Some(self.operation_id.clone()),
                format!(
                    "多文件撤销在处理「{current_display}」前已取消（已完成 {} 项，已停止后续写入）",
                    completed_paths.len()
                ),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_worktree_restore_cancelled",
                "stoppedAtPath": current_display,
                "completedPaths": completed_paths,
                "remainingPaths": remaining_paths,
            })));
        }
        if self.session_token.is_closed() {
            return Err(AppError::stale_state(
                format!(
                    "仓库会话在处理「{current_display}」前已关闭，已立即停止后续文件恢复（已完成 {} 项）",
                    completed_paths.len()
                ),
                Some(self.operation_id.clone()),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_worktree_restore_session_closed",
                "stoppedAtPath": current_display,
                "completedPaths": completed_paths,
                "remainingPaths": remaining_paths,
            })));
        }
        let live_wt_id = platform::symlink_file_identity(&self.worktree_root).map_err(|err| {
            AppError::stale_state(
                format!("核验工作区根目录物理身份失败，已中止恢复: {err}"),
                Some(self.operation_id.clone()),
                None,
                None,
            )
        })?;
        if live_wt_id != self.expected_worktree_identity {
            return Err(AppError::stale_state(
                format!(
                    "仓库工作区根目录物理身份在处理「{current_display}」前发生漂移，已中止后续恢复（已完成 {} 项）",
                    completed_paths.len()
                ),
                Some(self.operation_id.clone()),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_worktree_identity_drifted",
                "stoppedAtPath": current_display,
                "completedPaths": completed_paths,
                "remainingPaths": remaining_paths,
            })));
        }
        Ok(())
    }

    /// 在每一项恢复/删除前复核该项磁盘实时指纹仍等于本轮重验确认的指纹；缺失预期指纹一律拒绝（P0-11 / R2-06）
    pub(crate) fn verify_item_fingerprint_unchanged(
        &self,
        raw_path_bytes: &[u8],
        display_path: &str,
        completed_paths: &[String],
        remaining_paths: &[String],
    ) -> Result<CapturedWorktreeEntryFingerprint, AppError> {
        let Some(expected_fp) = self.expected_live_fingerprints.get(raw_path_bytes) else {
            return Err(AppError::stale_state(
                format!(
                    "目标路径「{display_path}」缺少本轮预览确认的实时基线指纹，为防止覆盖并发写入已拒绝恢复（已完成 {} 项）",
                    completed_paths.len()
                ),
                Some(self.operation_id.clone()),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_worktree_missing_expected_fingerprint",
                "stoppedAtPath": display_path,
                "completedPaths": completed_paths,
                "remainingPaths": remaining_paths,
            })));
        };
        let live_fp = probe_worktree_entry_fingerprint_sync(&self.worktree_root, raw_path_bytes)?;
        if &live_fp != expected_fp {
            return Err(AppError::stale_state(
                format!(
                    "目标路径「{display_path}」在逐项恢复前发生意外外部变更（预期 {}，当前为 {}），已立即停止后续恢复（已完成 {} 项）",
                    expected_fp.display_label(),
                    live_fp.display_label(),
                    completed_paths.len()
                ),
                Some(self.operation_id.clone()),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_worktree_item_drifted_during_restore",
                "stoppedAtPath": display_path,
                "completedPaths": completed_paths,
                "remainingPaths": remaining_paths,
            })));
        }
        Ok(live_fp)
    }
}

/// 词法解析并严格校验仓库相对路径字节段（拦截空路径、NUL、绝对路径、`..`、根前缀与 `.git`）
pub(crate) fn parse_safe_worktree_components(
    raw_path_bytes: &[u8],
) -> Result<(PathBuf, Vec<OsString>), AppError> {
    if raw_path_bytes.is_empty() || raw_path_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "撤销目标路径为空或包含非法 NUL 字节",
        ));
    }
    let rel = platform::path_buf_from_raw_bytes(raw_path_bytes)
        .map_err(|err| AppError::invalid_input(format!("无法解码仓库相对路径: {err}")))?;
    if rel.is_absolute() {
        return Err(AppError::invalid_input("撤销目标路径必须为仓库内相对路径"));
    }
    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                if seg.to_string_lossy().eq_ignore_ascii_case(".git") {
                    return Err(AppError::invalid_input("撤销目标路径禁止指向 .git 目录"));
                }
                segments.push(seg.to_os_string());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::invalid_input(
                    "撤销目标路径禁止包含父目录穿越或根前缀",
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(AppError::invalid_input("撤销目标路径不能为空"));
    }
    Ok((rel, segments))
}

/// 祖先目录安全探测结果（严格区分缺失、被普通文件阻挡的合法类型转换、与已钉住的真实父目录）
enum SafeParentProbeOutcome {
    /// 中途某祖先目录不存在（已验证此前祖先全部安全无软链）
    AncestorMissing,
    /// 中途某祖先已变为非符号链接常规文件（如合法的目录↔文件类型转换，目标子路径逻辑缺失，P1-08）
    BlockedByRegularAncestorFile,
    /// 全部祖先均为仓内真实非软链目录，返回叶节点的已钉住父目录句柄与绝对目标路径
    Pinned {
        pinned_parent: PinnedDirectoryHandle,
        leaf_name: OsString,
        full_path: PathBuf,
    },
}

/// 逐段检查并钉住工作区路径的真实父目录链（彻底杜绝父目录符号链接/重解析点逃逸，P0-05）
fn probe_safe_parent_chain_nofollow(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
    display_path: &str,
) -> Result<SafeParentProbeOutcome, AppError> {
    let (_, segments) = parse_safe_worktree_components(raw_path_bytes)?;
    let canon_root = fs::canonicalize(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "规范化仓库工作区根目录 '{}' 失败: {err}",
            worktree_root.display()
        ))
    })?;
    let mut cursor = canon_root.clone();
    let parent_segs = &segments[..segments.len() - 1];
    let leaf_name = segments[segments.len() - 1].clone();

    for seg in parent_segs {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let is_reparse = platform::is_symlink_or_reparse_point(&cursor).map_err(|err| {
                    AppError::io_error(format!(
                        "检查路径「{display_path}」祖先目录重解析点属性失败: {err}"
                    ))
                })?;
                if meta.file_type().is_symlink() || is_reparse {
                    return Err(AppError::invalid_input(format!(
                        "路径「{display_path}」的父目录包含符号链接或重解析点，为防止写删逃逸出仓库工作区已拒绝操作"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "undo_worktree_ancestor_symlink_escape",
                        "path": display_path,
                    })));
                }
                if !meta.file_type().is_dir() {
                    return Ok(SafeParentProbeOutcome::BlockedByRegularAncestorFile);
                }
                let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
                    AppError::io_error(format!(
                        "规范化路径「{display_path}」祖先目录失败: {err}"
                    ))
                })?;
                if !canon_dir.starts_with(&canon_root) {
                    return Err(AppError::invalid_input(format!(
                        "路径「{display_path}」的祖先目录规范化后超出仓库工作区根目录，已拒绝操作"
                    )));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(SafeParentProbeOutcome::AncestorMissing);
            }
            Err(err) if err.kind() == ErrorKind::NotADirectory => {
                return Ok(SafeParentProbeOutcome::BlockedByRegularAncestorFile);
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "检查路径「{display_path}」祖先目录元数据失败: {err}"
                )));
            }
        }
    }

    let pinned_parent = platform::open_pinned_directory_nofollow(&cursor).map_err(|err| {
        AppError::invalid_input(format!(
            "钉住路径「{display_path}」父目录失败（可能包含符号链接或已发生并发替换），已拒绝操作: {err}"
        ))
    })?;
    let full_path = cursor.join(&leaf_name);
    Ok(SafeParentProbeOutcome::Pinned {
        pinned_parent,
        leaf_name,
        full_path,
    })
}

/// 逐段核验并按需安全逐级创建工作区父目录，返回叶节点的已钉住父目录句柄（严禁 `create_dir_all` 跨过软链，P0-05）
pub(crate) fn ensure_safe_parent_pinned_for_write(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
    display_path: &str,
) -> Result<(PinnedDirectoryHandle, OsString, PathBuf), AppError> {
    let (_, segments) = parse_safe_worktree_components(raw_path_bytes)?;
    let canon_root = fs::canonicalize(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "规范化仓库工作区根目录 '{}' 失败: {err}",
            worktree_root.display()
        ))
    })?;
    let mut cursor = canon_root.clone();
    let parent_segs = &segments[..segments.len() - 1];
    let leaf_name = segments[segments.len() - 1].clone();

    // 先钉住工作区根自身
    let mut current_pinned = platform::open_pinned_directory_nofollow(&canon_root).map_err(|err| {
        AppError::io_error(format!("钉住工作区根目录失败，已拒绝写入: {err}"))
    })?;

    for seg in parent_segs {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                let is_reparse = platform::is_symlink_or_reparse_point(&cursor).map_err(|err| {
                    AppError::io_error(format!(
                        "检查路径「{display_path}」父目录重解析点属性失败: {err}"
                    ))
                })?;
                if meta.file_type().is_symlink() || is_reparse {
                    return Err(AppError::invalid_input(format!(
                        "路径「{display_path}」的父目录包含符号链接或重解析点，已拒绝恢复写入以防仓外逃逸"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "undo_worktree_ancestor_symlink_escape",
                        "path": display_path,
                    })));
                }
                if !meta.file_type().is_dir() {
                    return Err(AppError::repo_conflict(
                        format!(
                            "路径「{display_path}」的祖先位置当前被非目录文件占用，已拒绝覆盖并中止恢复"
                        ),
                        None,
                        None,
                        None,
                    ));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                // 确认上一级已钉住父目录身份未漂移后再创建单级目录
                let live_parent_id = platform::symlink_file_identity(current_pinned.path())
                    .map_err(|e| AppError::io_error(format!("复核父目录身份失败: {e}")))?;
                if live_parent_id != current_pinned.identity() {
                    return Err(AppError::stale_state(
                        format!("路径「{display_path}」的祖先目录在创建前发生漂移，已中止恢复"),
                        None,
                        None,
                        None,
                    ));
                }
                match fs::create_dir(&cursor) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        return Err(AppError::io_error(format!(
                            "创建路径「{display_path}」的父目录失败: {e}"
                        )));
                    }
                }
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "检查路径「{display_path}」父目录失败: {err}"
                )));
            }
        }

        let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
            AppError::io_error(format!("规范化路径「{display_path}」父目录失败: {err}"))
        })?;
        if !canon_dir.starts_with(&canon_root) {
            return Err(AppError::invalid_input(format!(
                "路径「{display_path}」的父目录逃逸出仓库工作区根目录，已拒绝恢复"
            )));
        }
        current_pinned = platform::open_pinned_directory_nofollow(&cursor).map_err(|err| {
            AppError::invalid_input(format!(
                "钉住路径「{display_path}」父目录失败（可能为符号链接或重解析点）: {err}"
            ))
        })?;
    }

    let full_path = cursor.join(&leaf_name);
    Ok((current_pinned, leaf_name, full_path))
}

/// 纯词法路径归一化（供悬空符号链接仓内越界判定使用）
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if depth > 0 {
                    out.pop();
                    depth -= 1;
                } else {
                    out.push("..");
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
                depth += 1;
            }
        }
    }
    out
}

/// 校验符号链接目标不指向工作区根目录外部（与正向 Discard 安全边界同源，P0-05 / P1-10）
pub(crate) fn ensure_symlink_target_within_worktree(
    canonical_worktree_root: &Path,
    link_full_path: &Path,
    link_target: &Path,
    display_path: &str,
) -> Result<(), AppError> {
    let resolved = if link_target.is_absolute() {
        normalize_lexical(link_target)
    } else {
        let parent = link_full_path.parent().unwrap_or(canonical_worktree_root);
        normalize_lexical(&parent.join(link_target))
    };
    let canon_root_lex = normalize_lexical(canonical_worktree_root);
    let stays_inside = match fs::canonicalize(&resolved) {
        Ok(canon_target) => canon_target.starts_with(canonical_worktree_root),
        Err(_) => {
            resolved.starts_with(canonical_worktree_root) || resolved.starts_with(&canon_root_lex)
        }
    };
    if !stays_inside {
        return Err(AppError::invalid_input(format!(
            "符号链接「{display_path}」目标指向仓库工作区外部，出于安全保护已拒绝操作"
        )));
    }
    Ok(())
}

/// 同步流式采集单条工作区路径的精确指纹（含完整权限位、xattr、ACL、符号链接目标与目录树权限，O(1) 内存，P0-05 / P0-10 / P1-08）
pub(crate) fn probe_worktree_entry_fingerprint_sync(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
) -> Result<CapturedWorktreeEntryFingerprint, AppError> {
    let display_path = String::from_utf8_lossy(raw_path_bytes).into_owned();
    let (pinned_parent, leaf_name, full_path) =
        match probe_safe_parent_chain_nofollow(worktree_root, raw_path_bytes, &display_path)? {
            SafeParentProbeOutcome::AncestorMissing
            | SafeParentProbeOutcome::BlockedByRegularAncestorFile => {
                return Ok(CapturedWorktreeEntryFingerprint::Missing);
            }
            SafeParentProbeOutcome::Pinned {
                pinned_parent,
                leaf_name,
                full_path,
            } => (pinned_parent, leaf_name, full_path),
        };

    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(CapturedWorktreeEntryFingerprint::Missing);
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取工作区路径「{display_path}」元数据失败: {err}"
            )));
        }
    };
    let is_reparse = platform::is_symlink_or_reparse_point(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "检查工作区路径「{display_path}」重解析点属性失败: {err}"
        ))
    })?;

    if meta.file_type().is_symlink() || is_reparse {
        let target = fs::read_link(&full_path).map_err(|err| {
            AppError::io_error(format!(
                "读取符号链接「{display_path}」目标失败: {err}"
            ))
        })?;
        let target_sha256 = sha256_bytes_hex(target.as_os_str().as_encoded_bytes());
        let xattrs = platform::read_symlink_xattrs_nofollow(&full_path).map_err(|err| {
            AppError::io_error(format!(
                "读取符号链接「{display_path}」扩展属性失败: {err}"
            ))
        })?;
        let xattrs_digest = reader::compute_xattrs_digest_from_list(&xattrs);
        return Ok(CapturedWorktreeEntryFingerprint::Symlink {
            target_sha256,
            xattrs_digest,
        });
    }

    if meta.file_type().is_file() {
        let opened = pinned_parent
            .open_child_regular_file_nofollow_os(&leaf_name, false)
            .map_err(|err| {
                AppError::io_error(format!(
                    "非跟随打开工作区文件「{display_path}」采集指纹失败: {err}"
                ))
            })?;
        let Some((_info, mut file)) = opened else {
            return Ok(CapturedWorktreeEntryFingerprint::Missing);
        };
        let file_meta = file.metadata().map_err(|err| {
            AppError::io_error(format!("读取文件「{display_path}」权限失败: {err}"))
        })?;
        let permissions_mode = platform::permissions_mode_fingerprint(&file_meta.permissions());
        let xattrs = platform::read_file_xattrs(&file).map_err(|err| {
            AppError::io_error(format!("读取文件「{display_path}」扩展属性失败: {err}"))
        })?;
        let xattrs_digest = reader::compute_xattrs_digest_from_list(&xattrs);
        let acl = platform::read_file_acl(&file).map_err(|err| {
            AppError::io_error(format!("读取文件「{display_path}」文件级 ACL 失败: {err}"))
        })?;
        let acl_sha256 = acl.as_deref().map(sha256_bytes_hex);
        let (byte_len, content_sha256) = hash_open_file_streaming(&mut file, &display_path)?;
        return Ok(CapturedWorktreeEntryFingerprint::RegularFile {
            byte_len,
            content_sha256,
            permissions_mode,
            xattrs_digest,
            acl_sha256,
        });
    }

    if meta.file_type().is_dir() {
        let permissions_mode = platform::permissions_mode_fingerprint(&meta.permissions());
        let entries_sha256 = hash_directory_tree_sync(&full_path)?;
        return Ok(CapturedWorktreeEntryFingerprint::Directory {
            entries_sha256,
            permissions_mode,
        });
    }

    Err(AppError::io_error(format!(
        "工作区路径「{display_path}」为不受支持的特殊文件类型"
    )))
}

/// 在字节上限保护下捕获单条工作区路径的完整可恢复快照（含常规文件权限/xattr/ACL、符号链接与含空子目录/链接的未跟踪目录，P0-05 / P0-10 / P1-10 / P1-11）
pub(crate) fn capture_worktree_entry_state_sync(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
    display_path: &str,
    store: &UndoStackStore,
    accumulated_bytes: &mut usize,
) -> Result<CapturedWorktreeEntryState, AppError> {
    let canon_root = fs::canonicalize(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "规范化仓库工作区根目录 '{}' 失败: {err}",
            worktree_root.display()
        ))
    })?;
    let (pinned_parent, leaf_name, full_path) =
        match probe_safe_parent_chain_nofollow(&canon_root, raw_path_bytes, display_path)? {
            SafeParentProbeOutcome::AncestorMissing
            | SafeParentProbeOutcome::BlockedByRegularAncestorFile => {
                return Ok(CapturedWorktreeEntryState::Missing);
            }
            SafeParentProbeOutcome::Pinned {
                pinned_parent,
                leaf_name,
                full_path,
            } => (pinned_parent, leaf_name, full_path),
        };

    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(CapturedWorktreeEntryState::Missing);
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "采集工作区路径「{display_path}」写前状态失败: {err}"
            )));
        }
    };
    let is_reparse = platform::is_symlink_or_reparse_point(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "检查工作区路径「{display_path}」重解析点属性失败: {err}"
        ))
    })?;

    if meta.file_type().is_symlink() || is_reparse {
        let target = fs::read_link(&full_path).map_err(|err| {
            AppError::io_error(format!(
                "读取符号链接「{display_path}」目标失败: {err}"
            ))
        })?;
        ensure_symlink_target_within_worktree(&canon_root, &full_path, &target, display_path)?;
        let target_is_dir = fs::metadata(&full_path).is_ok_and(|m| m.is_dir());
        let target_bytes = target.as_os_str().as_encoded_bytes();
        *accumulated_bytes = accumulated_bytes
            .saturating_add(raw_path_bytes.len())
            .saturating_add(target_bytes.len())
            .saturating_add(64);
        store.check_entry_bytes_within_limit(*accumulated_bytes)?;
        let target_sha256 = sha256_bytes_hex(target_bytes);
        return Ok(CapturedWorktreeEntryState::Symlink {
            target,
            target_is_dir,
            target_sha256,
        });
    }

    if meta.file_type().is_file() {
        let opened = pinned_parent
            .open_child_regular_file_nofollow_os(&leaf_name, false)
            .map_err(|err| {
                AppError::io_error(format!(
                    "非跟随打开工作区文件「{display_path}」写前备份失败: {err}"
                ))
            })?;
        let Some((_info, mut file)) = opened else {
            return Ok(CapturedWorktreeEntryState::Missing);
        };
        let file_meta = file.metadata().map_err(|err| {
            AppError::io_error(format!("读取文件「{display_path}」元数据失败: {err}"))
        })?;
        let byte_len = file_meta.len();
        store.check_file_size_within_limit(display_path, byte_len)?;
        let cfg = store.config();
        let remaining_entry_budget = cfg
            .max_entry_total_bytes
            .saturating_sub(accumulated_bytes.saturating_add(raw_path_bytes.len()));
        if byte_len > remaining_entry_budget as u64 {
            store.check_entry_bytes_within_limit(
                accumulated_bytes
                    .saturating_add(raw_path_bytes.len())
                    .saturating_add(byte_len as usize),
            )?;
        }

        // R2-14：严格按单文件上限与剩余条目预算的较小值执行有界流式读取（最多读 cap + 1 字节即中止），杜绝增长中文件突破内存上限
        let content = read_file_bounded_strict(
            &mut file,
            display_path,
            store,
            *accumulated_bytes,
            raw_path_bytes.len(),
        )?;

        let permissions = file_meta.permissions();
        let permissions_mode = platform::permissions_mode_fingerprint(&permissions);
        let xattrs = platform::read_file_xattrs(&file).map_err(|err| {
            AppError::io_error(format!("读取文件「{display_path}」扩展属性失败: {err}"))
        })?;
        let acl = platform::read_file_acl(&file).map_err(|err| {
            AppError::io_error(format!("读取文件「{display_path}」文件级 ACL 失败: {err}"))
        })?;
        let acl_sha256 = acl.as_deref().map(sha256_bytes_hex);

        let xattr_bytes = xattrs
            .iter()
            .fold(0usize, |acc, (k, v)| acc.saturating_add(k.len()).saturating_add(v.len()));
        let acl_bytes = acl.as_ref().map_or(0, Vec::len);
        *accumulated_bytes = accumulated_bytes
            .saturating_add(raw_path_bytes.len())
            .saturating_add(content.len())
            .saturating_add(xattr_bytes)
            .saturating_add(acl_bytes)
            .saturating_add(128);
        store.check_entry_bytes_within_limit(*accumulated_bytes)?;

        let content_sha256 = sha256_bytes_hex(&content);
        return Ok(CapturedWorktreeEntryState::RegularFile {
            content,
            content_sha256,
            permissions_mode,
            permissions,
            xattrs,
            acl,
            acl_sha256,
        });
    }

    if meta.file_type().is_dir() {
        let root_permissions = meta.permissions();
        let root_permissions_mode = platform::permissions_mode_fingerprint(&root_permissions);
        let mut subdirs = Vec::new();
        let mut files = Vec::new();
        let mut symlinks = Vec::new();
        collect_dir_tree_recursive(
            &canon_root,
            &full_path,
            raw_path_bytes,
            store,
            accumulated_bytes,
            &mut subdirs,
            &mut files,
            &mut symlinks,
        )?;
        subdirs.sort_by(|a, b| a.raw_path_bytes.cmp(&b.raw_path_bytes));
        files.sort_by(|a, b| a.raw_path_bytes.cmp(&b.raw_path_bytes));
        symlinks.sort_by(|a, b| a.raw_path_bytes.cmp(&b.raw_path_bytes));
        let entries_sha256 = hash_directory_tree_sync(&full_path)?;
        return Ok(CapturedWorktreeEntryState::UntrackedDirectory {
            root_permissions_mode,
            root_permissions,
            subdirs,
            files,
            symlinks,
            entries_sha256,
        });
    }

    Err(AppError::invalid_input(format!(
        "路径「{display_path}」为不支持的特殊文件系统对象"
    )))
}

#[allow(clippy::too_many_arguments)]
fn collect_dir_tree_recursive(
    canon_worktree_root: &Path,
    dir_path: &Path,
    prefix_raw: &[u8],
    store: &UndoStackStore,
    accumulated_bytes: &mut usize,
    subdirs: &mut Vec<CapturedDirSubdir>,
    files: &mut Vec<CapturedDirChildFile>,
    symlinks: &mut Vec<CapturedDirChildSymlink>,
) -> Result<(), AppError> {
    let pinned_dir = platform::open_pinned_directory_nofollow(dir_path).map_err(|err| {
        AppError::io_error(format!(
            "钉住目录 '{}' 采集写前快照失败: {err}",
            dir_path.display()
        ))
    })?;
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir_path)
        .map_err(|err| {
            AppError::io_error(format!("枚举目录 '{}' 失败: {err}", dir_path.display()))
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| AppError::io_error(format!("读取目录项失败: {err}")))?;
    entries.sort_by_key(fs::DirEntry::file_name);

    for entry in entries {
        let name = entry.file_name();
        if name.to_string_lossy().eq_ignore_ascii_case(".git") {
            return Err(AppError::invalid_input(format!(
                "目录 '{}' 内部包含嵌套 Git 仓库标记 .git，已拒绝递归备份",
                String::from_utf8_lossy(prefix_raw)
            )));
        }
        let mut child_raw =
            Vec::with_capacity(prefix_raw.len() + 1 + name.as_encoded_bytes().len());
        child_raw.extend_from_slice(prefix_raw);
        child_raw.push(b'/');
        child_raw.extend_from_slice(name.as_encoded_bytes());
        let child_disp = String::from_utf8_lossy(&child_raw).into_owned();
        let child_path = entry.path();
        let meta = fs::symlink_metadata(&child_path)
            .map_err(|err| AppError::io_error(format!("读取子项「{child_disp}」元数据失败: {err}")))?;
        let is_reparse = platform::is_symlink_or_reparse_point(&child_path).map_err(|err| {
            AppError::io_error(format!("检查子项「{child_disp}」重解析点属性失败: {err}"))
        })?;

        if meta.file_type().is_symlink() || is_reparse {
            let target = fs::read_link(&child_path).map_err(|err| {
                AppError::io_error(format!("读取目录内符号链接「{child_disp}」目标失败: {err}"))
            })?;
            ensure_symlink_target_within_worktree(
                canon_worktree_root,
                &child_path,
                &target,
                &child_disp,
            )?;
            let target_is_dir = fs::metadata(&child_path).is_ok_and(|m| m.is_dir());
            *accumulated_bytes = accumulated_bytes
                .saturating_add(child_raw.len())
                .saturating_add(target.as_os_str().as_encoded_bytes().len())
                .saturating_add(64);
            store.check_entry_bytes_within_limit(*accumulated_bytes)?;
            symlinks.push(CapturedDirChildSymlink {
                raw_path_bytes: child_raw,
                target,
                target_is_dir,
            });
        } else if meta.file_type().is_dir() {
            let perms = meta.permissions();
            let permissions_mode = platform::permissions_mode_fingerprint(&perms);
            *accumulated_bytes = accumulated_bytes
                .saturating_add(child_raw.len())
                .saturating_add(64);
            store.check_entry_bytes_within_limit(*accumulated_bytes)?;
            subdirs.push(CapturedDirSubdir {
                raw_path_bytes: child_raw.clone(),
                permissions_mode,
                permissions: perms,
            });
            collect_dir_tree_recursive(
                canon_worktree_root,
                &child_path,
                &child_raw,
                store,
                accumulated_bytes,
                subdirs,
                files,
                symlinks,
            )?;
        } else if meta.file_type().is_file() {
            let opened = pinned_dir
                .open_child_regular_file_nofollow_os(&name, false)
                .map_err(|err| {
                    AppError::io_error(format!("非跟随打开目录子文件「{child_disp}」失败: {err}"))
                })?;
            let Some((_info, mut file)) = opened else {
                continue;
            };
            let fmeta = file.metadata().map_err(|err| {
                AppError::io_error(format!("读取目录子文件「{child_disp}」元数据失败: {err}"))
            })?;
            store.check_file_size_within_limit(&child_disp, fmeta.len())?;
            // R2-14：严格有界流式读取目录子文件，杜绝读取期间文件增长撑爆内存
            let content = read_file_bounded_strict(
                &mut file,
                &child_disp,
                store,
                *accumulated_bytes,
                child_raw.len(),
            )?;

            let perms = fmeta.permissions();
            let permissions_mode = platform::permissions_mode_fingerprint(&perms);
            let xattrs = platform::read_file_xattrs(&file).map_err(|err| {
                AppError::io_error(format!("读取目录子文件「{child_disp}」扩展属性失败: {err}"))
            })?;
            let acl = platform::read_file_acl(&file).map_err(|err| {
                AppError::io_error(format!("读取目录子文件「{child_disp}」ACL 失败: {err}"))
            })?;
            let xattr_bytes = xattrs
                .iter()
                .fold(0usize, |acc, (k, v)| acc.saturating_add(k.len()).saturating_add(v.len()));
            *accumulated_bytes = accumulated_bytes
                .saturating_add(child_raw.len())
                .saturating_add(content.len())
                .saturating_add(xattr_bytes)
                .saturating_add(acl.as_ref().map_or(0, Vec::len))
                .saturating_add(128);
            store.check_entry_bytes_within_limit(*accumulated_bytes)?;
            files.push(CapturedDirChildFile {
                raw_path_bytes: child_raw,
                content,
                permissions_mode,
                permissions: perms,
                xattrs,
                acl,
            });
        } else {
            return Err(AppError::invalid_input(format!(
                "目录子项「{child_disp}」为不支持的特殊文件类型，已跳过记录"
            )));
        }
    }
    Ok(())
}

/// 严格按单文件字节上限与单条撤销记录剩余预算的较小值执行有界流式读取（最多读取 `cap + 1` 字节，绝不先完整读入再检查，R2-14）
fn read_file_bounded_strict(
    file: &mut fs::File,
    display_path: &str,
    store: &UndoStackStore,
    accumulated_bytes: usize,
    path_bytes_len: usize,
) -> Result<Vec<u8>, AppError> {
    let cfg = store.config();
    let base_used = accumulated_bytes.saturating_add(path_bytes_len);
    if base_used > cfg.max_entry_total_bytes {
        store.check_entry_bytes_within_limit(base_used)?;
    }
    let remaining_entry = (cfg.max_entry_total_bytes - base_used) as u64;
    let hard_cap = cfg.max_file_bytes.min(remaining_entry);

    let mut content = Vec::new();
    let mut buf = vec![0u8; FILE_HASH_CHUNK_BYTES];
    loop {
        let max_left = (hard_cap.saturating_add(1)).saturating_sub(content.len() as u64);
        if max_left == 0 {
            break;
        }
        let to_read = (buf.len() as u64).min(max_left) as usize;
        match file.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                content.extend_from_slice(&buf[..n]);
                if content.len() as u64 > cfg.max_file_bytes {
                    store.check_file_size_within_limit(display_path, content.len() as u64)?;
                }
                if base_used.saturating_add(content.len()) > cfg.max_entry_total_bytes {
                    store.check_entry_bytes_within_limit(base_used.saturating_add(content.len()))?;
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "有界流式读取工作区文件「{display_path}」写前内容失败: {err}"
                )));
            }
        }
    }
    Ok(content)
}

/// 从已打开常规文件流式计算长度与 SHA-256
pub(crate) fn hash_open_file_streaming(
    file: &mut fs::File,
    display_path: &str,
) -> Result<(u64, String), AppError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FILE_HASH_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok((total, hasher.finalize_hex())),
            Ok(n) => {
                hasher.update(&buf[..n]);
                total = total.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取文件「{display_path}」计算指纹失败: {err}"
                )));
            }
        }
    }
}

fn hash_directory_tree_sync(dir_path: &Path) -> Result<String, AppError> {
    let mut hasher = Sha256::new();
    hash_directory_tree_inner(dir_path, b"", &mut hasher)?;
    Ok(hasher.finalize_hex())
}

fn hash_directory_tree_inner(
    dir_path: &Path,
    prefix: &[u8],
    hasher: &mut Sha256,
) -> Result<(), AppError> {
    let pinned = platform::open_pinned_directory_nofollow(dir_path)
        .map_err(|err| AppError::io_error(format!("钉住目录扫描指纹失败: {err}")))?;
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(dir_path)
        .map_err(|err| AppError::io_error(format!("扫描目录指纹失败: {err}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| AppError::io_error(format!("读取目录项失败: {err}")))?;
    entries.sort_by_key(fs::DirEntry::file_name);

    for entry in entries {
        let name = entry.file_name();
        let mut rel = Vec::with_capacity(prefix.len() + 1 + name.as_encoded_bytes().len());
        if !prefix.is_empty() {
            rel.extend_from_slice(prefix);
            rel.push(b'/');
        }
        rel.extend_from_slice(name.as_encoded_bytes());
        let child_path = entry.path();
        let meta = fs::symlink_metadata(&child_path)
            .map_err(|err| AppError::io_error(format!("读取目录子项元数据失败: {err}")))?;
        let is_reparse = platform::is_symlink_or_reparse_point(&child_path)
            .map_err(|err| AppError::io_error(format!("检查目录子项重解析点失败: {err}")))?;
        hasher.update(&rel);
        hasher.update(b"\0");
        if meta.file_type().is_symlink() || is_reparse {
            let target = fs::read_link(&child_path)
                .map_err(|err| AppError::io_error(format!("读取目录内符号链接失败: {err}")))?;
            hasher.update(b"L:");
            hasher.update(target.as_os_str().as_encoded_bytes());
            hasher.update(b"\0");
        } else if meta.file_type().is_dir() {
            let perm_mode = platform::permissions_mode_fingerprint(&meta.permissions());
            hasher.update(format!("D:{perm_mode:o}\0").as_bytes());
            hash_directory_tree_inner(&child_path, &rel, hasher)?;
        } else if meta.file_type().is_file() {
            let opened = pinned
                .open_child_regular_file_nofollow_os(&name, false)
                .map_err(|err| AppError::io_error(format!("打开目录子文件计算指纹失败: {err}")))?;
            if let Some((_info, mut f)) = opened {
                let fmeta = f
                    .metadata()
                    .map_err(|err| AppError::io_error(format!("读取目录子文件权限失败: {err}")))?;
                let perm_mode = platform::permissions_mode_fingerprint(&fmeta.permissions());
                let xattrs = platform::read_file_xattrs(&f).map_err(|err| {
                    AppError::io_error(format!("读取目录子文件扩展属性失败: {err}"))
                })?;
                let x_dig = reader::compute_xattrs_digest_from_list(&xattrs);
                let acl = platform::read_file_acl(&f)
                    .map_err(|err| AppError::io_error(format!("读取目录子文件 ACL 失败: {err}")))?;
                let acl_sha = acl.as_deref().map(sha256_bytes_hex);
                let (len, digest) =
                    hash_open_file_streaming(&mut f, &String::from_utf8_lossy(&rel))?;
                hasher.update(
                    format!(
                        "F:{len}:{perm_mode:o}:{digest}:{}:{}\0",
                        super::types::encode_hex_32(&x_dig),
                        acl_sha.as_deref().unwrap_or("none")
                    )
                    .as_bytes(),
                );
            }
        }
    }
    Ok(())
}

/// 逐项带取消/关仓/指纹重验地安全移除工作区路径（严禁 `remove_dir_all`，自动清理变空父目录，返回实际执行了删除的路径列表，P0-05 / P0-06 / P0-11 / P1-08 / R2-17）
pub(crate) async fn remove_worktree_paths_guarded_async(
    guard: WorktreeRestoreGuard,
    paths: Vec<Vec<u8>>,
    prune_empty_parents: bool,
) -> Result<Vec<Vec<u8>>, AppError> {
    let (removed_entries, err_opt) =
        remove_worktree_paths_guarded_tracking_progress(guard, paths, prune_empty_parents).await?;
    if let Some(err) = err_opt {
        return Err(err);
    }
    Ok(removed_entries.into_iter().map(|(p, _)| p).collect())
}

/// 逐项带进度追踪的工作区写入/移除结果：`(实际落盘或已移除路径及其确定性指纹列表, 中途触发的首个错误)`（R4-02 / R4-03）
pub(crate) type GuardedWorktreeBatchOutcome = (
    Vec<(Vec<u8>, CapturedWorktreeEntryFingerprint)>,
    Option<AppError>,
);

/// 逐项带取消/关仓/指纹重验安全移除工作区路径，并实时返回已实际移除的路径与确定性 `Missing` 指纹以及首个错误（R4-02 / R4-03）
pub(crate) async fn remove_worktree_paths_guarded_tracking_progress(
    guard: WorktreeRestoreGuard,
    paths: Vec<Vec<u8>>,
    prune_empty_parents: bool,
) -> Result<GuardedWorktreeBatchOutcome, AppError> {
    tokio::task::spawn_blocking(
        move || -> Result<GuardedWorktreeBatchOutcome, AppError> {
            let display_all: Vec<String> = paths
                .iter()
                .map(|p| String::from_utf8_lossy(p).into_owned())
                .collect();
            let mut completed = Vec::with_capacity(paths.len());
            let mut removed_entries: Vec<(Vec<u8>, CapturedWorktreeEntryFingerprint)> = Vec::new();

            for (idx, raw) in paths.iter().enumerate() {
                let display_path = &display_all[idx];
                let remaining = &display_all[idx + 1..];
                #[cfg(test)]
                super::worktree_plan::fire_worktree_publish_item_hook_for_test(display_path);

                if let Err(err) = guard.check_pre_item(display_path, &completed, remaining) {
                    return Ok((removed_entries, Some(err)));
                }
                if let Err(err) =
                    guard.verify_item_fingerprint_unchanged(raw, display_path, &completed, remaining)
                {
                    return Ok((removed_entries, Some(err)));
                }

                let removed = match remove_single_worktree_entry_nofollow(
                    &guard.worktree_root,
                    raw,
                    display_path,
                    &guard.operation_id,
                    &completed,
                    remaining,
                ) {
                    Ok(v) => v,
                    Err(err) => return Ok((removed_entries, Some(err))),
                };
                if removed {
                    removed_entries.push((raw.clone(), CapturedWorktreeEntryFingerprint::Missing));
                }
                if prune_empty_parents {
                    prune_empty_parent_dirs_safe(&guard.worktree_root, raw);
                }
                completed.push(display_path.clone());
            }
            Ok((removed_entries, None))
        },
    )
    .await
    .map_err(|err| AppError::internal_error(format!("等待移除工作区文件任务失败: {err}")))?
}

/// 逐项带取消/关仓/指纹重验地安全原子恢复工作区文件/符号链接/未跟踪目录，返回实际改写了磁盘的路径列表（P0-05 / P0-06 / P0-10 / P0-11 / P1-10 / R2-17）
pub(crate) async fn restore_worktree_files_guarded_async(
    guard: WorktreeRestoreGuard,
    items: Vec<CapturedFileUndoItem>,
) -> Result<Vec<Vec<u8>>, AppError> {
    tokio::task::spawn_blocking(move || -> Result<Vec<Vec<u8>>, AppError> {
        let display_all: Vec<String> = items.iter().map(|i| i.display_path.clone()).collect();
        let mut completed = Vec::with_capacity(items.len());
        let mut mutated_paths: Vec<Vec<u8>> = Vec::new();

        for (idx, item) in items.into_iter().enumerate() {
            let remaining = &display_all[idx + 1..];
            #[cfg(test)]
            super::worktree_plan::fire_worktree_publish_item_hook_for_test(&item.display_path);

            guard.check_pre_item(&item.display_path, &completed, remaining)?;
            let live_fp = guard.verify_item_fingerprint_unchanged(
                &item.raw_path_bytes,
                &item.display_path,
                &completed,
                remaining,
            )?;

            let mutated = restore_single_worktree_entry_state_sync(
                &guard,
                &item.raw_path_bytes,
                &item.display_path,
                item.pre_state,
                &live_fp,
                &completed,
                remaining,
            )?;
            if mutated {
                mutated_paths.push(item.raw_path_bytes);
            }
            completed.push(item.display_path);
        }
        Ok(mutated_paths)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待恢复工作区文件任务失败: {err}")))?
}

/// 恢复单条工作区路径到指定的写前精确状态（绝不调用 `remove_dir_all`，已达目标状态时跳过写入并返回 `Ok(false)`，R2-17）
pub(crate) fn restore_single_worktree_entry_state_sync(
    guard: &WorktreeRestoreGuard,
    raw_path_bytes: &[u8],
    display_path: &str,
    pre_state: CapturedWorktreeEntryState,
    live_fp: &CapturedWorktreeEntryFingerprint,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<bool, AppError> {
    // R2-17：目标盘面本就 100% 处于所需状态（例如目标应为 Missing 且当前已为 Missing），不执行多余覆盖并返回 false
    if super::worktree_plan::worktree_state_matches_live_fingerprint(&pre_state, live_fp) {
        return Ok(false);
    }

    match pre_state {
        CapturedWorktreeEntryState::Missing => remove_single_worktree_entry_nofollow(
            &guard.worktree_root,
            raw_path_bytes,
            display_path,
            &guard.operation_id,
            completed_paths,
            remaining_paths,
        ),
        CapturedWorktreeEntryState::RegularFile {
            content,
            permissions_mode,
            permissions,
            xattrs,
            acl,
            ..
        } => {
            let (pinned_parent, leaf_name, full_path) = ensure_safe_parent_pinned_for_write(
                &guard.worktree_root,
                raw_path_bytes,
                display_path,
            )?;
            write_regular_file_atomic_verified(
                &pinned_parent,
                &leaf_name,
                &full_path,
                raw_path_bytes,
                &content,
                permissions_mode,
                &permissions,
                &xattrs,
                acl.as_deref(),
                display_path,
                guard,
                completed_paths,
                remaining_paths,
            )?;
            Ok(true)
        }
        CapturedWorktreeEntryState::Symlink {
            target,
            target_is_dir,
            ..
        } => {
            let (pinned_parent, leaf_name, full_path) = ensure_safe_parent_pinned_for_write(
                &guard.worktree_root,
                raw_path_bytes,
                display_path,
            )?;
            let canon_root = fs::canonicalize(&guard.worktree_root).map_err(|err| {
                AppError::io_error(format!("规范化工作区根目录失败: {err}"))
            })?;
            ensure_symlink_target_within_worktree(&canon_root, &full_path, &target, display_path)?;
            restore_symlink_entry_atomic_nofollow(
                &pinned_parent,
                &leaf_name,
                &full_path,
                raw_path_bytes,
                &target,
                target_is_dir,
                display_path,
                guard,
                completed_paths,
                remaining_paths,
            )?;
            Ok(true)
        }
        CapturedWorktreeEntryState::UntrackedDirectory {
            root_permissions_mode,
            root_permissions,
            subdirs,
            files,
            symlinks,
            ..
        } => restore_untracked_directory_sync(
            guard,
            raw_path_bytes,
            display_path,
            root_permissions_mode,
            &root_permissions,
            subdirs,
            files,
            symlinks,
            completed_paths,
            remaining_paths,
        ),
    }
}

/// 在已钉住的父目录上安全删除常规文件或符号链接；遇到目录时一律拒绝（严禁 `remove_dir_all`，返回是否实际执行了删除，P0-06 / R2-17）
fn remove_single_worktree_entry_nofollow(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
    display_path: &str,
    operation_id: &str,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<bool, AppError> {
    let (pinned_parent, leaf_name, full_path) =
        match probe_safe_parent_chain_nofollow(worktree_root, raw_path_bytes, display_path)? {
            SafeParentProbeOutcome::AncestorMissing
            | SafeParentProbeOutcome::BlockedByRegularAncestorFile => return Ok(false),
            SafeParentProbeOutcome::Pinned {
                pinned_parent,
                leaf_name,
                full_path,
            } => (pinned_parent, leaf_name, full_path),
        };

    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "检查待移除工作区路径「{display_path}」失败: {err}"
            )));
        }
    };
    let is_reparse = platform::is_symlink_or_reparse_point(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "检查待移除工作区路径「{display_path}」重解析点属性失败: {err}"
        ))
    })?;

    if !meta.file_type().is_symlink() && !is_reparse && meta.file_type().is_dir() {
        return Err(AppError::repo_conflict(
            format!(
                "目标路径「{display_path}」当前已被目录占用，为防止误删目录内无关文件已拒绝递归删除，请先手动移走该目录后再重试（已完成 {} 项）",
                completed_paths.len()
            ),
            Some(operation_id.to_string()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_target_occupied_by_directory",
            "stoppedAtPath": display_path,
            "completedPaths": completed_paths,
            "remainingPaths": remaining_paths,
        })));
    }

    let child_id = platform::symlink_file_identity(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "读取待移除工作区路径「{display_path}」物理身份失败: {err}"
        ))
    })?;
    let is_symlink = meta.file_type().is_symlink() || is_reparse;
    pinned_parent
        .verify_pinned_child_identity_nofollow(&leaf_name, child_id, false, is_symlink)
        .map_err(|err| {
            AppError::stale_state(
                format!("移除「{display_path}」前父目录或文件身份已漂移，已中止删除: {err}"),
                Some(operation_id.to_string()),
                None,
                None,
            )
        })?;

    fs::remove_file(&full_path).map_err(|err| {
        AppError::io_error(format!("移除工作区文件「{display_path}」失败: {err}"))
    })?;
    Ok(true)
}

/// 原子写回常规文件，并严格应用与读回核验权限位、xattr 与 ACL；刷盘完成后原子发布前再次重验目标完整内容指纹（P0-06 / P0-10 / R3-03）
#[allow(clippy::too_many_arguments)]
fn write_regular_file_atomic_verified(
    pinned_parent: &PinnedDirectoryHandle,
    leaf_name: &OsStr,
    full_path: &Path,
    raw_path_bytes: &[u8],
    content: &[u8],
    expected_permissions_mode: u32,
    permissions: &fs::Permissions,
    xattrs: &[(Vec<u8>, Vec<u8>)],
    acl: Option<&[u8]>,
    display_path: &str,
    guard: &WorktreeRestoreGuard,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<(), AppError> {
    // 检查目标位置当前状态：遇目录一律硬拒绝，严禁 remove_dir_all（P0-06）
    enum TargetKind {
        Missing,
        ExistingRegular(FileIdentity),
        ExistingSymlink(FileIdentity),
    }

    let target_kind = match fs::symlink_metadata(full_path) {
        Ok(meta) => {
            let is_reparse = platform::is_symlink_or_reparse_point(full_path).map_err(|err| {
                AppError::io_error(format!(
                    "检查目标路径「{display_path}」重解析点属性失败: {err}"
                ))
            })?;
            if !meta.file_type().is_symlink() && !is_reparse && meta.file_type().is_dir() {
                return Err(AppError::repo_conflict(
                    format!(
                        "目标路径「{display_path}」当前已被目录占用，为防止误删目录内无关文件已拒绝覆盖，请先手动移走该目录后再执行撤销"
                    ),
                    Some(guard.operation_id.clone()),
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_target_occupied_by_directory",
                    "stoppedAtPath": display_path,
                    "completedPaths": completed_paths,
                    "remainingPaths": remaining_paths,
                })));
            }
            let id = platform::symlink_file_identity(full_path).map_err(|err| {
                AppError::io_error(format!(
                    "读取目标路径「{display_path}」节点身份失败: {err}"
                ))
            })?;
            if meta.file_type().is_symlink() || is_reparse {
                TargetKind::ExistingSymlink(id)
            } else if meta.file_type().is_file() {
                TargetKind::ExistingRegular(id)
            } else {
                return Err(AppError::repo_conflict(
                    format!("目标路径「{display_path}」当前为特殊非普通文件类型，已拒绝覆盖"),
                    Some(guard.operation_id.clone()),
                    None,
                    None,
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => TargetKind::Missing,
        Err(err) => {
            return Err(AppError::io_error(format!(
                "检查目标路径「{display_path}」失败: {err}"
            )));
        }
    };

    struct TempCleanupGuard<'a> {
        pinned_parent: &'a PinnedDirectoryHandle,
        tmp_name: String,
        tmp_identity: FileIdentity,
        tmp_file: Option<fs::File>,
        armed: bool,
    }
    impl Drop for TempCleanupGuard<'_> {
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

    let mut created = None;
    for _ in 0..8 {
        let cand = format!(".turret-undo-tmp-{}", uuid::Uuid::new_v4().simple());
        match pinned_parent.create_child_file_exclusive_nofollow(&cand) {
            Ok((info, file)) => {
                created = Some((cand, info.identity, file));
                break;
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "创建恢复临时文件「{display_path}」失败: {err}"
                )));
            }
        }
    }
    let Some((tmp_name, tmp_identity, tmp_file)) = created else {
        return Err(AppError::io_error(format!(
            "无法分配独占恢复临时文件「{display_path}」"
        )));
    };
    let mut tmp_guard = TempCleanupGuard {
        pinned_parent,
        tmp_name: tmp_name.clone(),
        tmp_identity,
        tmp_file: Some(tmp_file),
        armed: true,
    };

    let dst = tmp_guard.tmp_file.as_mut().expect("tmp_file armed");
    dst.write_all(content).map_err(|err| {
        AppError::io_error(format!("写入恢复文件内容「{display_path}」失败: {err}"))
    })?;
    if !xattrs.is_empty() {
        platform::apply_and_verify_file_xattrs(dst, xattrs).map_err(|err| {
            AppError::io_error(format!(
                "恢复并核验文件「{display_path}」扩展属性或资源分支失败（已拒绝发布）: {err}"
            ))
        })?;
    }
    dst.set_permissions(permissions.clone()).map_err(|err| {
        AppError::io_error(format!(
            "恢复文件「{display_path}」权限位（{:04o}）失败，已拒绝发布以防静默放宽权限: {err}",
            expected_permissions_mode
        ))
    })?;
    let verified_meta = dst.metadata().map_err(|err| {
        AppError::io_error(format!(
            "读回核验恢复文件「{display_path}」权限失败（已拒绝发布）: {err}"
        ))
    })?;
    let actual_mode = platform::permissions_mode_fingerprint(&verified_meta.permissions());
    if actual_mode != expected_permissions_mode {
        return Err(AppError::io_error(format!(
            "恢复文件「{display_path}」权限读回校验不一致（预期 {:04o}，实际 {:04o}），已拒绝发布",
            expected_permissions_mode, actual_mode
        )));
    }
    platform::apply_and_verify_file_acl(dst, acl).map_err(|err| {
        AppError::io_error(format!(
            "恢复并核验文件「{display_path}」文件级 ACL 失败（已拒绝发布）: {err}"
        ))
    })?;
    dst.sync_all().map_err(|err| {
        AppError::io_error(format!("刷盘恢复文件「{display_path}」失败: {err}"))
    })?;

    // 临时文件就绪且刷盘完成后、原子发布紧邻前再次核验取消态、会话关闭态与目标完整内容指纹，
    // 彻底防止写入/刷盘期间编辑器原地保存同一文件（同 inode）被静默覆盖（P0-11 / R3-03）
    #[cfg(test)]
    super::worktree_plan::fire_worktree_after_temp_synced_hook_for_test(display_path);

    guard.check_pre_item(display_path, completed_paths, remaining_paths)?;
    let _ = guard.verify_item_fingerprint_unchanged(
        raw_path_bytes,
        display_path,
        completed_paths,
        remaining_paths,
    )?;

    let ready_file = tmp_guard.tmp_file.take().expect("tmp_file armed");
    match target_kind {
        TargetKind::Missing => {
            pinned_parent
                .publish_new_child_from_verified_temp_no_replace_nofollow(
                    &tmp_name,
                    tmp_identity,
                    ready_file,
                    leaf_name,
                )
                .map_err(|err| {
                    AppError::io_error(format!(
                        "无覆盖原子发布恢复文件「{display_path}」失败: {err}"
                    ))
                })?;
            tmp_guard.armed = false;
        }
        TargetKind::ExistingRegular(orig_id) => {
            pinned_parent
                .replace_existing_child_with_verified_temp_nofollow(
                    &tmp_name,
                    tmp_identity,
                    ready_file,
                    leaf_name,
                    orig_id,
                )
                .map_err(|err| {
                    AppError::io_error(format!(
                        "原子替换恢复文件「{display_path}」失败: {err}"
                    ))
                })?;
            tmp_guard.armed = false;
        }
        TargetKind::ExistingSymlink(link_id) => {
            drop(ready_file);
            pinned_parent
                .verify_pinned_child_identity_nofollow(leaf_name, link_id, false, true)
                .map_err(|err| {
                    AppError::stale_state(
                        format!("原子替换前目标符号链接「{display_path}」身份已变化: {err}"),
                        Some(guard.operation_id.clone()),
                        None,
                        None,
                    )
                })?;
            let tmp_full = pinned_parent.path().join(&tmp_name);
            platform::atomic_replace_file(&tmp_full, full_path).map_err(|err| {
                AppError::io_error(format!(
                    "原子替换符号链接恢复文件「{display_path}」失败: {err}"
                ))
            })?;
            tmp_guard.armed = false;
        }
    }
    Ok(())
}

/// 在已钉住父目录上安全恢复符号链接，并在发布紧邻前重验目标实时指纹（禁止覆盖目录，P0-06 / P0-10 / P1-10 / R3-03）
#[allow(clippy::too_many_arguments)]
pub(crate) fn restore_symlink_entry_atomic_nofollow(
    pinned_parent: &PinnedDirectoryHandle,
    _leaf_name: &OsStr,
    full_path: &Path,
    raw_path_bytes: &[u8],
    target: &Path,
    target_is_dir: bool,
    display_path: &str,
    guard: &WorktreeRestoreGuard,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<(), AppError> {
    let operation_id = &guard.operation_id;
    let existing = match fs::symlink_metadata(full_path) {
        Ok(meta) => {
            let is_reparse = platform::is_symlink_or_reparse_point(full_path).map_err(|err| {
                AppError::io_error(format!(
                    "检查目标路径「{display_path}」重解析点属性失败: {err}"
                ))
            })?;
            if !meta.file_type().is_symlink() && !is_reparse && meta.file_type().is_dir() {
                return Err(AppError::repo_conflict(
                    format!(
                        "目标路径「{display_path}」当前已被目录占用，拒绝以符号链接覆盖目录"
                    ),
                    Some(operation_id.to_string()),
                    None,
                    None,
                ));
            }
            Some(true)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(AppError::io_error(format!(
                "检查目标路径「{display_path}」状态失败: {err}"
            )));
        }
    };

    let live_parent_id = platform::symlink_file_identity(pinned_parent.path())
        .map_err(|err| AppError::io_error(format!("复核父目录身份失败: {err}")))?;
    if live_parent_id != pinned_parent.identity() {
        return Err(AppError::stale_state(
            format!("恢复符号链接「{display_path}」前父目录身份已漂移，已中止"),
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }

    if existing.is_none() {
        guard.check_pre_item(display_path, completed_paths, remaining_paths)?;
        let _ = guard.verify_item_fingerprint_unchanged(
            raw_path_bytes,
            display_path,
            completed_paths,
            remaining_paths,
        )?;
        platform::create_symlink_entry(target, full_path, target_is_dir).map_err(|err| {
            AppError::io_error(format!("重建符号链接「{display_path}」失败: {err}"))
        })?;
    } else {
        let tmp_name = format!(".turret-undo-sym-{}", uuid::Uuid::new_v4().simple());
        let tmp_link = pinned_parent.path().join(&tmp_name);
        platform::create_symlink_entry(target, &tmp_link, target_is_dir).map_err(|err| {
            AppError::io_error(format!("创建临时符号链接「{display_path}」失败: {err}"))
        })?;
        if let Err(err) = guard
            .check_pre_item(display_path, completed_paths, remaining_paths)
            .and_then(|()| {
                guard
                    .verify_item_fingerprint_unchanged(
                        raw_path_bytes,
                        display_path,
                        completed_paths,
                        remaining_paths,
                    )
                    .map(|_| ())
            })
        {
            let _ = fs::remove_file(&tmp_link);
            return Err(err);
        }
        if let Err(err) = platform::atomic_replace_file(&tmp_link, full_path) {
            let _ = fs::remove_file(&tmp_link);
            return Err(AppError::io_error(format!(
                "原子替换恢复符号链接「{display_path}」失败: {err}"
            )));
        }
    }

    // 读回核验符号链接目标一致
    let actual_target = fs::read_link(full_path).map_err(|err| {
        AppError::io_error(format!(
            "读回核验恢复后的符号链接「{display_path}」目标失败: {err}"
        ))
    })?;
    if actual_target != target {
        return Err(AppError::io_error(format!(
            "恢复后的符号链接「{display_path}」目标读回校验不一致"
        )));
    }
    Ok(())
}

/// 精确重建未跟踪目录（含空子目录、子文件逐项指纹核验、子符号链接与钉住句柄目录权限防软链逃逸，P1-10 / R2-06 / R2-07 / R3-12）
///
/// 返回 `Ok(true)` 仅当实际覆写了已存在的外部叶节点（常规文件或符号链接）或修改了已存在目录的权限；
/// 若仅补回缺失子文件/子目录/子链接且未覆写任何外部既有改动，返回 `Ok(false)`（R3-12）。
#[allow(clippy::too_many_arguments)]
fn restore_untracked_directory_sync(
    guard: &WorktreeRestoreGuard,
    root_raw_bytes: &[u8],
    display_path: &str,
    root_permissions_mode: u32,
    root_permissions: &fs::Permissions,
    subdirs: Vec<CapturedDirSubdir>,
    files: Vec<CapturedDirChildFile>,
    symlinks: Vec<CapturedDirChildSymlink>,
    completed_paths: &[String],
    remaining_paths: &[String],
) -> Result<bool, AppError> {
    let mut overwrote_existing = false;

    // 1. 确保根目录安全创建并立即钉住其内核目录句柄（R2-07 / R3-12）
    let (_pinned_parent, _leaf_name, root_full) =
        ensure_safe_parent_pinned_for_write(&guard.worktree_root, root_raw_bytes, display_path)?;
    let root_existing_mode: Option<u32> = match fs::symlink_metadata(&root_full) {
        Ok(meta) => {
            let is_reparse = platform::is_symlink_or_reparse_point(&root_full).map_err(|err| {
                AppError::io_error(format!("检查目录「{display_path}」重解析点属性失败: {err}"))
            })?;
            if meta.file_type().is_symlink() || is_reparse || !meta.file_type().is_dir() {
                return Err(AppError::repo_conflict(
                    format!("还原未跟踪目录「{display_path}」失败：该位置当前被非目录条目占用"),
                    Some(guard.operation_id.clone()),
                    None,
                    None,
                ));
            }
            Some(platform::permissions_mode_fingerprint(&meta.permissions()))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            fs::create_dir(&root_full).map_err(|err| {
                AppError::io_error(format!("重建未跟踪目录「{display_path}」失败: {err}"))
            })?;
            None
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "检查未跟踪目录「{display_path}」失败: {err}"
            )));
        }
    };
    let pinned_root_dir = platform::open_pinned_directory_nofollow(&root_full).map_err(|err| {
        AppError::stale_state(
            format!("钉住待恢复目录「{display_path}」失败（可能被并发替换为符号链接）: {err}"),
            Some(guard.operation_id.clone()),
            None,
            None,
        )
    })?;

    // 2. 按浅到深顺序重建全部子目录并立即钉住各自内核句柄（R2-07 / R3-12）
    struct PinnedSubdirPermTask {
        raw_path_bytes: Vec<u8>,
        full_path: PathBuf,
        display_path: String,
        pinned_dir: PinnedDirectoryHandle,
        existing_mode_before: Option<u32>,
        expected_mode: u32,
        perms: fs::Permissions,
    }
    let mut created_subdirs: Vec<PinnedSubdirPermTask> = Vec::with_capacity(subdirs.len());
    for sub in subdirs {
        let sub_disp = String::from_utf8_lossy(&sub.raw_path_bytes).into_owned();
        let (_p, _leaf, sub_full) = ensure_safe_parent_pinned_for_write(
            &guard.worktree_root,
            &sub.raw_path_bytes,
            &sub_disp,
        )?;
        let existing_mode_before = match fs::symlink_metadata(&sub_full) {
            Ok(meta) => {
                let is_reparse = platform::is_symlink_or_reparse_point(&sub_full).map_err(|err| {
                    AppError::io_error(format!("检查子目录「{sub_disp}」重解析点失败: {err}"))
                })?;
                if meta.file_type().is_symlink() || is_reparse || !meta.file_type().is_dir() {
                    return Err(AppError::repo_conflict(
                        format!("重建空子目录「{sub_disp}」失败：目标位置已被非目录或符号链接占用"),
                        Some(guard.operation_id.clone()),
                        None,
                        None,
                    ));
                }
                Some(platform::permissions_mode_fingerprint(&meta.permissions()))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir(&sub_full).map_err(|err| {
                    AppError::io_error(format!("重建子目录「{sub_disp}」失败: {err}"))
                })?;
                None
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "检查子目录「{sub_disp}」失败: {err}"
                )));
            }
        };
        let pinned_sub = platform::open_pinned_directory_nofollow(&sub_full).map_err(|err| {
            AppError::stale_state(
                format!("钉住子目录「{sub_disp}」失败（可能被替换为符号链接）: {err}"),
                Some(guard.operation_id.clone()),
                None,
                None,
            )
        })?;
        created_subdirs.push(PinnedSubdirPermTask {
            raw_path_bytes: sub.raw_path_bytes,
            full_path: sub_full,
            display_path: sub_disp,
            pinned_dir: pinned_sub,
            existing_mode_before,
            expected_mode: sub.permissions_mode,
            perms: sub.permissions,
        });
    }

    // 3. 逐项原子恢复目录内常规文件，每项前强制复核取消态、会话态与该子文件的实时指纹（R2-06 / R3-03 / R3-12）
    for child in files {
        let child_disp = String::from_utf8_lossy(&child.raw_path_bytes).into_owned();
        #[cfg(test)]
        super::worktree_plan::fire_worktree_publish_item_hook_for_test(&child_disp);

        guard.check_pre_item(&child_disp, completed_paths, remaining_paths)?;
        let child_live_fp = guard.verify_item_fingerprint_unchanged(
            &child.raw_path_bytes,
            &child_disp,
            completed_paths,
            remaining_paths,
        )?;
        let child_sha = sha256_bytes_hex(&child.content);
        let child_xattrs_digest = reader::compute_xattrs_digest_from_list(&child.xattrs);
        let child_acl_sha = child.acl.as_deref().map(sha256_bytes_hex);
        let already_matches = matches!(
            &child_live_fp,
            CapturedWorktreeEntryFingerprint::RegularFile {
                byte_len,
                content_sha256,
                permissions_mode,
                xattrs_digest,
                acl_sha256,
            } if *byte_len == child.content.len() as u64
                && content_sha256 == &child_sha
                && *permissions_mode == child.permissions_mode
                && *xattrs_digest == child_xattrs_digest
                && *acl_sha256 == child_acl_sha
        );
        if already_matches {
            continue;
        }
        let (pinned_p, leaf, child_full) = ensure_safe_parent_pinned_for_write(
            &guard.worktree_root,
            &child.raw_path_bytes,
            &child_disp,
        )?;
        write_regular_file_atomic_verified(
            &pinned_p,
            &leaf,
            &child_full,
            &child.raw_path_bytes,
            &child.content,
            child.permissions_mode,
            &child.permissions,
            &child.xattrs,
            child.acl.as_deref(),
            &child_disp,
            guard,
            completed_paths,
            remaining_paths,
        )?;
        // R3-12：仅当原位已存在外部文件/条目且被本次写回实际替换时计为覆写；单纯补回缺失子文件不计为覆写
        if !matches!(child_live_fp, CapturedWorktreeEntryFingerprint::Missing) {
            overwrote_existing = true;
        }
    }

    // 4. 逐项恢复目录内符号链接，每项前强制复核实时指纹（R2-06 / R3-03 / R3-12）
    let canon_root = fs::canonicalize(&guard.worktree_root)
        .map_err(|err| AppError::io_error(format!("规范化工作区根目录失败: {err}")))?;
    for link in symlinks {
        let link_disp = String::from_utf8_lossy(&link.raw_path_bytes).into_owned();
        #[cfg(test)]
        super::worktree_plan::fire_worktree_publish_item_hook_for_test(&link_disp);

        guard.check_pre_item(&link_disp, completed_paths, remaining_paths)?;
        let link_live_fp = guard.verify_item_fingerprint_unchanged(
            &link.raw_path_bytes,
            &link_disp,
            completed_paths,
            remaining_paths,
        )?;
        let link_target_sha = sha256_bytes_hex(link.target.as_os_str().as_encoded_bytes());
        let empty_xattrs = reader::compute_xattrs_digest_from_list(&[]);
        let already_matches = matches!(
            &link_live_fp,
            CapturedWorktreeEntryFingerprint::Symlink {
                target_sha256,
                xattrs_digest,
            } if target_sha256 == &link_target_sha && *xattrs_digest == empty_xattrs
        );
        if already_matches {
            continue;
        }
        let (pinned_p, leaf, link_full) = ensure_safe_parent_pinned_for_write(
            &guard.worktree_root,
            &link.raw_path_bytes,
            &link_disp,
        )?;
        ensure_symlink_target_within_worktree(&canon_root, &link_full, &link.target, &link_disp)?;
        restore_symlink_entry_atomic_nofollow(
            &pinned_p,
            &leaf,
            &link_full,
            &link.raw_path_bytes,
            &link.target,
            link.target_is_dir,
            &link_disp,
            guard,
            completed_paths,
            remaining_paths,
        )?;
        if !matches!(link_live_fp, CapturedWorktreeEntryFingerprint::Missing) {
            overwrote_existing = true;
        }
    }

    // 5. 自深到浅通过已钉住目录句柄恢复权限：设置前逐级复核祖先链与目标自身非符号链接且节点身份未变（R2-07 / R3-12）
    for sub_task in created_subdirs.into_iter().rev() {
        apply_and_verify_dir_permissions_pinned(
            &guard.worktree_root,
            &sub_task.raw_path_bytes,
            &sub_task.full_path,
            &sub_task.pinned_dir,
            sub_task.expected_mode,
            &sub_task.perms,
            &sub_task.display_path,
            &guard.operation_id,
        )?;
        if sub_task
            .existing_mode_before
            .is_some_and(|before_mode| before_mode != sub_task.expected_mode)
        {
            overwrote_existing = true;
        }
    }
    apply_and_verify_dir_permissions_pinned(
        &guard.worktree_root,
        root_raw_bytes,
        &root_full,
        &pinned_root_dir,
        root_permissions_mode,
        root_permissions,
        display_path,
        &guard.operation_id,
    )?;
    if root_existing_mode.is_some_and(|before_mode| before_mode != root_permissions_mode) {
        overwrote_existing = true;
    }
    Ok(overwrote_existing)
}

#[allow(clippy::too_many_arguments)]
fn apply_and_verify_dir_permissions_pinned(
    worktree_root: &Path,
    raw_path_bytes: &[u8],
    dir_path: &Path,
    pinned_dir: &PinnedDirectoryHandle,
    expected_mode: u32,
    perms: &fs::Permissions,
    display_path: &str,
    operation_id: &str,
) -> Result<(), AppError> {
    #[cfg(test)]
    super::worktree_plan::fire_worktree_publish_item_hook_for_test(&format!(
        "dir-perm:{display_path}"
    ));

    // 1. 再次校验整条祖先链非符号链接/重解析点且位于仓库工作区内（R2-07）
    match probe_safe_parent_chain_nofollow(worktree_root, raw_path_bytes, display_path)? {
        SafeParentProbeOutcome::Pinned { .. } => {}
        SafeParentProbeOutcome::AncestorMissing
        | SafeParentProbeOutcome::BlockedByRegularAncestorFile => {
            return Err(AppError::stale_state(
                format!(
                    "设置目录「{display_path}」权限前检测到其祖先目录已不存在或类型改变，已拒绝设置权限"
                ),
                Some(operation_id.to_string()),
                None,
                None,
            ));
        }
    }

    // 2. 校验路径本身仍为真实目录、非符号链接/重解析点且底层节点身份与创建时钉住的目录完全一致（R2-07）
    let meta = fs::symlink_metadata(dir_path).map_err(|err| {
        AppError::stale_state(
            format!("设置目录「{display_path}」权限前检查目标元数据失败: {err}"),
            Some(operation_id.to_string()),
            None,
            None,
        )
    })?;
    let is_reparse = platform::is_symlink_or_reparse_point(dir_path).map_err(|err| {
        AppError::io_error(format!(
            "设置目录「{display_path}」权限前检查重解析点属性失败: {err}"
        ))
    })?;
    if meta.file_type().is_symlink() || is_reparse || !meta.file_type().is_dir() {
        return Err(AppError::invalid_input(format!(
            "目录「{display_path}」在设置权限前已被替换为符号链接或非目录条目，为防止修改仓库外权限已拒绝操作"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_dir_permission_symlink_escape",
            "path": display_path,
        })));
    }
    let live_id = platform::symlink_file_identity(dir_path).map_err(|err| {
        AppError::io_error(format!(
            "设置目录「{display_path}」权限前读取节点身份失败: {err}"
        ))
    })?;
    if live_id != pinned_dir.identity() {
        return Err(AppError::stale_state(
            format!(
                "目录「{display_path}」的物理身份在批量恢复期间发生变化，已拒绝设置权限"
            ),
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }

    // 3. 通过已钉住目录句柄应用权限并读回核验（POSIX 走内核 fd fchmod/fstat，Windows 核验内核最终路径句柄）
    pinned_dir
        .set_permissions_verified(perms, expected_mode)
        .map_err(|err| {
            AppError::io_error(format!(
                "通过已钉住目录句柄恢复「{display_path}」权限位（{:04o}）失败: {err}",
                expected_mode
            ))
        })?;
    Ok(())
}

/// 在移除工作区文件后，仅对已变空的仓内普通父目录安全执行 `rmdir`（绝不删除非空目录或符号链接）
pub(crate) fn prune_empty_parent_dirs_safe(worktree_root: &Path, raw_path_bytes: &[u8]) {
    let Ok((_, segments)) = parse_safe_worktree_components(raw_path_bytes) else {
        return;
    };
    let Ok(canon_root) = fs::canonicalize(worktree_root) else {
        return;
    };
    if segments.len() <= 1 {
        return;
    }

    for depth in (1..segments.len()).rev() {
        let mut dir_path = canon_root.clone();
        for seg in &segments[..depth] {
            dir_path.push(seg);
        }
        let Some(parent_dir) = dir_path.parent() else {
            break;
        };
        let Some(dir_name) = dir_path.file_name() else {
            break;
        };
        let Ok(meta) = fs::symlink_metadata(&dir_path) else {
            break;
        };
        if meta.file_type().is_symlink()
            || platform::is_symlink_or_reparse_point(&dir_path).unwrap_or(true)
            || !meta.file_type().is_dir()
        {
            break;
        }
        let Ok(dir_id) = platform::symlink_file_identity(&dir_path) else {
            break;
        };
        let Ok(pinned_parent) = platform::open_pinned_directory_nofollow(parent_dir) else {
            break;
        };
        if pinned_parent
            .rmdir_child_dir_nofollow(dir_name, dir_id)
            .is_err()
        {
            break;
        }
    }
}

/// 计算字节切片的 64 位小写 SHA-256 十六进制摘要
pub(crate) fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}
