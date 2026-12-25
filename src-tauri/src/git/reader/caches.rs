//! 扫描工作区与 Diff 会话缓存及锚点绑定。

use super::{
    ensure_no_symlink_parent_traversal, hash_regular_file_bounded, FixedIndexSnapshot,
    ImagePreviewBlob, RawDiffBasis,
};
use crate::ipc::DiffChunkSlice;
use crate::ipc::DiffKind;
use crate::ipc::DiffLine;
use crate::ipc::DiffTruncatedReason;
use crate::ipc::HeadKind;
use crate::ipc::ImageSideMetadata;
use crate::ipc::RepoSnapshot;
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

pub(super) const MAX_DIFF_SOURCE_ANCHORS: usize = 256;

pub(super) const MAX_CACHED_FILE_DIFFS: usize = 16;

pub(super) const MAX_CACHED_FILE_DIFF_SINGLE_BYTES: usize = 8 * 1024 * 1024;

pub(super) const MAX_CACHED_FILE_DIFF_TOTAL_BYTES: usize = 24 * 1024 * 1024;

/// 单个工作区目标路径的实时磁盘指纹（用于 P1-05 读前/读后及跨分片来源一致性校验）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WorktreeTargetFingerprint {
    Missing,
    Regular {
        len: u64,
        modified_nanos: Option<u128>,
        content_digest: Option<[u8; 32]>,
    },
    Symlink {
        target_bytes: Option<Vec<u8>>,
    },
    Dir,
    Other,
    Escaped,
    IoError,
}

/// 扫描期单仓库工作区文件磁盘指纹记录（供 P1-05 检测未刷新前的外部工作区修改）
pub(super) struct ScanWorktreeRecord {
    pub(super) start_seq: u64,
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
pub(super) struct StagedIndexEntrySig {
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

pub(super) static NEXT_SCAN_WORKTREE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) static NEXT_CACHE_ACCESS_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) static SCAN_WORKTREE_CACHE: OnceLock<StdMutex<HashMap<String, ScanWorktreeRecord>>> =
    OnceLock::new();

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

/// 纯只读探测工作区单个相对路径的磁盘指纹（不跟随符号链接、检查父目录越界、含 len/mtime/有界 SHA-256）
pub(super) fn probe_worktree_target_fingerprint(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> WorktreeTargetFingerprint {
    if ensure_no_symlink_parent_traversal(canonical_worktree_root, rel_path).is_err() {
        return WorktreeTargetFingerprint::Escaped;
    }
    let full_path = canonical_worktree_root.join(rel_path);
    match fs::symlink_metadata(&full_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target_bytes = fs::read_link(&full_path)
                    .ok()
                    .map(|target| target.into_os_string().into_encoded_bytes());
                WorktreeTargetFingerprint::Symlink { target_bytes }
            } else if meta.is_file() {
                let Ok(canon_file) = fs::canonicalize(&full_path) else {
                    return WorktreeTargetFingerprint::IoError;
                };
                if !canon_file.starts_with(canonical_worktree_root) {
                    return WorktreeTargetFingerprint::Escaped;
                }
                let len = meta.len();
                let modified_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos());
                let content_digest = hash_regular_file_bounded(&canon_file, len).ok();
                WorktreeTargetFingerprint::Regular {
                    len,
                    modified_nanos,
                    content_digest,
                }
            } else if meta.is_dir() {
                WorktreeTargetFingerprint::Dir
            } else {
                WorktreeTargetFingerprint::Other
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => WorktreeTargetFingerprint::Missing,
        Err(_) => WorktreeTargetFingerprint::IoError,
    }
}

pub(super) fn record_scan_worktree_targets(repo_id: &str, record: ScanWorktreeRecord) {
    let cache = SCAN_WORKTREE_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    if let Some(existing) = map.get(repo_id) {
        if existing.start_seq > record.start_seq {
            return;
        }
    }
    if !map.contains_key(repo_id) && map.len() >= MAX_SCAN_WORKTREE_REPOS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, val)| val.start_seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(repo_id.to_string(), record);
}

pub(super) fn lookup_scan_worktree_target_fp(
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    canonical_worktree_root: &Path,
    canonical_git_dir: &Path,
    canonical_repo_path: &str,
) -> Option<WorktreeTargetFingerprint> {
    let cache = SCAN_WORKTREE_CACHE.get()?;
    let map = lock_std_mutex(cache);
    let record = map.get(&snapshot.repo_id)?;
    let same_scan_basis = record.canonical_worktree_root == canonical_worktree_root
        && record.canonical_git_dir == canonical_git_dir
        && record.head_kind == snapshot.head_kind
        && record.head_branch == snapshot.head_branch
        && record.head_oid == snapshot.head_oid
        && record.index_fingerprint_hash == fixed.index_fingerprint.content_hash;
    if !same_scan_basis {
        return None;
    }
    record.per_file.get(canonical_repo_path).cloned()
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
