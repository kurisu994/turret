//! 核心只读快照、指纹与原始 Diff 数据类型。

use super::{GitRepoBinding, WorktreeTargetFingerprint};
use crate::ipc::FileChangeStatus;
use crate::ipc::FileStatusEntry;
use crate::ipc::HeadKind;
use crate::ipc::RepoSnapshot;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

/// Git SHA-1 空树对象 OID（用于 Unborn 空仓库首次提交前的 Staged Diff 基准）
pub const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Git SHA-256 空树对象 OID（用于使用 sha256 对象格式的 Unborn 仓库）
pub(super) const EMPTY_TREE_OID_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// 只读 Git 扫描子进程超时上限（15 秒）
pub(super) const READONLY_GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// 扫描期间若仓库身份、HEAD、流程状态或 `.git/index` 指纹发生并发变化的最大重试次数
pub(super) const MAX_SCAN_CONSISTENCY_RETRIES: usize = 3;

/// `.git/index` 只读指纹（用于检测外部写入与版本推进，绝不修改 index）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFingerprint {
    pub exists: bool,
    pub byte_len: u64,
    pub modified_nanos: Option<u128>,
    pub content_hash: String,
}

impl IndexFingerprint {
    /// 仅按存在性、字节长度与内容哈希比较（忽略仅 mtime 变动，避免仅时间戳变化虚增 `index_version`）
    pub fn content_equals(&self, other: &Self) -> bool {
        self.exists == other.exists
            && self.byte_len == other.byte_len
            && self.content_hash == other.content_hash
    }
}

/// 固定 Index 快照中的单条不可变 Index 条目（源自纯只读 `git ls-files -s -z`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedIndexEntry {
    pub repo_path: String,
    pub stage: u8,
    pub mode: u32,
    pub blob_oid: String,
}

/// 固定 Index 快照（供 10C.4 AI 上下文与固定基准只读 Diff 消费）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedIndexSnapshot {
    pub repo_id: String,
    pub worktree_path: String,
    pub git_dir_path: String,
    pub common_dir_path: String,
    pub is_linked_worktree: bool,
    pub index_version: u64,
    pub head_kind: HeadKind,
    pub head_oid: Option<String>,
    pub index_fingerprint: IndexFingerprint,
    pub files: Vec<FileStatusEntry>,
    pub entries: Vec<FixedIndexEntry>,
    pub snapshot_id: String,
    pub(super) canonical_worktree_root: PathBuf,
    pub(super) canonical_git_dir: PathBuf,
    pub(super) canonical_common_dir: PathBuf,
}

impl FixedIndexSnapshot {
    /// 返回快照捕获时冻结的规范仓库身份绑定（复核期绝不再对预期路径调用 `canonicalize`，杜绝双漂移）
    pub(super) fn frozen_repo_binding(&self) -> GitRepoBinding {
        let worktree_root = if !self.canonical_worktree_root.as_os_str().is_empty()
            && self.canonical_worktree_root.to_string_lossy() == self.worktree_path
        {
            self.canonical_worktree_root.clone()
        } else {
            PathBuf::from(&self.worktree_path)
        };
        let git_dir = if !self.canonical_git_dir.as_os_str().is_empty()
            && self.canonical_git_dir.to_string_lossy() == self.git_dir_path
        {
            self.canonical_git_dir.clone()
        } else {
            PathBuf::from(&self.git_dir_path)
        };
        let common_dir = if !self.canonical_common_dir.as_os_str().is_empty()
            && self.canonical_common_dir.to_string_lossy() == self.common_dir_path
        {
            self.canonical_common_dir.clone()
        } else {
            PathBuf::from(&self.common_dir_path)
        };
        GitRepoBinding {
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree: self.is_linked_worktree,
        }
    }

    /// 返回快照捕获时冻结的规范 `(worktree_root, git_dir, common_dir, is_linked_worktree)` 身份元组
    pub fn frozen_canonical_identity(&self) -> (&Path, &Path, &Path, bool) {
        (
            &self.canonical_worktree_root,
            &self.canonical_git_dir,
            &self.canonical_common_dir,
            self.is_linked_worktree,
        )
    }
}

/// 由 `RepoHandle` 或首次打开阶段冻结的预期规范仓库身份（跨 `repo_manager` 与 `reader` 共享，绝不重解析预期值）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrozenRepoIdentity {
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub is_linked_worktree: bool,
}

/// 单次完整只读扫描产物
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoScanResult {
    pub snapshot: RepoSnapshot,
    pub index_fingerprint: IndexFingerprint,
    pub fixed_index_snapshot: FixedIndexSnapshot,
    pub canonical_worktree_root: PathBuf,
    pub canonical_git_dir: PathBuf,
    pub canonical_common_dir: PathBuf,
    pub is_linked_worktree: bool,
    pub worktree_fingerprint: String,
    pub status_filter_degraded: bool,
    pub status_degraded_reason: Option<String>,
    /// 扫描期按 `snapshot.files` 采集的每文件全量工作区指纹与节点身份表（仅在快照正式发布时写入不可变状态，绝不在未发布前覆盖全局缓存，P0-04）
    pub(crate) published_worktree_targets: HashMap<String, WorktreeTargetFingerprint>,
}

/// 原始 Diff 基准
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawDiffBasis {
    Staged,
    Unstaged,
}

/// LFS / Filter 只读兜底元信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiffFallback {
    pub used_filter_fallback: bool,
    pub detected_lfs_pointer: bool,
    pub detected_attributes_filters: Vec<String>,
    pub reason: Option<String>,
}

/// 原始差异读取结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiffOutput {
    pub basis: RawDiffBasis,
    pub repo_path: Option<String>,
    pub raw_bytes: Vec<u8>,
    pub fallback: RawDiffFallback,
}

/// 判断单条文件状态是否处于半选状态（同一路径同时存在非冲突的已暂存变更与未暂存工作区变更，含 `D ` + `??` 删除暂存后工作区保留/重建）
pub fn is_partially_staged(entry: &FileStatusEntry) -> bool {
    !entry.is_conflicted
        && is_non_conflict_staged_change(entry.index_status)
        && is_non_conflict_worktree_change(entry.worktree_status)
}

pub(super) fn is_non_conflict_staged_change(status: FileChangeStatus) -> bool {
    !matches!(
        status,
        FileChangeStatus::Unmodified | FileChangeStatus::Untracked | FileChangeStatus::Conflicted
    )
}

pub(super) fn is_non_conflict_worktree_change(status: FileChangeStatus) -> bool {
    !matches!(
        status,
        FileChangeStatus::Unmodified | FileChangeStatus::Conflicted
    )
}
