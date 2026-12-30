//! 文件 Discard 安全守卫：队列内父目录链钉住、目标内容指纹与身份绑定、大小写不敏感卷别名保护与未跟踪目录审计（P0-03 / P0-04 / P0-05 / P1-04）

use super::discard_index::{
    fold_path_case_key, fold_path_case_key_for_target, is_same_or_descendant,
    normalize_repo_path_separators_for_target, DiscardAuthoritativeView,
};
use super::stage_paths_guard::validate_single_write_path;
use crate::env_fix::CancellationToken;
use crate::git::reader::{self, Sha256, WorktreeTargetFingerprint};
use crate::ipc::{
    AppError, DiscardExpectedTarget, DiscardTargetKind, FileChangeStatus, RepoSnapshot,
};
use crate::platform::{self, FileIdentity, PinnedDirectoryHandle, PlatformTarget};
use crate::repo_manager::PreparedWorktreeBaseline;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// 有界目录钉住句柄池默认最大同时持有内核目录句柄数量（远低于进程 256 FD 上限，同时确保单文件及常规小批量全程持续锁住全部祖先目录，P1-R5-11 / P1-R6-10）
pub(super) const MAX_PINNED_DIR_HANDLES: usize = 64;

/// 本批次已跟踪恢复过程中创建的可信祖先目录注册表（同时按归一化路径键与“父目录物理身份 -> 子目录物理身份”索引，
/// 彻底兼容 macOS APFS 大小写敏感/不敏感模式下的 Unicode NFC/NFD 规范化等价父目录，同时严格拒绝外部新建目录，P1-R4-01 / P1-R5-02 / P1-R6-09）
#[derive(Debug, Default)]
pub(super) struct BatchCreatedAncestors {
    by_norm_key: HashMap<Vec<u8>, FileIdentity>,
    by_parent_id: HashMap<FileIdentity, HashSet<FileIdentity>>,
}

impl BatchCreatedAncestors {
    pub(super) fn is_empty(&self) -> bool {
        self.by_norm_key.is_empty() && self.by_parent_id.is_empty()
    }

    pub(super) fn record(
        &mut self,
        rel_dir: &Path,
        parent_id: FileIdentity,
        created_dir_id: FileIdentity,
        case_sensitive: bool,
    ) {
        let norm_key = normalize_ancestor_rel_key(rel_dir, case_sensitive);
        self.by_norm_key.entry(norm_key).or_insert(created_dir_id);
        self.by_parent_id
            .entry(parent_id)
            .or_default()
            .insert(created_dir_id);
    }

    pub(super) fn lookup_by_norm_key(&self, key: &[u8]) -> Option<FileIdentity> {
        self.by_norm_key.get(key).copied()
    }

    pub(super) fn is_created_child_under_parent(
        &self,
        parent_id: FileIdentity,
        child_dir_id: FileIdentity,
    ) -> bool {
        self.by_parent_id
            .get(&parent_id)
            .is_some_and(|set| set.contains(&child_dir_id))
    }
}

/// 按卷大小写敏感性生成祖先目录相对路径的归一化查找键（P1-R5-02 / P1-R5-11）：
/// - 大小写敏感卷保持各路径段原始字节精确匹配；
/// - 大小写不敏感卷折叠大小写，使 `Dir/a.txt` 与 `dir/b.txt` 共享同一物理重建父目录且避免重复打开句柄。
pub(super) fn normalize_ancestor_rel_key(rel_path: &Path, case_sensitive: bool) -> Vec<u8> {
    let mut raw = Vec::new();
    for comp in rel_path.components() {
        if let Component::Normal(seg) = comp {
            if !raw.is_empty() {
                raw.push(b'/');
            }
            raw.extend_from_slice(seg.as_encoded_bytes());
        }
    }
    if case_sensitive {
        raw
    } else {
        fold_path_case_key(&raw)
    }
}

/// 批量 Discard 有界 LRU 已核验父目录钉住句柄池（P1-R5-11 / P1-R6-09 / P1-R6-10）：
/// - 同批内共享相同祖先目录（含 APFS Unicode 等价物理目录）的多个目标复用同一个 `Arc<PinnedDirectoryHandle>`；
/// - 同时持有的内核目录句柄上限严格有界（默认 `64`），超过上限按 LRU 自动淘汰释放旧目录 FD，
///   在 `known_identities` 中持续记录全部已核验目录身份，重新打开时强制核验物理身份一致，彻底杜绝 256 FD 上限下不同父目录批量操作耗尽句柄；
/// - 每次复用或重新打开均核验当前磁盘目录非符号链接/非重解析点、规范路径在仓内且底层 `FileIdentity` 精确一致。
pub(super) struct PinnedAncestorDirPool {
    case_sensitive: bool,
    max_handles: usize,
    next_seq: u64,
    handles: HashMap<Vec<u8>, (u64, Arc<PinnedDirectoryHandle>)>,
    lru_order: BTreeMap<u64, Vec<u8>>,
    known_identities: HashMap<Vec<u8>, FileIdentity>,
    id_to_key: HashMap<FileIdentity, Vec<u8>>,
}

impl PinnedAncestorDirPool {
    pub(super) fn new(case_sensitive: bool) -> Self {
        Self::with_capacity(case_sensitive, MAX_PINNED_DIR_HANDLES)
    }

