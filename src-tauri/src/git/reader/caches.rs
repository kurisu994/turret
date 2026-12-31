//! 扫描工作区与 Diff 会话缓存及锚点绑定。

use super::{
    ensure_no_symlink_parent_traversal, hash_open_file_full_cancellable, FixedIndexSnapshot,
    ImagePreviewBlob, IndexFingerprint, RawDiffBasis, Sha256,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use crate::ipc::DiffChunkSlice;
use crate::ipc::DiffKind;
use crate::ipc::DiffLine;
use crate::ipc::DiffTruncatedReason;
use crate::ipc::HeadKind;
use crate::ipc::ImageSideMetadata;
use crate::ipc::RepoSnapshot;
use crate::platform::{self, FileIdentity};
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

/// 扫描期每仓库单文件工作区指纹表上限与 Diff 会话缓存有界预算
pub(super) const MAX_SCAN_WORKTREE_REPOS: usize = 64;

pub(super) const MAX_SCAN_WORKTREE_TRACKED_FILES: usize = 16_384;

/// 正式 Diff 读取按需验证并登记的工作区目标指纹缓存上限（LRU 淘汰，解除 Hunk 写入受 16,384 扫描上限卡死问题，P1-R4-02）
pub(super) const MAX_DIFF_VERIFIED_WORKTREE_TARGETS: usize = 1_024;

#[cfg(test)]
static TEST_SCAN_WORKTREE_CAP_BY_ROOT: OnceLock<StdMutex<HashMap<PathBuf, usize>>> =
    OnceLock::new();

/// 返回指定仓库生效的扫描期工作区指纹表上限（生产恒为 `16_384`；测试仅对绑定了自身规范根目录的仓库覆写，绝不污染并行测试，P2-R5-02）
pub(super) fn effective_scan_worktree_tracked_files_cap(canonical_worktree_root: &Path) -> usize {
    #[cfg(test)]
    {
        if let Some(map_lock) = TEST_SCAN_WORKTREE_CAP_BY_ROOT.get() {
            let map = lock_std_mutex(map_lock);
            if let Some(&override_cap) = map.get(canonical_worktree_root) {
                if override_cap > 0 {
                    return override_cap;
                }
            }
        }
    }
    let _ = canonical_worktree_root;
    MAX_SCAN_WORKTREE_TRACKED_FILES
}

/// 测试用仓库作用域 RAII 守卫：仅对指定测试仓库规范工作区路径覆写扫描指纹表上限，析构时自动移除，避免进程级全局污染（P1-R4-02 / P2-R5-02）
#[cfg(test)]
pub(crate) struct ScopedScanWorktreeCapGuard {
    canonical_root: PathBuf,
    previous: Option<usize>,
}

#[cfg(test)]
impl ScopedScanWorktreeCapGuard {
    pub(crate) fn for_repo(worktree_root: &Path, cap: usize) -> Self {
        let canonical_root =
            fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
        let map_lock = TEST_SCAN_WORKTREE_CAP_BY_ROOT.get_or_init(|| StdMutex::new(HashMap::new()));
        let mut map = lock_std_mutex(map_lock);
        let previous = map.insert(canonical_root.clone(), cap);
        Self {
            canonical_root,
            previous,
        }
    }
}

#[cfg(test)]
impl Drop for ScopedScanWorktreeCapGuard {
    fn drop(&mut self) {
        if let Some(map_lock) = TEST_SCAN_WORKTREE_CAP_BY_ROOT.get() {
            let mut map = lock_std_mutex(map_lock);
            if let Some(prev) = self.previous {
                map.insert(self.canonical_root.clone(), prev);
            } else {
                map.remove(&self.canonical_root);
            }
        }
    }
}

pub(super) const MAX_DIFF_SOURCE_ANCHORS: usize = 256;

pub(super) const MAX_CACHED_FILE_DIFFS: usize = 16;

pub(super) const MAX_CACHED_FILE_DIFF_SINGLE_BYTES: usize = 8 * 1024 * 1024;

pub(super) const MAX_CACHED_FILE_DIFF_TOTAL_BYTES: usize = 24 * 1024 * 1024;

/// 单个工作区目标路径的实时磁盘指纹（含文件可执行位、底层节点身份、符号链接身份、全量 SHA-256 及 macOS/Linux 扩展属性与资源分支摘要，P0-04 / P1-02 / P1-R3-07 / P0-R6-05）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeTargetFingerprint {
    Missing,
    Regular {
        len: u64,
        modified_nanos: Option<u128>,
        executable: bool,
        identity: Option<FileIdentity>,
        content_digest: Option<[u8; 32]>,
        /// 文件扩展属性与 macOS 资源分支的确定性 SHA-256 摘要（`Some(empty)` 表示确认无 xattr，`None` 表示查询失败，P0-R6-05）
        xattrs_digest: Option<[u8; 32]>,
    },
    Symlink {
        identity: Option<FileIdentity>,
        target_bytes: Option<Vec<u8>>,
        /// 符号链接自身扩展属性与资源分支的确定性 SHA-256 摘要（`Some(empty)` 表示无 xattr，`None` 表示查询失败，P0-R7-02）
        xattrs_digest: Option<[u8; 32]>,
    },
    Dir,
    Other,
    Escaped,
    IoError,
}

