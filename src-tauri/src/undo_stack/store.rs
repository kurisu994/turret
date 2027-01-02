//! 按规范化仓库路径与物理目录身份双重隔离的有界进程内存撤销栈存储（不跨应用重启落盘，P1-01 / P1-11）

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use crate::ipc::{AppError, UndoStateResponse};
use crate::repo_manager::RepoPhysicalIdentity;

use super::types::UndoRecord;

/// 单仓默认最多保留的撤销记录条数（超出淘汰最旧记录）
pub const DEFAULT_MAX_UNDO_ENTRIES_PER_REPO: usize = 50;

/// 单文件写前字节快照默认体积上限（16 MiB，避免超大文件 Discard 导致内存无限增长）
pub const DEFAULT_MAX_UNDO_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// 单条撤销记录默认总内存字节上限（32 MiB）
pub const DEFAULT_MAX_UNDO_ENTRY_TOTAL_BYTES: usize = 32 * 1024 * 1024;

/// 单仓撤销栈默认总内存预算上限（128 MiB，超限时优先淘汰最旧记录）
pub const DEFAULT_MAX_UNDO_REPO_TOTAL_BYTES: usize = 128 * 1024 * 1024;

/// 撤销栈有界容量与字节预算配置（测试可定制小阈值以高效验证上限与淘汰边界）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoStackConfig {
    pub max_entries_per_repo: usize,
    pub max_file_bytes: u64,
    pub max_entry_total_bytes: usize,
    pub max_repo_total_bytes: usize,
}

impl Default for UndoStackConfig {
    fn default() -> Self {
        Self {
            max_entries_per_repo: DEFAULT_MAX_UNDO_ENTRIES_PER_REPO,
            max_file_bytes: DEFAULT_MAX_UNDO_FILE_BYTES,
            max_entry_total_bytes: DEFAULT_MAX_UNDO_ENTRY_TOTAL_BYTES,
            max_repo_total_bytes: DEFAULT_MAX_UNDO_REPO_TOTAL_BYTES,
        }
    }
}

/// 仓库撤销桶复合键：同时绑定规范 `canonical_git_dir` 与物理目录节点身份（同路径换仓立即自动隔离，P1-01）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct RepoUndoKey {
    pub(crate) canonical_git_dir: PathBuf,
    pub(crate) physical_identity: RepoPhysicalIdentity,
}

impl RepoUndoKey {
    pub(crate) fn new(canonical_git_dir: &Path, physical_identity: RepoPhysicalIdentity) -> Self {
        Self {
            canonical_git_dir: canonical_git_dir.to_path_buf(),
            physical_identity,
        }
    }
}

#[derive(Debug, Default)]
struct RepoUndoBucket {
    /// 共享不可变 `Arc<UndoRecord>`，预览与重验零深拷贝（P1-11）
    entries: VecDeque<Arc<UndoRecord>>,
    total_bytes: usize,
    last_skipped_reason: Option<String>,
}

#[derive(Debug, Default)]
struct UndoStackState {
    /// Key 为 `(canonical_git_dir, RepoPhysicalIdentity)`，确保每仓、linked worktree 及同路径换仓均严格隔离
    buckets: HashMap<RepoUndoKey, RepoUndoBucket>,
    /// 全局 `entry_id -> (RepoUndoKey, repo_id)` 索引，用于精准识别并拒绝跨仓库或旧物理实例的 `entry_id`
    entry_owners: HashMap<String, (RepoUndoKey, String)>,
}

/// 进程内存级按仓库与物理身份隔离的撤销栈存储
#[derive(Debug)]
pub struct UndoStackStore {
    config: StdMutex<UndoStackConfig>,
    state: StdMutex<UndoStackState>,
}

impl Default for UndoStackStore {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoStackStore {
    /// 获取进程级全局共享撤销栈实例（与 `RepoManager::shared()` 绑定）
    pub fn shared() -> &'static Arc<Self> {
        static SHARED: OnceLock<Arc<UndoStackStore>> = OnceLock::new();
        SHARED.get_or_init(|| Arc::new(Self::new()))
    }