    pub(super) fn with_capacity(case_sensitive: bool, max_handles: usize) -> Self {
        Self {
            case_sensitive,
            max_handles: max_handles.max(2),
            next_seq: 0,
            handles: HashMap::new(),
            lru_order: BTreeMap::new(),
            known_identities: HashMap::new(),
            id_to_key: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn open_handle_count(&self) -> usize {
        self.handles.len()
    }

    fn touch_existing_key(&mut self, key: &[u8]) -> Option<Arc<PinnedDirectoryHandle>> {
        let (old_seq, handle) = self.handles.get_mut(key)?;
        let prev_seq = *old_seq;
        self.lru_order.remove(&prev_seq);
        self.next_seq = self.next_seq.saturating_add(1);
        let new_seq = self.next_seq;
        *old_seq = new_seq;
        let shared = Arc::clone(handle);
        self.lru_order.insert(new_seq, key.to_vec());
        Some(shared)
    }

    fn insert_handle(&mut self, key: Vec<u8>, shared: Arc<PinnedDirectoryHandle>) {
        let id = shared.identity();
        if let Some((old_seq, old_handle)) = self.handles.remove(&key) {
            self.lru_order.remove(&old_seq);
            if self.id_to_key.get(&old_handle.identity()) == Some(&key) {
                self.id_to_key.remove(&old_handle.identity());
            }
        }
        while self.handles.len() >= self.max_handles {
            let Some((_, oldest_key)) = self.lru_order.pop_first() else {
                break;
            };
            if let Some((_, evicted_handle)) = self.handles.remove(&oldest_key) {
                if self.id_to_key.get(&evicted_handle.identity()) == Some(&oldest_key) {
                    self.id_to_key.remove(&evicted_handle.identity());
                }
            }
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        self.lru_order.insert(seq, key.clone());
        self.known_identities.insert(key.clone(), id);
        self.id_to_key.insert(id, key.clone());
        self.handles.insert(key, (seq, shared));
    }

    fn verify_live_dir_matches_identity(
        dir_path: &Path,
        expected_id: FileIdentity,
        display_label: &str,
    ) -> Result<(), AppError> {
        let live_reparse = platform::is_symlink_or_reparse_point(dir_path).map_err(|err| {
            AppError::io_error(format!(
                "复核共享祖先目录 '{}' 符号链接属性失败，已拒绝操作: {err}",
                dir_path.display()
            ))
        })?;
        let live_meta = fs::symlink_metadata(dir_path).map_err(|err| {
            AppError::stale_state(
                format!(
                    "目标路径 '{display_label}' 的共享祖先目录 '{}' 不可访问: {err}",
                    dir_path.display()
                ),
                None,
                None,
                None,
            )
        })?;
        if live_reparse || live_meta.file_type().is_symlink() || !live_meta.file_type().is_dir() {
            return Err(AppError::invalid_input(format!(
                "目标路径 '{display_label}' 的祖先目录 '{}' 变为符号链接或非常规目录，已拒绝操作",
                dir_path.display()
            )));
        }
        let live_id = platform::symlink_file_identity(dir_path).map_err(|err| {
            AppError::io_error(format!(
                "复核共享祖先目录 '{}' 节点身份失败: {err}",
                dir_path.display()
            ))
        })?;
        if live_id != expected_id {
            return Err(AppError::stale_state(
                format!(
                    "目标路径 '{display_label}' 的共享祖先目录 '{}' 节点身份在批次执行期间发生变更，已中止操作",
                    dir_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        Ok(())
    }

    /// 获取或打开并钉住指定已存在常规目录（同批按卷大小写与物理节点身份复用，超过上限自动 LRU 淘汰防 FD 耗尽）
    pub(super) fn get_or_open(
        &mut self,
        canonical_worktree_root: &Path,
        dir_path: &Path,
        display_label: &str,
    ) -> Result<Arc<PinnedDirectoryHandle>, AppError> {
        let rel = dir_path
            .strip_prefix(canonical_worktree_root)
            .unwrap_or_else(|_| Path::new(""));
        let key = normalize_ancestor_rel_key(rel, self.case_sensitive);

        if let Some(existing_id) = self.handles.get(&key).map(|(_, h)| h.identity()) {
            Self::verify_live_dir_matches_identity(dir_path, existing_id, display_label)?;
            if let Some(shared) = self.touch_existing_key(&key) {
                return Ok(shared);
            }
        }

        // APFS Unicode 等价物理目录复用：若已存在同物理身份的活跃目录句柄，直接核验并复用
        if let Ok(live_id) = platform::symlink_file_identity(dir_path) {
            if let Some(alias_key) = self.id_to_key.get(&live_id).cloned() {
                Self::verify_live_dir_matches_identity(dir_path, live_id, display_label)?;
                if let Some(shared) = self.touch_existing_key(&alias_key) {
                    self.known_identities.insert(key, live_id);
                    return Ok(shared);
                }
            }
        }

        let expected_prev_id = self.known_identities.get(&key).copied();
        let pinned = platform::open_pinned_directory_nofollow(dir_path).map_err(|err| {
            AppError::invalid_input(format!(
                "钉住祖先目录 '{}' 失败（可能发生并发替换或文件描述符受限），已拒绝操作: {err}",
                dir_path.display()
            ))
        })?;
        if let Some(prev_id) = expected_prev_id {
            if pinned.identity() != prev_id {
                return Err(AppError::stale_state(
                    format!(
                        "目标路径 '{display_label}' 的祖先目录 '{}' 节点身份在重新打开复核时发生变化，已中止操作",
                        dir_path.display()
                    ),
                    None,
                    None,
                    None,
                ));
            }
        }
        let shared = Arc::new(pinned);
        self.insert_handle(key, Arc::clone(&shared));
        Ok(shared)
    }

    /// 按预期物理节点身份获取或重新钉住已核验祖先目录句柄，纳入有界共享池（P1-R5-02 / P1-R5-11 / P1-R6-09 / P1-R6-10）
    pub(super) fn get_or_open_expected_identity(
        &mut self,
        canonical_worktree_root: &Path,
        dir_path: &Path,
        expected_id: FileIdentity,
        display_label: &str,
    ) -> Result<Arc<PinnedDirectoryHandle>, AppError> {
        let rel = dir_path
            .strip_prefix(canonical_worktree_root)
            .unwrap_or_else(|_| Path::new(""));
        let key = normalize_ancestor_rel_key(rel, self.case_sensitive);

        if let Some(existing_id) = self.handles.get(&key).map(|(_, h)| h.identity()) {
            if existing_id == expected_id {
                Self::verify_live_dir_matches_identity(dir_path, expected_id, display_label)?;
                if let Some(shared) = self.touch_existing_key(&key) {
                    return Ok(shared);
                }
            }
            if let Some((old_seq, _)) = self.handles.remove(&key) {
                self.lru_order.remove(&old_seq);
            }
        }

        if let Some(alias_key) = self.id_to_key.get(&expected_id).cloned() {
            Self::verify_live_dir_matches_identity(dir_path, expected_id, display_label)?;
            if let Some(shared) = self.touch_existing_key(&alias_key) {
                self.known_identities.insert(key, expected_id);
                return Ok(shared);
            }
        }

        let pinned = platform::open_pinned_directory_nofollow(dir_path).map_err(|err| {
            AppError::stale_state(
                format!(
                    "重新钉住已核验祖先目录 '{}' 失败: {err}",
                    dir_path.display()
                ),
                None,
                None,
                None,
            )
        })?;
        if pinned.identity() != expected_id {
            return Err(AppError::stale_state(
                format!(
                    "目标路径 '{display_label}' 的祖先目录 '{}' 节点身份与预期不一致（可能已被外部替换），已中止操作",
                    dir_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        let shared = Arc::new(pinned);
        self.insert_handle(key, Arc::clone(&shared));
        Ok(shared)
    }

    #[cfg(test)]
    pub(super) fn handle_count(&self) -> usize {
        self.handles.len()
    }
}

/// 格式化跨平台底层文件节点身份令牌（用于前端确认锚点往返比对，P0-04）
pub(super) fn format_identity_token(id: FileIdentity) -> String {
    format!("{}:{}:{}", id.volume_id, id.file_id_high, id.file_id_low)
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

/// 校验符号链接条目不得指向仓库工作区根目录之外（检查异常时一律拒绝，绝不吞错，P0-05）
pub(super) fn ensure_symlink_stays_within_worktree(
    canonical_worktree_root: &Path,
    full_path: &Path,
    display_label: &str,
) -> Result<(), AppError> {
    let meta = fs::symlink_metadata(full_path).map_err(|err| {
        AppError::io_error(format!("读取路径 '{display_label}' 元数据失败: {err}"))
    })?;
    let is_reparse = platform::is_symlink_or_reparse_point(full_path).map_err(|err| {
        AppError::io_error(format!(
            "检查路径 '{display_label}' 符号链接/重解析点属性失败，已拒绝操作: {err}"
        ))
    })?;
    if !meta.file_type().is_symlink() && !is_reparse {
        return Ok(());
    }

    let link_target = fs::read_link(full_path).map_err(|err| {
        AppError::invalid_input(format!(
            "无法检查符号链接 '{display_label}' 目标，已拒绝操作: {err}"
        ))
    })?;
    let stays_inside = match fs::canonicalize(full_path) {
        Ok(canon_target) => canon_target.starts_with(canonical_worktree_root),
        Err(_) => {
            let resolved = if link_target.is_absolute() {
                normalize_lexical(&link_target)
            } else {
                let parent = full_path.parent().unwrap_or(canonical_worktree_root);
                normalize_lexical(&parent.join(&link_target))
            };
            let canon_root_lex = normalize_lexical(canonical_worktree_root);
            resolved.starts_with(canonical_worktree_root) || resolved.starts_with(&canon_root_lex)
        }
    };
    if !stays_inside {
        return Err(AppError::invalid_input(format!(
            "符号链接 '{display_label}' 指向仓库工作区外部，出于安全保护已拒绝操作"
        )));
    }
    Ok(())
}

/// 队列内持续核验的严格祖先目录身份链（与有界共享目录句柄池协作：小批量全程持有全部目录 FD，大批量不同父目录有界 LRU 按需重验打开，绝不耗尽 256 FD 上限，P0-03 / P0-05 / P1-R5-02 / P1-R5-11 / P1-R6-09 / P1-R6-10）
pub(super) struct PinnedWorktreeAncestorChain {
    /// 从工作区根起逐级核验过的全部已存在祖先目录规范路径与底层节点身份（至少包含工作区根自身，零 FD 占用）
    verified_ancestors: Vec<(PathBuf, FileIdentity)>,
    /// 若允许缺失祖先（仅已跟踪文件恢复）且中途遇到明确 `NotFound`，按浅到深记录所有原本缺失的祖先目录段
    missing_ancestor_segments: Vec<OsString>,
    /// 紧邻首个缺失子段名（与 `missing_ancestor_segments.first()` 同步）
    first_missing_child: Option<OsString>,
    /// 目标叶节点的裸文件名
    leaf_name: OsString,
}

impl PinnedWorktreeAncestorChain {
    /// 单路径独立打开并钉住全部父目录链（供单文件场景与辅助函数使用）
    pub(super) fn bind(
        canonical_worktree_root: &Path,
        rel_path: &Path,
        display_label: &str,
        allow_missing_ancestors: bool,
    ) -> Result<Self, AppError> {
        let case_sensitive = platform::is_dir_case_sensitive(canonical_worktree_root);
        let mut pool = PinnedAncestorDirPool::new(case_sensitive);
        Self::bind_with_pool(
            canonical_worktree_root,
            rel_path,
            display_label,
            allow_missing_ancestors,
            &mut pool,
        )
    }

    /// 逐级打开并经有界共享句柄池核验目标路径的全部父目录链（P0-03 / P0-05 / P1-R5-11 / P1-R6-10）：
    /// - 任一祖先存在但不是常规目录（普通文件、符号链接、重解析点、FIFO 等）一律拒绝；
    /// - 仅在 `allow_missing_ancestors == true` 时允许明确 `NotFound` 结束，其他任何错误立即拒绝；
    /// - 同批多个文件共享有界目录句柄池，不同父目录超出上限时自动淘汰释放旧 FD，绝不耗尽进程 FD。
    pub(super) fn bind_with_pool(
        canonical_worktree_root: &Path,
        rel_path: &Path,
        display_label: &str,
        allow_missing_ancestors: bool,
        pool: &mut PinnedAncestorDirPool,
    ) -> Result<Self, AppError> {
        let components: Vec<&OsStr> = rel_path
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(seg),
                _ => None,
            })
            .collect();
        if components.is_empty() {
            return Err(AppError::invalid_input("目标路径不能为空"));
        }

        let root_pinned = pool
            .get_or_open(
                canonical_worktree_root,
                canonical_worktree_root,
                display_label,
            )
            .map_err(|err| {
                AppError::io_error(format!(
                    "钉住仓库工作区根目录句柄失败，已拒绝操作: {}",
                    err.message
                ))
            })?;
        let mut verified_ancestors = Vec::with_capacity(components.len());
        verified_ancestors.push((
            canonical_worktree_root.to_path_buf(),
            root_pinned.identity(),
        ));

        let mut cursor = canonical_worktree_root.to_path_buf();
        let mut missing_ancestor_segments: Vec<OsString> = Vec::new();
        let mut first_missing_child: Option<OsString> = None;

        for (seg_idx, &seg) in components[..components.len() - 1].iter().enumerate() {
            cursor.push(seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    let is_reparse =
                        platform::is_symlink_or_reparse_point(&cursor).map_err(|err| {
                            AppError::io_error(format!(
                                "检查路径 '{display_label}' 祖先 '{}' 重解析点属性失败，已拒绝操作: {err}",
                                cursor.display()
                            ))
                        })?;
                    if meta.file_type().is_symlink() || is_reparse {
                        return Err(AppError::invalid_input(format!(
                            "目标路径 '{display_label}' 的祖先目录 '{}' 为符号链接或重解析点，已拒绝操作",
                            cursor.display()
                        )));
                    }
                    if !meta.file_type().is_dir() {
                        return Err(AppError::invalid_input(format!(
                            "目标路径 '{display_label}' 的祖先路径 '{}' 存在但不是目录，为防止恢复时永久删除阻挡文件已拒绝执行",
                            cursor.display()
                        )));
                    }
                    let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
                        AppError::io_error(format!(
                            "规范化祖先目录 '{}' 失败，已拒绝操作: {err}",
                            cursor.display()
                        ))
                    })?;
                    if !canon_dir.starts_with(canonical_worktree_root) {
                        return Err(AppError::invalid_input(format!(
                            "目标路径 '{display_label}' 的祖先目录逃逸出仓库工作区根，已拒绝操作"
                        )));
                    }
                    let pinned =
                        pool.get_or_open(canonical_worktree_root, &cursor, display_label)?;
                    verified_ancestors.push((cursor.clone(), pinned.identity()));
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    if allow_missing_ancestors {
                        missing_ancestor_segments = components[seg_idx..components.len() - 1]
                            .iter()
                            .map(|s| s.to_os_string())
                            .collect();
                        first_missing_child = missing_ancestor_segments.first().cloned();
                        break;
                    }
                    return Err(AppError::invalid_input(format!(
                        "目标路径 '{display_label}' 的父目录不存在，无法执行 Discard"
                    )));
                }
                Err(err) => {
                    return Err(AppError::invalid_input(format!(
                        "检查目标路径 '{display_label}' 祖先路径状态失败（可能被非目录文件阻挡或权限异常），已拒绝操作: {err}"
                    )));
                }
            }
        }

        Ok(Self {
            verified_ancestors,
            missing_ancestor_segments,
            first_missing_child,
            leaf_name: components[components.len() - 1].to_os_string(),
        })
    }

    /// 返回当前尚未钉住的各级缺失祖先目录相对于工作区根的路径（按由浅到深顺序，供同批次恢复记录可信目录，P1-R4-01）
    pub(super) fn missing_ancestor_rel_paths(&self, canonical_worktree_root: &Path) -> Vec<PathBuf> {
        if self.missing_ancestor_segments.is_empty() {
            return Vec::new();
        }
        let (last_path, _) = self
            .verified_ancestors
            .last()
            .expect("verified_ancestors always includes worktree root");
        let base_rel = last_path
            .strip_prefix(canonical_worktree_root)
            .unwrap_or_else(|_| Path::new(""))
            .to_path_buf();
        let mut cursor = base_rel;
        let mut out = Vec::with_capacity(self.missing_ancestor_segments.len());
        for seg in &self.missing_ancestor_segments {
            cursor.push(seg);
            out.push(cursor.clone());
        }
        out
    }

    /// 将本批次前序 `git restore` 已成功重建并记录身份的可信祖先目录重新绑定到当前链上
    /// （P1-R4-01 / P1-R5-02 / P1-R5-11 / P1-R6-09）：
    /// - 优先按卷大小写语义归一化路径键匹配（如 `Dir` 与 `dir`）；
    /// - 若路径键未直接命中（例如 macOS APFS 大小写敏感/不敏感模式下的 Unicode NFC/NFD 等价名 `café` 与 `cafe\u0301`），
    ///   检查当前父目录物理身份下磁盘实际目录的 `FileIdentity` 是否精确属于本批次在该父目录下刚创建的可信子目录集合；
    /// - 严格核验非符号链接、常规目录、位于仓内且实际 `FileIdentity` 精确匹配预期身份，绝不放行外部新建目录。
    pub(super) fn rebind_batch_created_ancestors(
        &mut self,
        canonical_worktree_root: &Path,
        batch_created: &BatchCreatedAncestors,
        case_sensitive: bool,
        pool: &mut PinnedAncestorDirPool,
        display_label: &str,
    ) -> Result<(), AppError> {
        if self.missing_ancestor_segments.is_empty() || batch_created.is_empty() {
            return Ok(());
        }
        let (last_path, mut current_parent_id) = self
            .verified_ancestors
            .last()
            .cloned()
            .expect("verified_ancestors always includes worktree root");
        let mut rel_cursor = last_path
            .strip_prefix(canonical_worktree_root)
            .unwrap_or_else(|_| Path::new(""))
            .to_path_buf();
        let mut full_cursor = last_path;

        let mut consumed = 0usize;
        for seg in &self.missing_ancestor_segments {
            let next_rel = rel_cursor.join(seg);
            let next_full = full_cursor.join(seg);
            let lookup_key = normalize_ancestor_rel_key(&next_rel, case_sensitive);

            let expected_id = if let Some(id) = batch_created.lookup_by_norm_key(&lookup_key) {
                id
            } else {
                // P1-R6-09：APFS Unicode NFC/NFD 等价目录别名回退校验（严格以父目录物理身份 + 本批次创建的子目录物理身份双重证明）
                let probe_meta = match fs::symlink_metadata(&next_full) {
                    Ok(m) => m,
                    Err(err) if err.kind() == ErrorKind::NotFound => break,
                    Err(_) => break,
                };
                let is_reparse =
                    platform::is_symlink_or_reparse_point(&next_full).unwrap_or(true);
                if probe_meta.file_type().is_symlink() || is_reparse || !probe_meta.file_type().is_dir()
                {
                    break;
                }
                let Ok(live_id) = platform::symlink_file_identity(&next_full) else {
                    break;
                };
                if batch_created.is_created_child_under_parent(current_parent_id, live_id) {
                    live_id
                } else {
                    break;
                }
            };

            let meta = fs::symlink_metadata(&next_full).map_err(|err| {
                AppError::stale_state(
                    format!(
                        "目标路径 '{display_label}' 依赖的本批次已创建祖先目录 '{}' 不再存在或不可访问，已中止操作: {err}",
                        next_full.display()
                    ),
                    None,
                    None,
                    None,
                )
            })?;
            let is_reparse = platform::is_symlink_or_reparse_point(&next_full).map_err(|err| {
                AppError::io_error(format!(
                    "复核本批次已创建祖先目录 '{}' 符号链接属性失败: {err}",
                    next_full.display()
                ))
            })?;
            if meta.file_type().is_symlink() || is_reparse || !meta.file_type().is_dir() {
                return Err(AppError::invalid_input(format!(
                    "目标路径 '{display_label}' 的祖先目录 '{}' 被外部替换为符号链接或非目录，已中止操作",
                    next_full.display()
                )));
            }
            let canon = fs::canonicalize(&next_full).map_err(|err| {
                AppError::io_error(format!(
                    "规范化本批次已创建祖先目录 '{}' 失败: {err}",
                    next_full.display()
                ))
            })?;
            if !canon.starts_with(canonical_worktree_root) {
                return Err(AppError::invalid_input(format!(
                    "目标路径 '{display_label}' 的祖先目录逃逸出仓库工作区根，已中止操作"
                )));
            }
            let pinned = pool.get_or_open_expected_identity(
                canonical_worktree_root,
                &next_full,
                expected_id,
                display_label,
            )?;
            self.verified_ancestors
                .push((next_full.clone(), pinned.identity()));
            current_parent_id = pinned.identity();
            rel_cursor = next_rel;
            full_cursor = next_full;
            consumed += 1;
        }

        if consumed > 0 {
            self.missing_ancestor_segments.drain(0..consumed);
            self.first_missing_child = self.missing_ancestor_segments.first().cloned();
        }
        Ok(())
    }

    /// 当全部父目录均存在时，经有界目录句柄池获取或按已记录物理身份安全重开叶节点的直接父目录句柄（P1-R6-10）
    pub(super) fn resolve_leaf_parent_with_pool(
        &self,
        canonical_worktree_root: &Path,
        pool: &mut PinnedAncestorDirPool,
        display_label: &str,
    ) -> Result<Option<Arc<PinnedDirectoryHandle>>, AppError> {
        if self.first_missing_child.is_some() {
            return Ok(None);
        }
        let (parent_path, expected_id) = self
            .verified_ancestors
            .last()
            .expect("verified_ancestors always includes worktree root");
        let pinned = pool.get_or_open_expected_identity(
            canonical_worktree_root,
            parent_path,
            *expected_id,
            display_label,
        )?;
        Ok(Some(pinned))
    }

    /// 当全部父目录均存在时，在核验整条祖先链不变后独立打开并核验叶节点的直接父目录句柄（供阻塞废纸篓移动任务短期持有，用毕即释放 FD，P1-R6-10）
    pub(super) fn open_verified_leaf_parent_standalone(
        &self,
        canonical_worktree_root: &Path,
        display_label: &str,
    ) -> Result<Option<PinnedDirectoryHandle>, AppError> {
        self.verify_unchanged(canonical_worktree_root, display_label)?;
        if self.first_missing_child.is_some() {
            return Ok(None);
        }
        let (parent_path, expected_id) = self
            .verified_ancestors
            .last()
            .expect("verified_ancestors always includes worktree root");
        let pinned = platform::open_pinned_directory_nofollow(parent_path).map_err(|err| {
            AppError::stale_state(
                format!(
                    "重新钉住目标路径 '{display_label}' 父目录 '{}' 失败: {err}",
                    parent_path.display()
                ),
                None,
                None,
                None,
            )
        })?;
        if pinned.identity() != *expected_id {
            return Err(AppError::stale_state(
                format!(
                    "目标路径 '{display_label}' 的父目录 '{}' 节点身份发生变更，已中止操作",
                    parent_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        Ok(Some(pinned))
    }

    pub(super) fn leaf_name(&self) -> &OsStr {
        &self.leaf_name
    }

    /// 在实际执行恢复或移入废纸篓前，复核整条已核验祖先目录链的身份、非符号链接性与缺失槽位状态（P0-05）
    pub(super) fn verify_unchanged(
        &self,
        canonical_worktree_root: &Path,
        display_label: &str,
    ) -> Result<(), AppError> {
        for (p, expected_id) in &self.verified_ancestors {
            let is_reparse = platform::is_symlink_or_reparse_point(p).map_err(|err| {
                AppError::io_error(format!(
                    "写前复核祖先目录 '{}' 属性失败，已中止操作: {err}",
                    p.display()
                ))
            })?;
            if is_reparse {
                return Err(AppError::invalid_input(format!(
                    "目标路径 '{display_label}' 的祖先目录 '{}' 在队列执行前变为符号链接或重解析点，已中止操作",
                    p.display()
                )));
            }
            let live_meta = fs::symlink_metadata(p).map_err(|err| {
                AppError::stale_state(
                    format!(
                        "目标路径 '{display_label}' 的祖先目录 '{}' 在队列执行前消失或不可访问，已中止操作: {err}",
                        p.display()
                    ),
                    None,
                    None,
                    None,
                )
            })?;
            if live_meta.file_type().is_symlink() || !live_meta.file_type().is_dir() {
                return Err(AppError::invalid_input(format!(
                    "目标路径 '{display_label}' 的祖先目录 '{}' 在队列执行前不再是常规目录，已中止操作",
                    p.display()
                )));
            }
            let live_id = platform::symlink_file_identity(p).map_err(|err| {
                AppError::io_error(format!(
                    "写前复核祖先目录 '{}' 节点身份失败，已中止操作: {err}",
                    p.display()
                ))
            })?;
            if live_id != *expected_id {
                return Err(AppError::stale_state(
                    format!(
                        "目标路径 '{display_label}' 的祖先目录 '{}' 节点身份在队列等待期间发生变更，已中止操作",
                        p.display()
                    ),
                    None,
                    None,
                    None,
                ));
            }
            let canon = fs::canonicalize(p).map_err(|err| {
                AppError::io_error(format!(
                    "写前复核祖先目录 '{}' 规范路径失败，已中止操作: {err}",
                    p.display()
                ))
            })?;
            if !canon.starts_with(canonical_worktree_root) {
                return Err(AppError::invalid_input(format!(
                    "目标路径 '{display_label}' 的祖先目录逃逸出仓库工作区，已中止操作"
                )));
            }
        }

        if let Some(ref missing_seg) = self.first_missing_child {
            let (last_dir_path, _) = self
                .verified_ancestors
                .last()
                .expect("verified_ancestors always includes worktree root");
            let probe_path = last_dir_path.join(missing_seg);
            match fs::symlink_metadata(&probe_path) {
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(AppError::stale_state(
                        format!(
                            "目标路径 '{display_label}' 原本缺失的祖先路径 '{}' 在执行前被外部创建，已中止操作以防误删",
                            probe_path.display()
                        ),
                        None,
                        None,
                        None,
                    ));
                }
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "写前复核缺失祖先 '{}' 状态失败，已中止操作: {err}",
                        probe_path.display()
                    )));
                }
            }
        }

        Ok(())
    }
}

/// 绑定在写队列内的单个目标叶节点内容指纹、类型、可执行位、节点身份及 macOS 附属属性摘要快照（P0-04 / P0-05 / P0-R6-05 / P1-02 / P1-R4-05 / P1-R4-10）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BoundDiscardLeaf {
    pub(super) kind: DiscardTargetKind,
    pub(super) identity: Option<FileIdentity>,
    pub(super) executable: Option<bool>,
    pub(super) byte_len: Option<u64>,
    pub(super) content_sha256: Option<String>,
    /// 常规文件扩展属性与 macOS 资源分支的确定性 SHA-256 摘要（P0-R6-05）
    pub(super) xattrs_digest: Option<[u8; 32]>,
    /// 常规文件扩展访问控制列表（ACL）原始快照（存在时用于复核与保留，P0-R6-05 / P1-R6-06）
    pub(super) acl_bytes: Option<Vec<u8>>,
    /// 当 `kind == Directory` 时，规范排序后的全部递归成员仓内编码路径（含常规文件、符号链接与全部子目录/空子目录，不含目标根目录本身，P1-R4-10）
    pub(super) directory_entries: Vec<String>,
    /// 当 `kind == Directory` 时，仅含常规文件与符号链接叶成员的编码路径（用于与 Git 快照文件清单及工作区指纹基线核对，P1-R4-10）
    pub(super) directory_file_entries: Vec<String>,
    /// 当 `kind == Directory` 时，全部递归文件/符号链接叶成员的原始字节路径集合（供 P1-04 核对可见未跟踪清单）
    pub(super) directory_raw_entries: Vec<Vec<u8>>,
    /// 当 `kind == Directory` 时，目录自身及全部子目录的节点身份集合（防大小写别名或物理目录节点碰撞）
    pub(super) directory_identities: Vec<FileIdentity>,
    /// 当 `kind == Directory` 时，目录内全部常规文件与符号链接成员的 `(raw_path, FileIdentity)` 集合（防目录内硬链接成员绕过物理碰撞保护，P1-R4-05）
    pub(super) directory_member_identities: Vec<(Vec<u8>, FileIdentity)>,
}

/// 目录成员递归严格审计结果（同时覆盖文件、符号链接、空/非空子目录及物理节点身份，P1-R4-05 / P1-R4-10）
struct DirectoryAuditResult {
    agg_sha256: String,
    all_encoded_entries: Vec<String>,
    file_encoded_entries: Vec<String>,
    file_raw_entries: Vec<Vec<u8>>,
    dir_identities: Vec<FileIdentity>,
    member_identities: Vec<(Vec<u8>, FileIdentity)>,
}

/// 通过已打开常规文件流全量计算精确原始字节长度与 SHA-256 摘要，读取过程中检查取消（P0-04 / P1-02）
fn hash_file_stream_full(
    file: &mut fs::File,
    label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<(u64, String), AppError> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("读取目标文件 '{label}' 内容计算全量指纹已取消"),
                None,
                None,
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total = total.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取目标文件 '{label}' 内容计算指纹失败: {err}"
                )));
            }
        }
    }
    Ok((total, format!("sha256:{}", hasher.finalize_hex())))
}