/// 根据已排序的 `(name, value)` 扩展属性列表计算确定性 SHA-256 摘要（P0-R6-05）
pub(crate) fn compute_xattrs_digest_from_list(xattrs: &[(Vec<u8>, Vec<u8>)]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"turret-xattrs-v1\0");
    hasher.update(&(xattrs.len() as u64).to_be_bytes());
    for (name, value) in xattrs {
        hasher.update(&(name.len() as u64).to_be_bytes());
        hasher.update(name);
        hasher.update(b"\0");
        hasher.update(&(value.len() as u64).to_be_bytes());
        hasher.update(value);
        hasher.update(b"\0");
    }
    hasher.finalize()
}

/// 空扩展属性/资源分支列表对应的固定 SHA-256 摘要（用于零开销判断常规文件是否具备独立附属内容，P0-R6-05）
pub(crate) fn empty_xattrs_digest() -> [u8; 32] {
    compute_xattrs_digest_from_list(&[])
}

/// 通过已打开常规文件句柄计算全部扩展属性、macOS 资源分支或 Windows NTFS 命名数据流的确定性 SHA-256 摘要（P0-R6-05 / P0-R7-02）
pub(crate) fn compute_file_xattrs_digest(file: &fs::File) -> std::io::Result<[u8; 32]> {
    let attrs = platform::read_file_xattrs(file)?;
    Ok(compute_xattrs_digest_from_list(&attrs))
}

/// 非跟随计算符号链接自身扩展属性与资源分支的确定性 SHA-256 摘要（绝不跟随链接目标，P0-R7-02）
pub(crate) fn compute_symlink_xattrs_digest_nofollow(path: &Path) -> std::io::Result<[u8; 32]> {
    let attrs = platform::read_symlink_xattrs_nofollow(path)?;
    Ok(compute_xattrs_digest_from_list(&attrs))
}

/// 严格绑定已发布 `(state_version, index_version)` 的工作区指纹表（仅在快照正式发布时更新，未发布扫描绝不写入，P0-04）
pub(super) struct ScanWorktreeRecord {
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) head_kind: HeadKind,
    pub(super) head_branch: Option<String>,
    pub(super) head_oid: Option<String>,
    pub(super) index_fingerprint_hash: String,
    pub(super) per_file: HashMap<String, WorktreeTargetFingerprint>,
}

/// Staged 基准下目标路径在 Index 中的规范条目签名（stage、mode 与 blob OID）
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct StagedIndexEntrySig {
    pub(super) stage: u8,
    pub(super) mode: u32,
    pub(super) blob_oid: String,
}

/// 单文件 Diff 目标侧的实时来源锚点（Unstaged 绑定工作区文件 mtime+len+内容摘要；Staged 绑定 Index blob OID）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LiveDiffTargetAnchor {
    Unstaged(WorktreeTargetFingerprint),
    Staged(Vec<StagedIndexEntrySig>),
}

/// 10D.1 单文件 Diff 实时来源一致性锚点（读前、读后与跨分片会话统一核对）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LiveDiffSourceAnchor {
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) canonical_common_dir: PathBuf,
    pub(super) is_linked_worktree: bool,
    pub(super) head_kind: HeadKind,
    pub(super) head_branch: Option<String>,
    pub(super) head_oid: Option<String>,
    pub(super) index_exists: bool,
    pub(super) index_byte_len: u64,
    pub(super) index_content_hash: String,
    pub(super) target: LiveDiffTargetAnchor,
}