    /// 构造独立隔离的撤销栈实例（每个隔离 `AppState` / `RepoManager` 独占一份）
    pub fn new() -> Self {
        Self::with_config(UndoStackConfig::default())
    }

    /// 使用指定容量与字节上限构造独立撤销栈实例
    pub fn with_config(config: UndoStackConfig) -> Self {
        Self {
            config: StdMutex::new(config),
            state: StdMutex::new(UndoStackState::default()),
        }
    }

    /// 构造共享 `Arc<UndoStackStore>` 实例
    pub fn new_shared() -> Arc<Self> {
        Arc::new(Self::new())
    }

    /// 读取当前生效的有界配置
    pub fn config(&self) -> UndoStackConfig {
        *self
            .config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 动态调整当前撤销栈的容量与字节上限（供测试验证大文件上限与淘汰边界）
    pub fn set_config(&self, config: UndoStackConfig) {
        let mut guard = self
            .config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = config;
    }

    /// 校验单个待备份文件大小是否超出撤销栈单文件字节上限
    pub fn check_file_size_within_limit(
        &self,
        display_path: &str,
        byte_len: u64,
    ) -> Result<(), AppError> {
        let cfg = self.config();
        if byte_len > cfg.max_file_bytes {
            return Err(AppError::invalid_input(format!(
                "文件 '{display_path}' 体积为 {byte_len} 字节，超过撤销栈单文件备份上限（{} 字节），已拒绝记录该备份以避免内存无限增长",
                cfg.max_file_bytes
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_snapshot_file_too_large",
                "filePath": display_path,
                "byteLen": byte_len,
                "maxFileBytes": cfg.max_file_bytes,
            })));
        }
        Ok(())
    }