/// 递归采集目录内部全部成员（含常规文件、符号链接与全部子目录/空子目录）的原始路径、类型、节点身份与内容摘要，
/// 同时拒绝 `.git`、仓外符号链接、特殊文件与任何检查异常（P1-R4-05 / P1-R4-10）
fn inspect_directory_members_strict(
    canonical_worktree_root: &Path,
    dir_raw_bytes: &[u8],
    dir_path: &Path,
    display_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<DirectoryAuditResult, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("审计未跟踪目录 '{display_label}' 成员已取消"),
            None,
            None,
        ));
    }
    let root_id = platform::symlink_file_identity(dir_path).map_err(|err| {
        AppError::io_error(format!("读取未跟踪目录 '{display_label}' 节点身份失败: {err}"))
    })?;
    let mut dir_identities = vec![root_id];
    let mut member_identities: Vec<(Vec<u8>, FileIdentity)> = Vec::new();
    let mut member_records: Vec<(Vec<u8>, String, u8, String)> = Vec::new();
    let mut stack: Vec<(PathBuf, Vec<u8>)> = vec![(dir_path.to_path_buf(), dir_raw_bytes.to_vec())];

    while let Some((current_dir, current_raw)) = stack.pop() {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("审计未跟踪目录 '{display_label}' 成员已取消"),
                None,
                None,
            ));
        }
        let pinned_cur = platform::open_pinned_directory_nofollow(&current_dir).map_err(|err| {
            AppError::invalid_input(format!(
                "钉住未跟踪目录 '{}' 句柄失败（可能包含符号链接或并发替换），已保留原目录: {err}",
                current_dir.display()
            ))
        })?;
        let entries = fs::read_dir(&current_dir).map_err(|err| {
            AppError::io_error(format!(
                "扫描未跟踪目录 '{display_label}' 失败，已原样保留: {err}"
            ))
        })?;
        for entry_res in entries {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::cancelled(
                    None,
                    format!("审计未跟踪目录 '{display_label}' 成员已取消"),
                    None,
                    None,
                ));
            }
            let entry = entry_res.map_err(|err| {
                AppError::io_error(format!(
                    "遍历未跟踪目录 '{display_label}' 条目失败，已原样保留: {err}"
                ))
            })?;
            let child_name = entry.file_name();
            let child_name_bytes = child_name.as_encoded_bytes();
            if child_name_bytes.eq_ignore_ascii_case(b".git") {
                return Err(AppError::invalid_input(format!(
                    "未跟踪目录 '{display_label}' 包含嵌套 .git 目录，已拒绝移入废纸篓"
                )));
            }

            let mut child_raw = Vec::with_capacity(current_raw.len() + 1 + child_name_bytes.len());
            child_raw.extend_from_slice(&current_raw);
            child_raw.push(b'/');
            child_raw.extend_from_slice(child_name_bytes);
            let child_encoded = reader::encode_repo_path_bytes(&child_raw);
            let child_path = entry.path();

            let meta = fs::symlink_metadata(&child_path).map_err(|err| {
                AppError::io_error(format!(
                    "检查目录条目 '{}' 元数据失败: {err}",
                    child_path.display()
                ))
            })?;
            let is_reparse = platform::is_symlink_or_reparse_point(&child_path).map_err(|err| {
                AppError::io_error(format!(
                    "检查目录条目 '{}' 符号链接属性失败，已拒绝操作: {err}",
                    child_path.display()
                ))
            })?;

            if meta.file_type().is_symlink() || is_reparse {
                ensure_symlink_stays_within_worktree(
                    canonical_worktree_root,
                    &child_path,
                    display_label,
                )?;
                let link_id = platform::symlink_file_identity(&child_path).map_err(|err| {
                    AppError::io_error(format!(
                        "读取目录内符号链接 '{}' 节点身份失败: {err}",
                        child_path.display()
                    ))
                })?;
                let target_bytes = fs::read_link(&child_path)
                    .map_err(|err| {
                        AppError::io_error(format!(
                            "读取目录内符号链接 '{}' 目标失败: {err}",
                            child_path.display()
                        ))
                    })?
                    .into_os_string()
                    .into_encoded_bytes();
                let mut h = Sha256::new();
                h.update(&target_bytes);
                let fp = format!("sha256:{}", h.finalize_hex());
                member_identities.push((child_raw.clone(), link_id));
                member_records.push((child_raw, child_encoded, b'L', fp));
            } else if meta.file_type().is_dir() {
                let sub_id = platform::symlink_file_identity(&child_path).map_err(|err| {
                    AppError::io_error(format!(
                        "读取子目录 '{}' 节点身份失败: {err}",
                        child_path.display()
                    ))
                })?;
                dir_identities.push(sub_id);
                // P1-R4-10：将子目录（含空子目录）的相对路径、类型标记 `D` 与底层节点身份纳入正式确认成员清单及聚合哈希
                member_records.push((
                    child_raw.clone(),
                    child_encoded,
                    b'D',
                    format_identity_token(sub_id),
                ));
                stack.push((child_path, child_raw));
            } else if meta.file_type().is_file() {
                let opened = pinned_cur
                    .open_child_regular_file_nofollow_os(&child_name, false)
                    .map_err(|err| {
                        AppError::invalid_input(format!(
                            "非跟随打开目录内常规文件 '{}' 失败，已拒绝操作: {err}",
                            child_path.display()
                        ))
                    })?;
                let Some((info, mut file)) = opened else {
                    return Err(AppError::stale_state(
                        format!(
                            "未跟踪目录 '{display_label}' 内文件 '{}' 在审计期间消失，请刷新后重试",
                            child_path.display()
                        ),
                        None,
                        None,
                        None,
                    ));
                };
                let (_len, fp) = hash_file_stream_full(&mut file, &child_encoded, cancel)?;
                // P1-R4-05：保留常规文件成员的底层物理节点身份，用于目录级硬链接碰撞保护
                member_identities.push((child_raw.clone(), info.identity));
                member_records.push((child_raw, child_encoded, b'F', fp));
            } else {
                return Err(AppError::invalid_input(format!(
                    "未跟踪目录 '{display_label}' 包含特殊非常规条目 '{}'，已拒绝移入废纸篓",
                    child_path.display()
                )));
            }
        }
    }

    member_records.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    member_identities.sort_by(|a, b| a.0.cmp(&b.0));

    let mut agg_hasher = Sha256::new();
    agg_hasher.update(b"turret-discard-dir-v2\0");
    let mut all_encoded_entries = Vec::with_capacity(member_records.len());
    let mut file_encoded_entries = Vec::new();
    let mut file_raw_entries = Vec::new();
    for (raw, encoded, kind_tag, fp) in member_records {
        agg_hasher.update(&[kind_tag]);
        agg_hasher.update(&(raw.len() as u64).to_be_bytes());
        agg_hasher.update(&raw);
        agg_hasher.update(b"\0");
        agg_hasher.update(fp.as_bytes());
        agg_hasher.update(b"\0");
        all_encoded_entries.push(encoded.clone());
        if kind_tag != b'D' {
            file_raw_entries.push(raw);
            file_encoded_entries.push(encoded);
        }
    }

    Ok(DirectoryAuditResult {
        agg_sha256: format!("sha256:{}", agg_hasher.finalize_hex()),
        all_encoded_entries,
        file_encoded_entries,
        file_raw_entries,
        dir_identities,
        member_identities,
    })
}