/// Diff 来源锚点会话绑定键（同版本同路径同基准下的摘要与所有后续分片共享同一来源绑定）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct DiffSourceAnchorKey {
    pub(super) repo_id: String,
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) canonical_repo_path: String,
    pub(super) basis: RawDiffBasis,
}

/// Diff 解析产物会话缓存键（避免多片拉取重复执行 `git diff` 与全量行解析）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct DiffSessionCacheKey {
    pub(super) repo_id: String,
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) canonical_repo_path: String,
    pub(super) basis: RawDiffBasis,
    pub(super) ignore_whitespace: bool,
}

/// 单个 Hunk 切分后的完整切片元数据与对应的有界分片行列表（所有分片严格满足 `<= 500 行` 且 `<= 128 KiB`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BuiltHunkChunks {
    pub(super) slices: Vec<DiffChunkSlice>,
    pub(super) chunk_lines: Vec<Vec<DiffLine>>,
}

/// 超大未跟踪文本文件（16 MiB ~ 64 MiB）的单个按需分片磁盘区间索引
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OversizedChunkSpan {
    pub(super) slice: DiffChunkSlice,
    pub(super) file_start: u64,
    pub(super) file_end: u64,
    pub(super) start_line_no: u32,
    pub(super) is_continuation_fragment: bool,
    pub(super) append_no_newline: bool,
}

/// 缓存后的单侧图片快照（数据与句柄解耦：不预签发全局句柄，按消费方请求独立签发租约）
#[derive(Clone)]
pub(super) struct CachedImageSide {
    pub(super) metadata: ImageSideMetadata,
    pub(super) preview_blob: Option<Arc<ImagePreviewBlob>>,
}

/// 缓存后的单文件结构化 Diff 载荷形态
pub(super) enum CachedFileDiffPayload {
    Binary {
        summary_text: String,
    },
    Image {
        old_side: Option<CachedImageSide>,
        new_side: Option<CachedImageSide>,
        diagnostic_text: Option<String>,
    },
    InMemoryText {
        hunks: Vec<BuiltHunkChunks>,
        all_chunks: Vec<DiffChunkSlice>,
    },
    OversizedUntracked {
        canonical_file: PathBuf,
        spans: Vec<OversizedChunkSpan>,
        all_chunks: Vec<DiffChunkSlice>,
    },
    GiantTextSummary {
        summary_text: String,
    },
}

/// 单文件结构化 Diff 会话缓存条目（携带首次绑定的实时来源锚点与完整统计元数据）
pub(super) struct CachedFileDiff {
    pub(super) canonical_repo_path: String,
    pub(super) display_path: String,
    pub(super) source_anchor: LiveDiffSourceAnchor,
    pub(super) source_fingerprint: String,
    pub(super) kind: DiffKind,
    pub(super) total_lines: usize,
    pub(super) total_bytes: usize,
    pub(super) max_line_chars: usize,
    pub(super) summary_only: bool,
    pub(super) truncated_reasons: Vec<DiffTruncatedReason>,
    pub(super) old_mode: Option<String>,
    pub(super) new_mode: Option<String>,
    pub(super) old_path: Option<String>,
    pub(super) new_path: Option<String>,
    pub(super) hunk_count: u32,
    pub(super) approx_memory_bytes: usize,
    pub(super) payload: CachedFileDiffPayload,
}

/// 有界 Diff 会话缓存表
#[derive(Default)]
pub(super) struct DiffSessionCacheStore {
    entries: HashMap<DiffSessionCacheKey, (u64, Arc<CachedFileDiff>)>,
    total_bytes: usize,
}

pub(super) static NEXT_CACHE_ACCESS_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) static SCAN_WORKTREE_CACHE: OnceLock<StdMutex<HashMap<String, ScanWorktreeRecord>>> =
    OnceLock::new();

/// 正式 Diff 读取成功时按需登记的目标工作区指纹键（绑定仓库、会话代次、版本与规范路径，P1-R4-02）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct DiffVerifiedTargetKey {
    pub(super) repo_id: String,
    pub(super) session_generation: u64,
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) canonical_repo_path: String,
}