    /// 校验整条记录累计捕获字节数是否超出单条上限
    pub fn check_entry_bytes_within_limit(&self, total_bytes: usize) -> Result<(), AppError> {
        let cfg = self.config();
        if total_bytes > cfg.max_entry_total_bytes {
            return Err(AppError::invalid_input(format!(
                "本次操作需备份的数据体积为 {total_bytes} 字节，超过单条撤销记录内存上限（{} 字节），已拒绝记录该备份以避免内存无限增长",
                cfg.max_entry_total_bytes
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_snapshot_entry_too_large",
                "entryBytes": total_bytes,
                "maxEntryBytes": cfg.max_entry_total_bytes,
            })));
        }
        Ok(())
    }

    /// 记录指定仓库最近一次成功写操作因体积超限或装配失败而跳过入栈的可读中文说明，
    /// 同时清空过期的旧栈顶以防无提示继续展示早于本次写操作的旧记录（P1-08）
    pub(crate) fn record_skipped_reason(
        &self,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
        reason: String,
    ) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);
        let mut stale_ids = Vec::new();
        {
            let bucket = guard.buckets.entry(key).or_default();
            while let Some(old) = bucket.entries.pop_front() {
                stale_ids.push(old.entry_id.clone());
            }
            bucket.total_bytes = 0;
            bucket.last_skipped_reason = Some(reason);
        }
        for old_id in stale_ids {
            guard.entry_owners.remove(&old_id);
        }
    }

    /// 将已成功完成写操作的撤销记录压入对应仓库的栈顶；超限时记录跳过原因并返回明确中文错误
    pub(crate) fn push_record(&self, mut record: UndoRecord) -> Result<(), AppError> {
        // 统一以精确字节统计结果为准，防止调用方低估实际堆占用（P1-11）
        let computed = UndoRecord::compute_exact_bytes(
            &record.entry_id,
            &record.repo_id,
            &record.canonical_git_dir,
            &record.canonical_worktree_root,
            &record.summary,
            &record.payload,
        );
        if record.approx_bytes < computed {
            record.approx_bytes = computed;
        }

        let cfg = self.config();
        if cfg.max_entries_per_repo == 0 {
            return Err(AppError::invalid_input(
                "撤销栈单仓容量配置为 0，无法记录撤销条目",
            ));
        }
        if record.approx_bytes > cfg.max_entry_total_bytes {
            let err = AppError::invalid_input(format!(
                "撤销记录「{}」占用 {} 字节，超过单条撤销记录内存上限（{} 字节），已拒绝入栈以避免内存无限增长",
                record.summary, record.approx_bytes, cfg.max_entry_total_bytes
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_snapshot_entry_too_large",
                "entryBytes": record.approx_bytes,
                "maxEntryBytes": cfg.max_entry_total_bytes,
            }));
            self.record_skipped_reason(
                &record.canonical_git_dir,
                record.physical_identity,
                err.message.clone(),
            );
            return Err(err);
        }
        if record.approx_bytes > cfg.max_repo_total_bytes {
            let err = AppError::invalid_input(format!(
                "撤销记录「{}」占用 {} 字节，超过单仓撤销栈总内存上限（{} 字节），已拒绝入栈以避免内存无限增长",
                record.summary, record.approx_bytes, cfg.max_repo_total_bytes
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "undo_snapshot_repo_budget_exceeded",
                "entryBytes": record.approx_bytes,
                "maxRepoBytes": cfg.max_repo_total_bytes,
            }));
            self.record_skipped_reason(
                &record.canonical_git_dir,
                record.physical_identity,
                err.message.clone(),
            );
            return Err(err);
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(&record.canonical_git_dir, record.physical_identity);
        let entry_id = record.entry_id.clone();
        let repo_id = record.repo_id.clone();
        let entry_bytes = record.approx_bytes;
        let shared_record = Arc::new(record);

        let mut evicted_ids = Vec::new();
        {
            let bucket = guard.buckets.entry(key.clone()).or_default();
            // 淘汰超出条数上限的最旧记录
            while bucket.entries.len() >= cfg.max_entries_per_repo {
                if let Some(oldest) = bucket.entries.pop_front() {
                    bucket.total_bytes = bucket.total_bytes.saturating_sub(oldest.approx_bytes);
                    evicted_ids.push(oldest.entry_id.clone());
                } else {
                    break;
                }
            }
            // 淘汰超出单仓总内存上限的最旧记录
            while bucket.total_bytes.saturating_add(entry_bytes) > cfg.max_repo_total_bytes {
                if let Some(oldest) = bucket.entries.pop_front() {
                    bucket.total_bytes = bucket.total_bytes.saturating_sub(oldest.approx_bytes);
                    evicted_ids.push(oldest.entry_id.clone());
                } else {
                    break;
                }
            }

            bucket.total_bytes = bucket.total_bytes.saturating_add(entry_bytes);
            bucket.last_skipped_reason = None;
            bucket.entries.push_back(shared_record);
        }

        for old_id in evicted_ids {
            guard.entry_owners.remove(&old_id);
        }
        guard.entry_owners.insert(entry_id, (key, repo_id));
        Ok(())
    }

    /// 查询指定仓库（含物理目录身份绑定）当前的撤销栈状态摘要（只读，不修改栈）
    pub fn get_repo_state(
        &self,
        repo_id: &str,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
    ) -> UndoStateResponse {
        let cfg = self.config();
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let max_stack_depth = u32::try_from(cfg.max_entries_per_repo).unwrap_or(u32::MAX);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);
        let Some(bucket) = guard.buckets.get(&key) else {
            return UndoStateResponse {
                repo_id: repo_id.to_string(),
                can_undo: false,
                stack_depth: 0,
                max_stack_depth,
                top_entry: None,
                last_skipped_reason: None,
            };
        };
        let stack_depth = u32::try_from(bucket.entries.len()).unwrap_or(u32::MAX);
        let top_entry = bucket.entries.back().map(|r| r.to_summary());
        UndoStateResponse {
            repo_id: repo_id.to_string(),
            can_undo: top_entry.is_some(),
            stack_depth,
            max_stack_depth,
            top_entry,
            last_skipped_reason: bucket.last_skipped_reason.clone(),
        }
    }

    /// 纯只读共享获取指定仓库栈顶不可变记录（零深拷贝，严格核验跨仓与物理仓库实例身份归属，P1-01 / P1-11）
    pub(crate) fn peek_top_checked(
        &self,
        repo_id: &str,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
        expected_entry_id: Option<&str>,
    ) -> Result<Arc<UndoRecord>, AppError> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);

        if let Some(req_entry_id) = expected_entry_id {
            if let Some((owner_key, owner_repo_id)) = guard.entry_owners.get(req_entry_id) {
                if owner_key != &key || owner_repo_id != repo_id {
                    let msg = if owner_key.canonical_git_dir == canonical_git_dir
                        && owner_key.physical_identity != physical_identity
                    {
                        format!(
                            "撤销记录 '{req_entry_id}' 属于同路径下的旧物理仓库实例，当前仓库已发生换仓，禁止跨实例预览或撤销"
                        )
                    } else {
                        format!(
                            "撤销记录 '{req_entry_id}' 属于其他仓库（{owner_repo_id}），禁止在当前仓库（{repo_id}）执行预览或撤销"
                        )
                    };
                    return Err(AppError::invalid_input(msg).with_sanitized_details(
                        serde_json::json!({
                            "reason": "undo_entry_repo_mismatch",
                            "entryId": req_entry_id,
                            "requestedRepoId": repo_id,
                        }),
                    ));
                }
            }
        }

        let Some(bucket) = guard.buckets.get(&key) else {
            return Err(AppError::invalid_input("当前仓库没有可撤销的操作记录")
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_stack_empty",
                    "repoId": repo_id,
                })));
        };

        let Some(top) = bucket.entries.back() else {
            return Err(AppError::invalid_input("当前仓库没有可撤销的操作记录")
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_stack_empty",
                    "repoId": repo_id,
                })));
        };

        if top.repo_id != repo_id
            || top.canonical_git_dir != canonical_git_dir
            || top.physical_identity != physical_identity
        {
            return Err(AppError::invalid_input(format!(
                "栈顶撤销记录归属仓库或物理实例与当前仓库（{repo_id}）不匹配，已拒绝访问"
            )));
        }

        if let Some(req_entry_id) = expected_entry_id {
            if top.entry_id != req_entry_id {
                return Err(AppError::stale_state(
                    format!(
                        "目标撤销记录 '{req_entry_id}' 已不是当前仓库栈顶（当前栈顶为 '{}'），请重新预览后再操作",
                        top.entry_id
                    ),
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_entry_not_top",
                    "requestedEntryId": req_entry_id,
                    "currentTopEntryId": top.entry_id,
                    "requiresRePreview": true,
                })));
            }
        }

        Ok(Arc::clone(top))
    }

    /// 仅在撤销成功还原后精确弹出指定仓库的栈顶记录，并返回剩余栈状态
    pub(crate) fn pop_top_if_matches(
        &self,
        repo_id: &str,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
        expected_entry_id: &str,
    ) -> Result<(Arc<UndoRecord>, u32, Option<crate::ipc::UndoEntrySummary>), AppError> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);
        let Some(bucket) = guard.buckets.get_mut(&key) else {
            return Err(AppError::stale_state(
                format!("撤销记录 '{expected_entry_id}' 已不存在于仓库 '{repo_id}' 的撤销栈中"),
                None,
                None,
                None,
            ));
        };
        let matches_top = bucket.entries.back().is_some_and(|top| {
            top.entry_id == expected_entry_id
                && top.repo_id == repo_id
                && top.canonical_git_dir == canonical_git_dir
                && top.physical_identity == physical_identity
        });
        if !matches_top {
            return Err(AppError::stale_state(
                format!("撤销记录 '{expected_entry_id}' 已不再位于仓库 '{repo_id}' 的栈顶"),
                None,
                None,
                None,
            ));
        }
        let popped = bucket
            .entries
            .pop_back()
            .expect("top entry verified present");
        bucket.total_bytes = bucket.total_bytes.saturating_sub(popped.approx_bytes);
        let remaining = u32::try_from(bucket.entries.len()).unwrap_or(u32::MAX);
        let next_top = bucket.entries.back().map(|r| r.to_summary());
        guard.entry_owners.remove(&popped.entry_id);
        Ok((popped, remaining, next_top))
    }

    /// 连续撤销 Drop Stash 时，在弹出刚恢复成功的栈顶记录之后，若新栈顶也是连续的 `DropStash` 记录且仅因
    /// Turret 自身恢复栈顶重写了末行 reflog 元数据导致字节微差，在严格核验连续归属后同步刷新新栈顶的验证基线（R3-16）
    pub(crate) fn reconcile_next_drop_stash_logs_after_pop(
        &self,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
        popped_record: &UndoRecord,
        actual_after_logs: &[u8],
    ) {
        let super::types::UndoPayload::DropStash {
            dropped_index: 0,
            pre_stash_entries: popped_pre_entries,
            is_files_backend: true,
            pre_logs_bytes: Some(popped_pre_logs),
            ..
        } = &popped_record.payload
        else {
            return;
        };
        if popped_pre_logs.as_slice() == actual_after_logs {
            return;
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);
        let Some(bucket) = guard.buckets.get_mut(&key) else {
            return;
        };
        let Some(next_arc) = bucket.entries.back_mut() else {
            return;
        };
        let super::types::UndoPayload::DropStash {
            post_stash_entries: next_post_entries,
            is_files_backend: true,
            pre_logs_bytes: Some(next_pre_logs),
            post_logs_bytes: Some(next_post_logs),
            ..
        } = &next_arc.payload
        else {
            return;
        };
        // 严格证明两者是连续 LIFO 删除：前一条记录的写后列表与原始 reflog 必须与刚弹出记录的写前完全相等
        if next_post_entries != popped_pre_entries || next_post_logs != popped_pre_logs {
            return;
        }
        let Some((new_post_logs, new_pre_logs)) =
            super::stash_restore::reconcile_logs_after_top_stash_restore(
                next_post_logs,
                next_pre_logs,
                actual_after_logs,
            )
        else {
            return;
        };
        let old_bytes = next_arc.approx_bytes;
        let mut cloned = (**next_arc).clone();
        if let super::types::UndoPayload::DropStash {
            pre_logs_bytes,
            post_logs_bytes,
            ..
        } = &mut cloned.payload
        {
            *pre_logs_bytes = Some(new_pre_logs);
            *post_logs_bytes = Some(new_post_logs);
        }
        cloned.approx_bytes = UndoRecord::compute_exact_bytes(
            &cloned.entry_id,
            &cloned.repo_id,
            &cloned.canonical_git_dir,
            &cloned.canonical_worktree_root,
            &cloned.summary,
            &cloned.payload,
        );
        bucket.total_bytes = bucket
            .total_bytes
            .saturating_sub(old_bytes)
            .saturating_add(cloned.approx_bytes);
        *next_arc = Arc::new(cloned);
    }

    /// 返回指定仓库当前栈内总实际统计字节数（用于内存边界观测与单测验证）
    pub fn repo_total_bytes(
        &self,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
    ) -> usize {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);
        guard.buckets.get(&key).map_or(0, |b| b.total_bytes)
    }

    /// 清空指定仓库与物理实例的内存撤销栈（不触碰其他仓库或其他物理实例）
    pub fn clear_repo(
        &self,
        canonical_git_dir: &Path,
        physical_identity: RepoPhysicalIdentity,
    ) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = RepoUndoKey::new(canonical_git_dir, physical_identity);
        if let Some(bucket) = guard.buckets.remove(&key) {
            for entry in bucket.entries {
                guard.entry_owners.remove(&entry.entry_id);
            }
        }
    }
}