/// 在已核验祖先目录链与有界句柄池的约束下，以非跟随方式捕获目标叶节点的精确类型、身份、附属属性与全量内容指纹（P0-03 / P0-04 / P0-05 / P0-R6-05 / P1-02 / P1-R6-10）
#[allow(clippy::too_many_arguments)]
pub(super) fn capture_bound_leaf_sync(
    canonical_worktree_root: &Path,
    ancestors: &PinnedWorktreeAncestorChain,
    pool: &mut PinnedAncestorDirPool,
    raw_bytes: &[u8],
    rel_path: &Path,
    display_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<BoundDiscardLeaf, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("捕获目标路径 '{display_label}' 指纹已取消"),
            None,
            None,
        ));
    }
    ancestors.verify_unchanged(canonical_worktree_root, display_label)?;

    let Some(parent_dir) =
        ancestors.resolve_leaf_parent_with_pool(canonical_worktree_root, pool, display_label)?
    else {
        return Ok(BoundDiscardLeaf {
            kind: DiscardTargetKind::Missing,
            identity: None,
            executable: None,
            byte_len: None,
            content_sha256: None,
            xattrs_digest: None,
            acl_bytes: None,
            directory_entries: Vec::new(),
            directory_file_entries: Vec::new(),
            directory_raw_entries: Vec::new(),
            directory_identities: Vec::new(),
            directory_member_identities: Vec::new(),
        });
    };

    let full_path = canonical_worktree_root.join(rel_path);
    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(BoundDiscardLeaf {
                kind: DiscardTargetKind::Missing,
                identity: None,
                executable: None,
                byte_len: None,
                content_sha256: None,
                xattrs_digest: None,
                acl_bytes: None,
                directory_entries: Vec::new(),
                directory_file_entries: Vec::new(),
                directory_raw_entries: Vec::new(),
                directory_identities: Vec::new(),
                directory_member_identities: Vec::new(),
            });
        }
        Err(err) => {
            return Err(AppError::invalid_input(format!(
                "检查目标路径 '{display_label}' 状态失败（可能存在非目录祖先或权限异常），已拒绝操作: {err}"
            )));
        }
    };

    let is_reparse = platform::is_symlink_or_reparse_point(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "检查目标路径 '{display_label}' 符号链接属性失败，已拒绝操作: {err}"
        ))
    })?;
    let identity = platform::symlink_file_identity(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "读取目标路径 '{display_label}' 文件节点身份失败: {err}"
        ))
    })?;

    if meta.file_type().is_symlink() || is_reparse {
        ensure_symlink_stays_within_worktree(canonical_worktree_root, &full_path, display_label)?;
        let target_bytes = fs::read_link(&full_path)
            .map_err(|err| {
                AppError::io_error(format!(
                    "读取符号链接 '{display_label}' 目标失败: {err}"
                ))
            })?
            .into_os_string()
            .into_encoded_bytes();
        // P0-R7-02：非跟随捕获符号链接自身扩展属性与资源分支摘要，查询失败一律 fail-closed，
        // 彻底拦截预览后、确认前修改符号链接自身附属属性却保持目标与 inode 不变的绕过场景
        let xattrs_digest = reader::compute_symlink_xattrs_digest_nofollow(&full_path).map_err(|err| {
            AppError::io_error(format!(
                "读取符号链接 '{display_label}' 自身扩展属性失败（为防丢失附属数据已拒绝 Discard）: {err}"
            ))
        })?;
        let mut h = Sha256::new();
        h.update(&target_bytes);
        return Ok(BoundDiscardLeaf {
            kind: DiscardTargetKind::Symlink,
            identity: Some(identity),
            executable: None,
            byte_len: Some(target_bytes.len() as u64),
            content_sha256: Some(format!("sha256:{}", h.finalize_hex())),
            xattrs_digest: Some(xattrs_digest),
            acl_bytes: None,
            directory_entries: Vec::new(),
            directory_file_entries: Vec::new(),
            directory_raw_entries: Vec::new(),
            directory_identities: Vec::new(),
            directory_member_identities: Vec::new(),
        });
    }

    if meta.file_type().is_dir() {
        let audit = inspect_directory_members_strict(
            canonical_worktree_root,
            raw_bytes,
            &full_path,
            display_label,
            cancel,
        )?;
        return Ok(BoundDiscardLeaf {
            kind: DiscardTargetKind::Directory,
            identity: Some(identity),
            executable: None,
            byte_len: None,
            content_sha256: Some(audit.agg_sha256),
            xattrs_digest: None,
            acl_bytes: None,
            directory_entries: audit.all_encoded_entries,
            directory_file_entries: audit.file_encoded_entries,
            directory_raw_entries: audit.file_raw_entries,
            directory_identities: audit.dir_identities,
            directory_member_identities: audit.member_identities,
        });
    }

    if meta.file_type().is_file() {
        let opened = parent_dir
            .open_child_regular_file_nofollow_os(ancestors.leaf_name(), false)
            .map_err(|err| {
                AppError::invalid_input(format!(
                    "非跟随打开目标常规文件 '{display_label}' 失败，已拒绝操作: {err}"
                ))
            })?;
        let Some((info, mut file)) = opened else {
            return Err(AppError::stale_state(
                format!("目标文件 '{display_label}' 在校验瞬间消失，请刷新后重试"),
                None,
                None,
                None,
            ));
        };
        if info.identity != identity {
            return Err(AppError::stale_state(
                format!("目标文件 '{display_label}' 节点身份在校验瞬间发生变更，请刷新后重试"),
                None,
                None,
                None,
            ));
        }
        let fd_meta = file.metadata().map_err(|err| {
            AppError::io_error(format!(
                "读取目标常规文件 '{display_label}' 描述符元数据失败: {err}"
            ))
        })?;
        let executable = Some(platform::is_git_executable_mode(&fd_meta));
        // P0-R6-05 / P1-R6-06：通过已打开句柄采集扩展属性/macOS 资源分支摘要与文件级 ACL，查询失败一律 fail-closed
        let xattrs_digest = reader::compute_file_xattrs_digest(&file).map_err(|err| {
            AppError::io_error(format!(
                "读取目标常规文件 '{display_label}' 扩展属性或资源分支失败（为防丢失附属数据已拒绝 Discard）: {err}"
            ))
        })?;
        let acl_bytes = platform::read_file_acl(&file).map_err(|err| {
            AppError::io_error(format!(
                "读取目标常规文件 '{display_label}' 文件级 ACL 失败（为防丢失权限约束已拒绝 Discard）: {err}"
            ))
        })?;
        let (byte_len, content_sha256) = hash_file_stream_full(&mut file, display_label, cancel)?;
        return Ok(BoundDiscardLeaf {
            kind: DiscardTargetKind::RegularFile,
            identity: Some(info.identity),
            executable,
            byte_len: Some(byte_len),
            content_sha256: Some(content_sha256),
            xattrs_digest: Some(xattrs_digest),
            acl_bytes,
            directory_entries: Vec::new(),
            directory_file_entries: Vec::new(),
            directory_raw_entries: Vec::new(),
            directory_identities: Vec::new(),
            directory_member_identities: Vec::new(),
        });
    }

    Err(AppError::invalid_input(format!(
        "目标路径 '{display_label}' 为特殊非常规文件，不支持执行 Discard"
    )))
}