/// 正式 Diff 读取成功时按需登记的已核验目标工作区指纹条目（绑定规范仓库路径、HEAD 与 Index 摘要，P1-R4-02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DiffVerifiedTargetRecord {
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) head_kind: HeadKind,
    pub(super) head_branch: Option<String>,
    pub(super) head_oid: Option<String>,
    pub(super) index_fingerprint_hash: String,
    pub(super) target_fp: WorktreeTargetFingerprint,
}

pub(super) static DIFF_VERIFIED_WORKTREE_TARGETS: OnceLock<
    StdMutex<HashMap<DiffVerifiedTargetKey, (u64, DiffVerifiedTargetRecord)>>,
> = OnceLock::new();

pub(super) static DIFF_SOURCE_ANCHOR_CACHE: OnceLock<
    StdMutex<HashMap<DiffSourceAnchorKey, (u64, LiveDiffSourceAnchor)>>,
> = OnceLock::new();

pub(super) static DIFF_SESSION_CACHE: OnceLock<StdMutex<DiffSessionCacheStore>> = OnceLock::new();

pub(super) fn lock_std_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 纯只读探测工作区单个相对路径的磁盘指纹（不跟随符号链接、检查父目录越界、含 len/mtime/节点身份与全量 SHA-256，支持取消）
pub(crate) fn probe_worktree_target_fingerprint_cancellable(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<WorktreeTargetFingerprint, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            "Worktree target fingerprint probe cancelled",
            None,
            None,
        ));
    }
    if ensure_no_symlink_parent_traversal(canonical_worktree_root, rel_path).is_err() {
        return Ok(WorktreeTargetFingerprint::Escaped);
    }
    let full_path = canonical_worktree_root.join(rel_path);
    match fs::symlink_metadata(&full_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let identity = platform::symlink_file_identity(&full_path).ok();
                let target_bytes = fs::read_link(&full_path)
                    .ok()
                    .map(|target| target.into_os_string().into_encoded_bytes());
                let xattrs_digest = compute_symlink_xattrs_digest_nofollow(&full_path).ok();
                Ok(WorktreeTargetFingerprint::Symlink {
                    identity,
                    target_bytes,
                    xattrs_digest,
                })
            } else if meta.is_file() {
                let Ok(canon_file) = fs::canonicalize(&full_path) else {
                    return Ok(WorktreeTargetFingerprint::IoError);
                };
                if !canon_file.starts_with(canonical_worktree_root) {
                    return Ok(WorktreeTargetFingerprint::Escaped);
                }
                let len = meta.len();
                let modified_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos());
                let executable = platform::is_git_executable_mode(&meta);
                let identity = platform::symlink_file_identity(&full_path).ok();
                let (content_digest, xattrs_digest) = match fs::File::open(&canon_file) {
                    Ok(mut opened) => {
                        let label = canon_file.to_string_lossy();
                        let xattrs = compute_file_xattrs_digest(&opened).ok();
                        let content = match hash_open_file_full_cancellable(
                            &mut opened,
                            len,
                            cancel,
                            &label,
                        ) {
                            Ok(d) => Some(d),
                            Err(err) if err.code == crate::ipc::AppErrorCode::Cancelled => {
                                return Err(err);
                            }
                            Err(_) => None,
                        };
                        (content, xattrs)
                    }
                    Err(_) => (None, None),
                };
                Ok(WorktreeTargetFingerprint::Regular {
                    len,
                    modified_nanos,
                    executable,
                    identity,
                    content_digest,
                    xattrs_digest,
                })
            } else if meta.is_dir() {
                Ok(WorktreeTargetFingerprint::Dir)
            } else {
                Ok(WorktreeTargetFingerprint::Other)
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(WorktreeTargetFingerprint::Missing),
        Err(_) => Ok(WorktreeTargetFingerprint::IoError),
    }
}

