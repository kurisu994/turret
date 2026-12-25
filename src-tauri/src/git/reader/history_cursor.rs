//! 提交历史游标锚点缓存。

use super::{lock_std_mutex, NEXT_CACHE_ACCESS_SEQ};
use crate::ipc::CommitHistoryCursor;
use crate::ipc::HeadKind;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;

/// 历史分页服务端游标提交图锚点缓存上限（防止无界增长）
pub(super) const MAX_HISTORY_CURSOR_ANCHORS: usize = 512;

/// 历史分页服务端游标提交图锚点键（不修改冻结 `CommitHistoryCursor` DTO，按仓库、会话代次、目标引用与游标唯一索引）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryCursorAnchorKey {
    pub(super) repo_id: String,
    pub(super) session_generation: u64,
    pub(super) ref_name: Option<String>,
    pub(super) cursor: CommitHistoryCursor,
}

// 冻结的 CommitHistoryCursor DTO 未派生 Hash，这里为内部锚点键手写 Hash（不改动 ipc_m11.rs）

impl std::hash::Hash for HistoryCursorAnchorKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.repo_id.hash(state);
        self.session_generation.hash(state);
        self.ref_name.hash(state);
        self.cursor.last_oid.hash(state);
        self.cursor.last_committer_timestamp_sec.hash(state);
        self.cursor.offset.hash(state);
    }
}

/// 历史分页服务端游标提交图锚点值（固定首次查询解析出的提交图顶点 OID 与初始 HEAD 绑定状态）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryCursorAnchor {
    pub(super) pinned_tip_oid: String,
    pub(super) initial_head_kind: HeadKind,
    pub(super) initial_head_branch: Option<String>,
    access_seq: u64,
}

pub(super) static HISTORY_CURSOR_ANCHOR_CACHE: OnceLock<
    StdMutex<HashMap<HistoryCursorAnchorKey, HistoryCursorAnchor>>,
> = OnceLock::new();

pub(super) fn record_history_cursor_anchor(
    key: HistoryCursorAnchorKey,
    pinned_tip_oid: String,
    initial_head_kind: HeadKind,
    initial_head_branch: Option<String>,
) {
    let cache = HISTORY_CURSOR_ANCHOR_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    if !map.contains_key(&key) && map.len() >= MAX_HISTORY_CURSOR_ANCHORS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, val)| val.access_seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    map.insert(
        key,
        HistoryCursorAnchor {
            pinned_tip_oid,
            initial_head_kind,
            initial_head_branch,
            access_seq,
        },
    );
}

pub(super) fn lookup_history_cursor_anchor(
    key: &HistoryCursorAnchorKey,
) -> Option<HistoryCursorAnchor> {
    let cache = HISTORY_CURSOR_ANCHOR_CACHE.get()?;
    let mut map = lock_std_mutex(cache);
    if let Some(anchor) = map.get_mut(key) {
        anchor.access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
        return Some(anchor.clone());
    }
    None
}

pub(super) fn evict_history_cursor_anchors_for_repo(repo_id: &str) {
    let Some(cache) = HISTORY_CURSOR_ANCHOR_CACHE.get() else {
        return;
    };
    let mut map = lock_std_mutex(cache);
    map.retain(|k, _| k.repo_id != repo_id);
}