/// 供确认流程与回归测试采集单个目标路径的确认快照锚点（P0-04）
pub fn probe_discard_expected_target_sync(
    worktree_root: &Path,
    repo_path: &str,
) -> Result<DiscardExpectedTarget, AppError> {
    let canonical_worktree_root = fs::canonicalize(worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "规范化仓库工作区根目录 '{}' 失败: {err}",
            worktree_root.display()
        ))
    })?;
    let validated = validate_single_write_path(&canonical_worktree_root, repo_path)?;
    let canonical_repo_path = reader::encode_repo_path_bytes(&validated.raw_bytes);
    let display_label = String::from_utf8_lossy(&validated.raw_bytes).into_owned();
    let case_sensitive = platform::is_dir_case_sensitive(&canonical_worktree_root);
    let mut pool = PinnedAncestorDirPool::new(case_sensitive);
    let ancestors = PinnedWorktreeAncestorChain::bind_with_pool(
        &canonical_worktree_root,
        &validated.rel_path,
        &display_label,
        true,
        &mut pool,
    )?;
    let leaf = capture_bound_leaf_sync(
        &canonical_worktree_root,
        &ancestors,
        &mut pool,
        &validated.raw_bytes,
        &validated.rel_path,
        &display_label,
        None,
    )?;
    Ok(DiscardExpectedTarget {
        repo_path: canonical_repo_path,
        kind: leaf.kind,
        content_sha256: leaf.content_sha256,
        byte_len: leaf.byte_len,
        identity_token: leaf.identity.map(format_identity_token),
        directory_entries: if leaf.kind == DiscardTargetKind::Directory {
            Some(leaf.directory_entries)
        } else {
            None
        },
        // 仅用于测试构造“绕过正式 prepare 链路、通过词法格式校验以直达后端业务/基线防线”的未注册占位凭据（全零 nonce 永不匹配真实随机 UUID v4 凭据）
        preparation_token: "prep-00000000000000000000000000000000-1-1".to_string(),
    })
}