/// 判定工作区目标指纹是否为可可靠证明内容一致的已验证状态（W3A-R2-P0-04）：
/// 拒绝 `IoError`、`Escaped`、`Other`、缺失节点身份或内容摘要的 `Regular`、以及缺失目标字节的 `Symlink`，严防两个不可验证状态相等被误放行。
pub(crate) fn is_worktree_fingerprint_verifiable(
    fp: &WorktreeTargetFingerprint,
    allow_missing: bool,
) -> bool {
    match fp {
        WorktreeTargetFingerprint::Missing => allow_missing,
        WorktreeTargetFingerprint::Regular {
            identity: Some(_),
            content_digest: Some(_),
            ..
        } => true,
        WorktreeTargetFingerprint::Symlink {
            identity: Some(_),
            target_bytes: Some(_),
            ..
        } => true,
        WorktreeTargetFingerprint::Regular { .. }
        | WorktreeTargetFingerprint::Symlink { .. }
        | WorktreeTargetFingerprint::Dir
        | WorktreeTargetFingerprint::Other
        | WorktreeTargetFingerprint::Escaped
        | WorktreeTargetFingerprint::IoError => false,
    }
}

/// 单次读取工作区常规文件或符号链接，同时向 `on_bytes` 流式吐出原始字节并构造与 `probe_worktree_target_fingerprint_cancellable`
/// 严格同源的可验证 `WorktreeTargetFingerprint`（彻底消灭“字节校验”与“指纹生成”两次读取之间的竞态窗口，W3A-R2-P0-04）。
pub(crate) fn probe_worktree_target_fingerprint_single_read_with_consumer<F>(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
    mut on_bytes: F,
) -> Result<WorktreeTargetFingerprint, AppError>
where
    F: FnMut(&[u8]),
{
    use std::io::Read;

    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            "单次读取工作区目标文件指纹已取消",
            None,
            None,
        ));
    }
    if ensure_no_symlink_parent_traversal(canonical_worktree_root, rel_path).is_err() {
        return Ok(WorktreeTargetFingerprint::Escaped);
    }
    let full_path = canonical_worktree_root.join(rel_path);
    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(WorktreeTargetFingerprint::Missing);
        }
        Err(_) => return Ok(WorktreeTargetFingerprint::IoError),
    };

    if meta.file_type().is_symlink() {
        let Ok(identity) = platform::symlink_file_identity(&full_path) else {
            return Ok(WorktreeTargetFingerprint::IoError);
        };
        let Ok(target) = fs::read_link(&full_path) else {
            return Ok(WorktreeTargetFingerprint::IoError);
        };
        let target_bytes = target.into_os_string().into_encoded_bytes();
        on_bytes(&target_bytes);
        let xattrs_digest = compute_symlink_xattrs_digest_nofollow(&full_path).ok();
        return Ok(WorktreeTargetFingerprint::Symlink {
            identity: Some(identity),
            target_bytes: Some(target_bytes),
            xattrs_digest,
        });
    }

    if meta.is_file() {
        let Ok(canon_file) = fs::canonicalize(&full_path) else {
            return Ok(WorktreeTargetFingerprint::IoError);
        };
        if !canon_file.starts_with(canonical_worktree_root) {
            return Ok(WorktreeTargetFingerprint::Escaped);
        }
        let Ok(path_identity) = platform::symlink_file_identity(&full_path) else {
            return Ok(WorktreeTargetFingerprint::IoError);
        };
        let mut opened = match fs::File::open(&canon_file) {
            Ok(f) => f,
            Err(_) => return Ok(WorktreeTargetFingerprint::IoError),
        };
        let Ok(fd_meta) = opened.metadata() else {
            return Ok(WorktreeTargetFingerprint::IoError);
        };
        if !fd_meta.is_file() || fd_meta.len() != meta.len() || fd_meta.modified().ok() != meta.modified().ok() {
            return Err(AppError::stale_state(
                format!(
                    "工作区文件 '{}' 在校验读取瞬间发生变更，请刷新后重试",
                    rel_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        let expected_len = fd_meta.len();
        let modified_nanos = fd_meta
            .modified()
            .ok()
            .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos());
        let executable = platform::is_git_executable_mode(&fd_meta);
        let xattrs_digest = compute_file_xattrs_digest(&opened).ok();

        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut total_read = 0u64;
        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::cancelled(
                    None,
                    "单次读取工作区目标文件指纹已取消",
                    None,
                    None,
                ));
            }
            match opened.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    on_bytes(&buf[..n]);
                    total_read = total_read.saturating_add(n as u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Ok(WorktreeTargetFingerprint::IoError),
            }
        }
        if total_read != expected_len {
            return Err(AppError::stale_state(
                format!(
                    "工作区文件 '{}' 在单次校验读取期间长度发生变化（预期 {expected_len} 字节，实际 {total_read} 字节），请刷新后重试",
                    rel_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        // 读毕再次核对路径节点身份与原节点一致，彻底防读取期间原子替换文件
        let Ok(post_identity) = platform::symlink_file_identity(&full_path) else {
            return Ok(WorktreeTargetFingerprint::IoError);
        };
        if post_identity != path_identity {
            return Err(AppError::stale_state(
                format!(
                    "工作区文件 '{}' 在单次校验读取期间被替换为其他物理文件，请刷新后重试",
                    rel_path.display()
                ),
                None,
                None,
                None,
            ));
        }

        return Ok(WorktreeTargetFingerprint::Regular {
            len: expected_len,
            modified_nanos,
            executable,
            identity: Some(path_identity),
            content_digest: Some(hasher.finalize()),
            xattrs_digest,
        });
    }

    if meta.is_dir() {
        Ok(WorktreeTargetFingerprint::Dir)
    } else {
        Ok(WorktreeTargetFingerprint::Other)
    }
}

/// 仅在 `RepoHandle` 正式发布一个新版本快照时，记录与该 `(state_version, index_version)` 不可变绑定的工作区指纹表（P0-04）
pub(crate) fn record_published_scan_worktree_targets(
    snapshot: &RepoSnapshot,
    index_fp: &IndexFingerprint,
    canonical_worktree_root: &Path,
    canonical_git_dir: &Path,
    per_file: HashMap<String, WorktreeTargetFingerprint>,
) {
    let cache = SCAN_WORKTREE_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    if let Some(existing) = map.get(&snapshot.repo_id) {
        if existing.state_version > snapshot.state_version {
            return;
        }
    }
    if !map.contains_key(&snapshot.repo_id) && map.len() >= MAX_SCAN_WORKTREE_REPOS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, val)| val.state_version)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(
        snapshot.repo_id.clone(),
        ScanWorktreeRecord {
            state_version: snapshot.state_version,
            index_version: snapshot.index_version,
            canonical_worktree_root: canonical_worktree_root.to_path_buf(),
            canonical_git_dir: canonical_git_dir.to_path_buf(),
            head_kind: snapshot.head_kind,
            head_branch: snapshot.head_branch.clone(),
            head_oid: snapshot.head_oid.clone(),
            index_fingerprint_hash: index_fp.content_hash.clone(),
            per_file,
        },
    );
}

pub(crate) fn lookup_scan_worktree_target_fp(
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    canonical_worktree_root: &Path,
    canonical_git_dir: &Path,
    canonical_repo_path: &str,
) -> Option<WorktreeTargetFingerprint> {
    let cache = SCAN_WORKTREE_CACHE.get()?;
    let map = lock_std_mutex(cache);
    let record = map.get(&snapshot.repo_id)?;
    let same_published_snapshot = record.state_version == snapshot.state_version
        && record.index_version == snapshot.index_version
        && record.canonical_worktree_root == canonical_worktree_root
        && record.canonical_git_dir == canonical_git_dir
        && record.head_kind == snapshot.head_kind
        && record.head_branch == snapshot.head_branch
        && record.head_oid == snapshot.head_oid
        && record.index_fingerprint_hash == fixed.index_fingerprint.content_hash;
    if !same_published_snapshot {
        return None;
    }
    record.per_file.get(canonical_repo_path).cloned()
}

/// 在正式 Diff 读取全部来源/版本/会话校验通过后，按需登记经过验证的目标工作区指纹（绑定仓库、会话与版本，LRU 淘汰，P1-R4-02）：
/// - 若同仓库同会话同版本下已登记过同一路径但指纹不一致，拒绝覆盖并返回 `false`（防止同版本盘面漂移被静默接受）。
pub(super) fn record_diff_verified_worktree_target(
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    session_generation: u64,
    canonical_worktree_root: &Path,
    canonical_git_dir: &Path,
    canonical_repo_path: &str,
    target_fp: WorktreeTargetFingerprint,
) -> bool {
    let cache = DIFF_VERIFIED_WORKTREE_TARGETS.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    // 清理同仓库旧会话或旧版本记录，避免过期数据占用配额
    map.retain(|k, _| {
        k.repo_id != snapshot.repo_id
            || (k.session_generation == session_generation
                && k.state_version >= snapshot.state_version)
    });
    let key = DiffVerifiedTargetKey {
        repo_id: snapshot.repo_id.clone(),
        session_generation,
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.to_string(),
    };
    let record = DiffVerifiedTargetRecord {
        canonical_worktree_root: canonical_worktree_root.to_path_buf(),
        canonical_git_dir: canonical_git_dir.to_path_buf(),
        head_kind: snapshot.head_kind,
        head_branch: snapshot.head_branch.clone(),
        head_oid: snapshot.head_oid.clone(),
        index_fingerprint_hash: fixed.index_fingerprint.content_hash.clone(),
        target_fp,
    };
    if let Some((seq, existing)) = map.get_mut(&key) {
        if existing != &record {
            return false;
        }
        *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    if map.len() >= MAX_DIFF_VERIFIED_WORKTREE_TARGETS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, (seq, _))| *seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    let seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    map.insert(key, (seq, record));
    true
}

/// 按仓库、会话代次、版本及规范仓库/HEAD/Index 摘要查询经正式 Diff 读取按需登记的目标工作区指纹（P1-R4-02）
pub(crate) fn lookup_diff_verified_worktree_target_fp(
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    session_generation: u64,
    canonical_worktree_root: &Path,
    canonical_git_dir: &Path,
    canonical_repo_path: &str,
) -> Option<WorktreeTargetFingerprint> {
    let cache = DIFF_VERIFIED_WORKTREE_TARGETS.get()?;
    let mut map = lock_std_mutex(cache);
    let key = DiffVerifiedTargetKey {
        repo_id: snapshot.repo_id.clone(),
        session_generation,
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.to_string(),
    };
    let (seq, record) = map.get_mut(&key)?;
    let same_context = record.canonical_worktree_root == canonical_worktree_root
        && record.canonical_git_dir == canonical_git_dir
        && record.head_kind == snapshot.head_kind
        && record.head_branch == snapshot.head_branch
        && record.head_oid == snapshot.head_oid
        && record.index_fingerprint_hash == fixed.index_fingerprint.content_hash;
    if !same_context {
        return None;
    }
    *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    Some(record.target_fp.clone())
}

pub(super) fn verify_bound_source_anchor(
    key: &DiffSourceAnchorKey,
    live_anchor: &LiveDiffSourceAnchor,
) -> bool {
    let Some(cache) = DIFF_SOURCE_ANCHOR_CACHE.get() else {
        return true;
    };
    let mut map = lock_std_mutex(cache);
    if let Some((seq, bound)) = map.get_mut(key) {
        if bound != live_anchor {
            return false;
        }
        *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// 写时强制核验已绑定的 Diff 来源锚点：缺失锚点或锚点不一致一律返回 `false`（绝不静默放行，P0-04 / P1-02）
pub(super) fn verify_bound_source_anchor_required(
    key: &DiffSourceAnchorKey,
    live_anchor: &LiveDiffSourceAnchor,
) -> bool {
    let Some(cache) = DIFF_SOURCE_ANCHOR_CACHE.get() else {
        return false;
    };
    let mut map = lock_std_mutex(cache);
    let Some((seq, bound)) = map.get_mut(key) else {
        return false;
    };
    if bound != live_anchor {
        return false;
    }
    *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    true
}

/// 仅测试用：按 `repo_id` 清除 Diff 来源锚点与按需验证指纹缓存，验证缺失确认锚点时写入口 fail-closed 拒绝（P0-04 / P1-02）
#[cfg(test)]
pub(crate) fn clear_diff_source_anchors_for_repo_for_test(repo_id: &str) {
    if let Some(cache) = DIFF_SOURCE_ANCHOR_CACHE.get() {
        let mut map = lock_std_mutex(cache);
        map.retain(|k, _| k.repo_id != repo_id);
    }
    if let Some(cache) = DIFF_VERIFIED_WORKTREE_TARGETS.get() {
        let mut map = lock_std_mutex(cache);
        map.retain(|k, _| k.repo_id != repo_id);
    }
}

/// 仅测试用：仅清除指定仓库的按需验证工作区目标指纹表，保留 Diff 来源锚点表（用于 P2-R5-01 精准验证缺失按需指纹分支）
#[cfg(test)]
pub(crate) fn clear_diff_verified_worktree_targets_only_for_repo_for_test(repo_id: &str) {
    if let Some(cache) = DIFF_VERIFIED_WORKTREE_TARGETS.get() {
        let mut map = lock_std_mutex(cache);
        map.retain(|k, _| k.repo_id != repo_id);
    }
}

/// 仅测试用：仅淘汰指定仓库的 Diff 来源锚点表而保留解析会话缓存，用于模拟 256+ 超预算 Diff 淘汰锚点后缓存仍命中的场景（P1-R5-10）
#[cfg(test)]
pub(crate) fn clear_diff_source_anchors_only_for_repo_for_test(repo_id: &str) {
    if let Some(cache) = DIFF_SOURCE_ANCHOR_CACHE.get() {
        let mut map = lock_std_mutex(cache);
        map.retain(|k, _| k.repo_id != repo_id);
    }
}

pub(super) fn bind_source_anchor(key: DiffSourceAnchorKey, anchor: LiveDiffSourceAnchor) {
    let cache = DIFF_SOURCE_ANCHOR_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    map.retain(|k, _| k.repo_id != key.repo_id || k.state_version >= key.state_version);
    if !map.contains_key(&key) && map.len() >= MAX_DIFF_SOURCE_ANCHORS {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (seq, _))| *seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    let seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    map.insert(key, (seq, anchor));
}

pub(super) fn evict_diff_caches_for_path(
    repo_id: &str,
    state_version: u64,
    index_version: u64,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
) {
    if let Some(session_cache) = DIFF_SESSION_CACHE.get() {
        let mut store = lock_std_mutex(session_cache);
        let mut removed_bytes = 0usize;
        store.entries.retain(|k, (_, v)| {
            let matches = k.repo_id == repo_id
                && k.state_version == state_version
                && k.index_version == index_version
                && k.canonical_repo_path == canonical_repo_path
                && k.basis == basis;
            if matches {
                removed_bytes = removed_bytes.saturating_add(v.approx_memory_bytes);
                false
            } else {
                true
            }
        });
        store.total_bytes = store.total_bytes.saturating_sub(removed_bytes);
    }
}

pub(super) fn get_cached_file_diff(key: &DiffSessionCacheKey) -> Option<Arc<CachedFileDiff>> {
    let cache = DIFF_SESSION_CACHE.get()?;
    let mut store = lock_std_mutex(cache);
    if let Some((seq, entry)) = store.entries.get_mut(key) {
        *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
        return Some(Arc::clone(entry));
    }
    None
}

pub(super) fn insert_cached_file_diff(key: DiffSessionCacheKey, entry: Arc<CachedFileDiff>) {
    if entry.approx_memory_bytes > MAX_CACHED_FILE_DIFF_SINGLE_BYTES {
        return;
    }
    let cache = DIFF_SESSION_CACHE.get_or_init(|| StdMutex::new(DiffSessionCacheStore::default()));
    let mut store = lock_std_mutex(cache);

    // 清理同仓库旧版本号缓存条目，避免陈旧快照占用预算
    let mut pruned_bytes = 0usize;
    store.entries.retain(|k, (_, v)| {
        if k.repo_id == key.repo_id && k.state_version < key.state_version {
            pruned_bytes = pruned_bytes.saturating_add(v.approx_memory_bytes);
            false
        } else {
            true
        }
    });
    store.total_bytes = store.total_bytes.saturating_sub(pruned_bytes);

    if let Some((_, old)) = store.entries.remove(&key) {
        store.total_bytes = store.total_bytes.saturating_sub(old.approx_memory_bytes);
    }

    while store.entries.len() >= MAX_CACHED_FILE_DIFFS
        || store.total_bytes.saturating_add(entry.approx_memory_bytes)
            > MAX_CACHED_FILE_DIFF_TOTAL_BYTES
    {
        let Some(oldest_key) = store
            .entries
            .iter()
            .min_by_key(|(_, (seq, _))| *seq)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        if let Some((_, evicted)) = store.entries.remove(&oldest_key) {
            store.total_bytes = store
                .total_bytes
                .saturating_sub(evicted.approx_memory_bytes);
        }
    }

    store.total_bytes = store.total_bytes.saturating_add(entry.approx_memory_bytes);
    let seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    store.entries.insert(key, (seq, entry));
}