/// 校验队列内实时捕获的目标叶节点是否与用户确认时的必填 `DiscardExpectedTarget` 完全一致（P0-04 / P1-04）
pub(super) fn verify_leaf_matches_expected_target(
    live: &BoundDiscardLeaf,
    expected: &DiscardExpectedTarget,
    display_label: &str,
) -> Result<(), AppError> {
    if live.kind != expected.kind {
        return Err(AppError::stale_state(
            format!(
                "目标 '{display_label}' 的文件类型在确认后发生变化（预期 {:?}，当前 {:?}），已拒绝 Discard 以保护最新内容",
                expected.kind, live.kind
            ),
            None,
            None,
            None,
        ));
    }

    if expected.kind == DiscardTargetKind::Missing {
        return Ok(());
    }

    let Some(ref exp_fp) = expected.content_sha256 else {
        return Err(AppError::invalid_input(format!(
            "目标 '{display_label}' 缺少必填的完整内容哈希确认锚点，已拒绝 Discard"
        )));
    };
    let fp_matched = live
        .content_sha256
        .as_deref()
        .is_some_and(|actual| actual.eq_ignore_ascii_case(exp_fp));
    if !fp_matched {
        return Err(AppError::stale_state(
            format!(
                "目标 '{display_label}' 的文件内容在确认后已被外部修改，已拒绝 Discard 以防覆盖新内容，请刷新后重试"
            ),
            None,
            None,
            None,
        ));
    }

    let Some(ref exp_id) = expected.identity_token else {
        return Err(AppError::invalid_input(format!(
            "目标 '{display_label}' 缺少必填的底层节点身份确认锚点，已拒绝 Discard"
        )));
    };
    let actual_id = live.identity.map(format_identity_token);
    if actual_id.as_deref() != Some(exp_id.as_str()) {
        return Err(AppError::stale_state(
            format!(
                "目标 '{display_label}' 的文件节点身份在确认后被替换，已拒绝 Discard，请刷新后重试"
            ),
            None,
            None,
            None,
        ));
    }

    match expected.kind {
        DiscardTargetKind::RegularFile | DiscardTargetKind::Symlink => {
            let Some(exp_len) = expected.byte_len else {
                return Err(AppError::invalid_input(format!(
                    "目标 '{display_label}' 缺少必填的字节长度确认锚点，已拒绝 Discard"
                )));
            };
            if live.byte_len != Some(exp_len) {
                return Err(AppError::stale_state(
                    format!(
                        "目标 '{display_label}' 的字节长度在确认后发生变化，已拒绝 Discard 以防覆盖新内容，请刷新后重试"
                    ),
                    None,
                    None,
                    None,
                ));
            }
        }
        DiscardTargetKind::Directory => {
            let Some(ref exp_entries) = expected.directory_entries else {
                return Err(AppError::invalid_input(format!(
                    "未跟踪目录 '{display_label}' 缺少必填的完整目录成员清单确认锚点，已拒绝 Discard"
                )));
            };
            if exp_entries.is_empty() || live.directory_entries.is_empty() {
                return Err(AppError::invalid_input(format!(
                    "未跟踪目录 '{display_label}' 成员清单为空，禁止整目录 Discard"
                )));
            }
            let mut expected_norm: Vec<String> = Vec::with_capacity(exp_entries.len());
            for raw_entry in exp_entries {
                let dec = reader::decode_repo_path_bytes(raw_entry)?;
                expected_norm.push(reader::encode_repo_path_bytes(&dec));
            }
            expected_norm.sort();
            expected_norm.dedup();
            let mut live_sorted = live.directory_entries.clone();
            live_sorted.sort();
            live_sorted.dedup();
            if live_sorted != expected_norm {
                return Err(AppError::stale_state(
                    format!(
                        "未跟踪目录 '{display_label}' 的成员清单在确认后发生变化，已拒绝 Discard，请刷新后重试"
                    ),
                    None,
                    None,
                    None,
                ));
            }
        }
        DiscardTargetKind::Missing => {}
    }

    Ok(())
}

/// 为 `RepoSnapshot.files` 建立的一次性路径查找表与未跟踪目录祖先索引（O(总路径字节数)，消除批量 Discard / Prepare 的二次复杂度，P2-R7-02）
pub(super) struct SnapshotLookupIndex<'a> {
    by_path: HashMap<&'a str, &'a crate::ipc::FileStatusEntry>,
    untracked_by_ancestor: HashMap<Vec<u8>, Vec<&'a str>>,
}

impl<'a> SnapshotLookupIndex<'a> {
    pub(super) fn build(snapshot: &'a RepoSnapshot) -> Self {
        let mut by_path = HashMap::with_capacity(snapshot.files.len());
        let mut untracked_by_ancestor: HashMap<Vec<u8>, Vec<&'a str>> = HashMap::new();
        for entry in &snapshot.files {
            by_path.insert(entry.repo_path.as_str(), entry);
            if entry.worktree_status == FileChangeStatus::Untracked {
                if let Ok(raw) = reader::decode_repo_path_bytes(&entry.repo_path) {
                    for (pos, &byte) in raw.iter().enumerate() {
                        if byte == b'/' && pos > 0 {
                            untracked_by_ancestor
                                .entry(raw[..pos].to_vec())
                                .or_default()
                                .push(entry.repo_path.as_str());
                        }
                    }
                }
            }
        }
        Self {
            by_path,
            untracked_by_ancestor,
        }
    }

    pub(super) fn get(&self, repo_path: &str) -> Option<&'a crate::ipc::FileStatusEntry> {
        self.by_path.get(repo_path).copied()
    }

    pub(super) fn untracked_descendants(&self, dir_raw_bytes: &[u8]) -> &[&'a str] {
        self.untracked_by_ancestor
            .get(dir_raw_bytes)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

/// 即使调用方显式提供了 `expectedTargets`，仍强制核对目标严格落在已发布快照范围内，
/// 且其实时磁盘全量指纹与该已发布快照（或同版本按需准备确认基线 `prepared_targets`）不可变绑定的指纹完全一致；
/// 落入 `prepared_targets` 时强制核验请求携带的准备代次凭据 `expected_preparation_token` 与当前登记代次精确一致，
/// 彻底杜绝被淘汰或被新预览替换的旧确认请求重新生效（P0-04 / P1-02 / P1-04 / P2-R3-02 / P1-R5-03 / P2-R7-02）
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_target_within_published_snapshot(
    canonical_worktree_root: &Path,
    snapshot: &RepoSnapshot,
    snapshot_index: &SnapshotLookupIndex<'_>,
    published_targets: &HashMap<String, WorktreeTargetFingerprint>,
    prepared_targets: &HashMap<String, PreparedWorktreeBaseline>,
    expected_session_generation: u64,
    expected_preparation_token: &str,
    canonical_repo_path: &str,
    raw_bytes: &[u8],
    rel_path: &Path,
    live_leaf: &BoundDiscardLeaf,
    is_tracked: bool,
    view: &DiscardAuthoritativeView,
    display_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    // P1-R6-01 / P1-R7-01 / P1-R8-03：所有已扫描与未扫描目标统一强制检查必填准备代次凭据（prepared_targets + session_generation + preparation_token）；
    // 任何未经预览、已被 LRU 淘汰、已被同版本新预览覆盖、跨会话（持写关仓重开复用句柄）或跨进程重放、或剥离 preparationToken 的旧确认一律 StaleState 拒绝。
    let lookup_baseline = |path: &str, target_desc: &str| -> Result<&WorktreeTargetFingerprint, AppError> {
        let Some(prepared) = prepared_targets.get(path) else {
            return Err(AppError::stale_state(
                format!(
                    "{target_desc} '{path}' 缺少有效的 Discard 准备代次基线（未预览、已跨会话失效、已过期淘汰或版本已漂移），禁止执行或重放旧确认，请重新预览后重试"
                ),
                None,
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        };
        if prepared.session_generation != expected_session_generation
            || expected_preparation_token != prepared.preparation_token.as_str()
        {
            return Err(AppError::stale_state(
                format!(
                    "{target_desc} '{path}' 的 Discard 确认准备凭据缺失、已跨会话失效、已过期淘汰、跨进程失效或已被新预览替代，禁止复用旧确认，请重新预览后重试"
                ),
                None,
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        }
        if let Some(pub_fp) = published_targets.get(path) {
            if pub_fp != &prepared.fingerprint {
                return Err(AppError::stale_state(
                    format!(
                        "{target_desc} '{path}' 的工作区指纹与当前已发布快照不一致，请刷新仓库状态后重新确认"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
        }
        Ok(&prepared.fingerprint)
    };

    if live_leaf.kind == DiscardTargetKind::Directory {
        if live_leaf.directory_file_entries.is_empty() {
            return Err(AppError::invalid_input(format!(
                "未跟踪目录 '{display_label}' 为空目录（不含任何已发布快照范围内的未跟踪文件），已拒绝整目录 Discard"
            )));
        }
        let mut live_member_set: HashSet<&str> =
            HashSet::with_capacity(live_leaf.directory_file_entries.len());
        for member_encoded in &live_leaf.directory_file_entries {
            live_member_set.insert(member_encoded.as_str());
            let snap_entry = snapshot_index
                .get(member_encoded)
                .filter(|f| f.worktree_status == FileChangeStatus::Untracked);
            if snap_entry.is_none() {
                return Err(AppError::stale_state(
                    format!(
                        "未跟踪目录 '{display_label}' 包含不在当前已发布快照范围内的文件 '{member_encoded}'，已拒绝 Discard，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            let pub_fp = lookup_baseline(member_encoded, "未跟踪目录成员")?;
            let member_raw = reader::decode_repo_path_bytes(member_encoded)?;
            let member_rel = platform::path_buf_from_raw_bytes(&member_raw)
                .map_err(|err| AppError::invalid_input(format!("成员路径解码失败: {err}")))?;
            let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                canonical_worktree_root,
                &member_rel,
                cancel,
            )?;
            if &live_fp != pub_fp {
                return Err(AppError::stale_state(
                    format!(
                        "未跟踪目录 '{display_label}' 中的文件 '{member_encoded}' 在快照发布或确认准备后已被外部修改，已拒绝 Discard 以保护最新内容，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
        }
        // 反向核对：利用一次性祖先索引 O(目录成员数) 核对已发布快照中属于该目录的未跟踪成员若已失踪，同样拒绝执行
        for &snap_member in snapshot_index.untracked_descendants(raw_bytes) {
            if !live_member_set.contains(snap_member) {
                return Err(AppError::stale_state(
                    format!(
                        "未跟踪目录 '{display_label}' 中原快照包含的文件 '{snap_member}' 已发生变化或不存在，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
        }
        return Ok(());
    }

    let snap_entry = snapshot_index.get(canonical_repo_path);

    if is_tracked {
        let Some(entry) = snap_entry else {
            if view.worktree_changed_tracked.contains(raw_bytes) {
                return Err(AppError::stale_state(
                    format!(
                        "文件 '{display_label}' 在快照发布后才产生工作区外部改动（不在当前已发布快照中），已拒绝 Discard 以防覆盖新内容，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            // P0-04 / P1-R5-03：绝不因快照缺少条目而静默放行；若未经有效代次的按需准备登记基线则拒绝
            let pub_fp = lookup_baseline(canonical_repo_path, "已跟踪文件")?;
            let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                canonical_worktree_root,
                rel_path,
                cancel,
            )?;
            if &live_fp != pub_fp {
                return Err(AppError::stale_state(
                    format!(
                        "已跟踪文件 '{display_label}' 的工作区内容或权限自确认准备后已发生变化，已拒绝 Discard 以防覆盖新内容，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            return Ok(());
        };
        if entry.worktree_status == FileChangeStatus::Unmodified {
            if view.worktree_changed_tracked.contains(raw_bytes) {
                return Err(AppError::stale_state(
                    format!(
                        "文件 '{display_label}' 在快照发布后已被外部修改（原快照无未暂存变更），已拒绝 Discard 以防覆盖新内容，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            let pub_fp = lookup_baseline(canonical_repo_path, "已跟踪文件")?;
            let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
                canonical_worktree_root,
                rel_path,
                cancel,
            )?;
            if &live_fp != pub_fp {
                return Err(AppError::stale_state(
                    format!(
                        "已跟踪文件 '{display_label}' 的工作区内容或权限自确认准备后已发生变化，已拒绝 Discard，请刷新后重试"
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            return Ok(());
        }
        let pub_fp = lookup_baseline(canonical_repo_path, "已跟踪文件")?;
        let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
            canonical_worktree_root,
            rel_path,
            cancel,
        )?;
        if &live_fp != pub_fp {
            return Err(AppError::stale_state(
                format!(
                    "已跟踪文件 '{display_label}' 的工作区内容、可执行位或符号链接目标在确认后已被外部修改，已拒绝 Discard 以防覆盖新内容，请刷新后重试"
                ),
                None,
                Some(snapshot.state_version),
                Some(snapshot.index_version),
            ));
        }
        return Ok(());
    }

    // 未跟踪单文件 / 符号链接：必须位于已发布快照未跟踪范围且实时全量指纹与已发布/有效代次按需基线一致
    let Some(entry) = snap_entry else {
        return Err(AppError::stale_state(
            format!(
                "未跟踪路径 '{display_label}' 不在当前已发布快照范围内，已拒绝 Discard，请刷新后重试"
            ),
            None,
            Some(snapshot.state_version),
            Some(snapshot.index_version),
        ));
    };
    if entry.worktree_status != FileChangeStatus::Untracked {
        return Err(AppError::stale_state(
            format!(
                "路径 '{display_label}' 在已发布快照中不是未跟踪条目，已拒绝按未跟踪项移入废纸篓，请刷新后重试"
            ),
            None,
            Some(snapshot.state_version),
            Some(snapshot.index_version),
        ));
    }
    let pub_fp = lookup_baseline(canonical_repo_path, "未跟踪路径")?;
    let live_fp = reader::probe_worktree_target_fingerprint_cancellable(
        canonical_worktree_root,
        rel_path,
        cancel,
    )?;
    if &live_fp != pub_fp {
        return Err(AppError::stale_state(
            format!(
                "未跟踪文件 '{display_label}' 的内容、可执行位或符号链接目标在确认后已被外部修改，已拒绝 Discard 以保护最新内容，请刷新后重试"
            ),
            None,
            Some(snapshot.state_version),
            Some(snapshot.index_version),
        ));
    }
    Ok(())
}

/// 校验已跟踪路径及其跨平台分隔符/大小写别名、物理节点碰撞保护（覆盖全量已跟踪文件与目录成员硬链接，无 16,384 截断，供生产与单测共用，P1-04 / P1-N03 / P1-R4-05）
#[allow(clippy::too_many_arguments)]
pub(super) fn reject_tracked_path_case_alias_or_physical_collision_for_target(
    canonical_worktree_root: &Path,
    raw_bytes: &[u8],
    is_directory: bool,
    target_identity: Option<FileIdentity>,
    target_dir_identities: &[FileIdentity],
    target_member_identities: &[(Vec<u8>, FileIdentity)],
    view: &DiscardAuthoritativeView,
    case_sensitive: bool,
    target: PlatformTarget,
    display_label: &str,
    action_label: &str,
) -> Result<(), AppError> {
    let sep_norm = normalize_repo_path_separators_for_target(target, raw_bytes);
    let folded = fold_path_case_key_for_target(target, raw_bytes);

    if view.stage0_entries.contains_key(raw_bytes)
        || view.stage0_entries.contains_key(&sep_norm)
        || view.intent_to_add_paths.contains(raw_bytes)
        || view.intent_to_add_paths.contains(&sep_norm)
    {
        return Err(AppError::invalid_input(format!(
            "路径 '{display_label}' 已被 Git 追踪或处于意图新增状态，禁止{action_label}"
        )));
    }
    if view.unmerged_paths.contains(raw_bytes) || view.unmerged_paths.contains(&sep_norm) {
        return Err(AppError::repo_conflict(
            format!("路径 '{display_label}' 处于未解决合并冲突状态，禁止{action_label}"),
            None,
            None,
            None,
        ));
    }
    if is_directory
        && (view.dir_prefixes.contains(raw_bytes) || view.dir_prefixes.contains(&sep_norm))
    {
        return Err(AppError::invalid_input(format!(
            "目录 '{display_label}' 下存在已被 Git 追踪的文件，禁止{action_label}"
        )));
    }

    // Windows 始终执行反斜杠规范化 + 大小写折叠比对（即使局部目录属性有差异也防别名绕过）；POSIX 仅在大小写不敏感卷执行折叠比对
    let check_folded = !case_sensitive || target == PlatformTarget::Windows;
    if check_folded {
        let matched_stage0 = view
            .folded_stage0
            .get(&folded)
            .map(Vec::as_slice)
            .or_else(|| {
                view.stage0_entries
                    .keys()
                    .find(|k| fold_path_case_key_for_target(target, k) == folded)
                    .map(Vec::as_slice)
            });
        if let Some(tracked_orig) = matched_stage0 {
            let tracked_disp = String::from_utf8_lossy(tracked_orig);
            return Err(AppError::invalid_input(format!(
                "路径 '{display_label}' 与已跟踪文件 '{tracked_disp}' 存在路径分隔符或大小写别名冲突，禁止以路径别名{action_label}"
            )));
        }
        let matched_unmerged = view
            .folded_unmerged
            .get(&folded)
            .map(Vec::as_slice)
            .or_else(|| {
                view.unmerged_paths
                    .iter()
                    .find(|k| fold_path_case_key_for_target(target, k) == folded)
                    .map(Vec::as_slice)
            });
        if let Some(unmerged_orig) = matched_unmerged {
            let unmerged_disp = String::from_utf8_lossy(unmerged_orig);
            return Err(AppError::repo_conflict(
                format!(
                    "路径 '{display_label}' 对应冲突文件 '{unmerged_disp}'，禁止{action_label}"
                ),
                None,
                None,
                None,
            ));
        }
        let matched_dir = view
            .folded_dir_prefixes
            .get(&folded)
            .map(Vec::as_slice)
            .or_else(|| {
                view.dir_prefixes
                    .iter()
                    .find(|k| fold_path_case_key_for_target(target, k) == folded)
                    .map(Vec::as_slice)
            });
        if let Some(dir_orig) = matched_dir {
            let dir_disp = String::from_utf8_lossy(dir_orig);
            return Err(AppError::invalid_input(format!(
                "目录 '{display_label}' 与包含已跟踪文件的目录 '{dir_disp}' 冲突（路径别名保护），禁止{action_label}"
            )));
        }
        if let Some(ita_orig) = view
            .intent_to_add_paths
            .iter()
            .find(|p| fold_path_case_key_for_target(target, p) == folded)
        {
            let ita_disp = String::from_utf8_lossy(ita_orig);
            return Err(AppError::invalid_input(format!(
                "路径 '{display_label}' 与意图新增条目 '{ita_disp}' 存在路径别名冲突，禁止{action_label}"
            )));
        }
    }

    // P1-N03 / P1-R4-05：使用统一可复用的全量已跟踪物理节点身份集合（无 16,384 上限、不按折叠键或父目录过滤），
    // 同时检查单文件目标自身、目录自身/子目录节点以及目录内全部常规文件/符号链接成员的底层物理节点碰撞。
    let needs_physical_check = target_identity.is_some()
        || !target_dir_identities.is_empty()
        || !target_member_identities.is_empty();
    if needs_physical_check {
        // P1-R5-04：物理节点身份索引遇到任何权限或 I/O 读取错误直接阻断，绝不把不完整集合当无碰撞放行
        let tracked_ids = view.tracked_physical_identities(canonical_worktree_root)?;

        if let Some(live_id) = target_identity {
            if let Some(tracked_raw) = tracked_ids.file_identities.get(&live_id) {
                let tracked_disp = String::from_utf8_lossy(tracked_raw);
                return Err(AppError::invalid_input(format!(
                    "路径 '{display_label}' 与已跟踪文件 '{tracked_disp}' 指向同一物理文件节点，已拒绝{action_label}"
                )));
            }
        }

        if is_directory {
            let mut dir_id_set: HashSet<FileIdentity> =
                target_dir_identities.iter().copied().collect();
            if let Some(id) = target_identity {
                dir_id_set.insert(id);
            }
            for dir_id in &dir_id_set {
                if let Some(tracked_dir) = tracked_ids.dir_identities.get(dir_id) {
                    let tracked_disp = String::from_utf8_lossy(tracked_dir);
                    return Err(AppError::invalid_input(format!(
                        "目录 '{display_label}' 与已跟踪目录 '{tracked_disp}' 指向同一物理目录节点，已拒绝{action_label}"
                    )));
                }
            }

            // P1-R4-05：将目录内全部常规文件与符号链接成员的物理身份纳入碰撞检查（防止选择整目录绕过硬链接保护）
            for (member_raw, member_id) in target_member_identities {
                if let Some(tracked_raw) = tracked_ids.file_identities.get(member_id) {
                    let member_disp = String::from_utf8_lossy(member_raw);
                    let tracked_disp = String::from_utf8_lossy(tracked_raw);
                    return Err(AppError::invalid_input(format!(
                        "目录 '{display_label}' 内成员 '{member_disp}' 与已跟踪文件 '{tracked_disp}' 指向同一物理文件节点，已拒绝{action_label}"
                    )));
                }
            }
        }
    }

    Ok(())
}

/// 校验已跟踪路径及其大小写别名、物理节点碰撞保护（同时供文件 Discard 与 `.gitignore` 追加复用，P1-04 / P1-N03 / P1-R4-05）
#[allow(clippy::too_many_arguments)]
pub(super) fn reject_tracked_path_case_alias_or_physical_collision(
    canonical_worktree_root: &Path,
    raw_bytes: &[u8],
    is_directory: bool,
    target_identity: Option<FileIdentity>,
    target_dir_identities: &[FileIdentity],
    target_member_identities: &[(Vec<u8>, FileIdentity)],
    view: &DiscardAuthoritativeView,
    case_sensitive: bool,
    display_label: &str,
    action_label: &str,
) -> Result<(), AppError> {
    reject_tracked_path_case_alias_or_physical_collision_for_target(
        canonical_worktree_root,
        raw_bytes,
        is_directory,
        target_identity,
        target_dir_identities,
        target_member_identities,
        view,
        case_sensitive,
        platform::current_platform(),
        display_label,
        action_label,
    )
}

/// 校验大小写不敏感卷上不得以路径别名绕过已跟踪文件或跟踪目录保护（同时辅以全量物理节点身份核对，P1-04 / P1-R4-05）
pub(super) fn reject_case_alias_or_tracked_dir_collision(
    canonical_worktree_root: &Path,
    raw_bytes: &[u8],
    live_leaf: &BoundDiscardLeaf,
    view: &DiscardAuthoritativeView,
    case_sensitive: bool,
    display_label: &str,
) -> Result<(), AppError> {
    reject_tracked_path_case_alias_or_physical_collision(
        canonical_worktree_root,
        raw_bytes,
        live_leaf.kind == DiscardTargetKind::Directory,
        live_leaf.identity,
        &live_leaf.directory_identities,
        &live_leaf.directory_member_identities,
        view,
        case_sensitive,
        display_label,
        "执行 Discard",
    )
}

/// 审计未跟踪目录非空、不含被忽略文件、不含非可见未跟踪文件且不含已跟踪后代（P1-04）
pub(super) fn audit_untracked_directory_visibility(
    dir_raw_bytes: &[u8],
    live_leaf: &BoundDiscardLeaf,
    view: &DiscardAuthoritativeView,
    case_sensitive: bool,
    display_label: &str,
) -> Result<(), AppError> {
    if live_leaf.directory_raw_entries.is_empty() {
        return Err(AppError::invalid_input(format!(
            "未跟踪目录 '{display_label}' 为空目录（不含任何可见未跟踪文件），已拒绝整目录 Discard"
        )));
    }
    if view.has_ignored_under_dir(dir_raw_bytes, case_sensitive) {
        return Err(AppError::invalid_input(format!(
            "未跟踪目录 '{display_label}' 内包含被 Git 忽略的文件，为防止整目录移入废纸篓时夹带被忽略文件已拒绝执行"
        )));
    }

    let visible_folded: HashSet<Vec<u8>> = if case_sensitive {
        HashSet::new()
    } else {
        view.visible_untracked_files
            .iter()
            .map(|p| fold_path_case_key(p))
            .collect()
    };

    for member_raw in &live_leaf.directory_raw_entries {
        if view.stage0_entries.contains_key(member_raw)
            || view.unmerged_paths.contains(member_raw)
            || view.intent_to_add_paths.contains(member_raw)
        {
            let m_disp = String::from_utf8_lossy(member_raw);
            return Err(AppError::invalid_input(format!(
                "未跟踪目录 '{display_label}' 下发现已跟踪或意图新增条目 '{m_disp}'，已拒绝整目录 Discard"
            )));
        }
        if !case_sensitive {
            let mf = fold_path_case_key(member_raw);
            if view.folded_stage0.contains_key(&mf) || view.folded_unmerged.contains_key(&mf) {
                let m_disp = String::from_utf8_lossy(member_raw);
                return Err(AppError::invalid_input(format!(
                    "未跟踪目录 '{display_label}' 下条目 '{m_disp}' 与已跟踪路径大小写冲突，已拒绝整目录 Discard"
                )));
            }
        }
        if view.is_path_ignored(member_raw, case_sensitive) {
            let m_disp = String::from_utf8_lossy(member_raw);
            return Err(AppError::invalid_input(format!(
                "未跟踪目录 '{display_label}' 包含被忽略文件 '{m_disp}'，已拒绝整目录 Discard"
            )));
        }
        let is_visible = view.visible_untracked_files.contains(member_raw)
            || (!case_sensitive && visible_folded.contains(&fold_path_case_key(member_raw)));
        if !is_visible {
            let m_disp = String::from_utf8_lossy(member_raw);
            return Err(AppError::invalid_input(format!(
                "未跟踪目录 '{display_label}' 包含未在当前可见未跟踪清单中的条目 '{m_disp}'，已拒绝整目录 Discard"
            )));
        }
    }

    // 确认该目录下实时可见的未跟踪文件都在刚才审计的目录成员内（防止并发新增遗漏）
    let audited_set: HashSet<&[u8]> = live_leaf
        .directory_raw_entries
        .iter()
        .map(Vec::as_slice)
        .collect();
    for vis in &view.visible_untracked_files {
        if is_same_or_descendant(dir_raw_bytes, vis, true) && !audited_set.contains(vis.as_slice()) {
            let v_disp = String::from_utf8_lossy(vis);
            return Err(AppError::stale_state(
                format!(
                    "未跟踪目录 '{display_label}' 中出现未覆盖的可见文件 '{v_disp}'，请刷新后重试"
                ),
                None,
                None,
                None,
            ));
        }
    }

    Ok(())
}
