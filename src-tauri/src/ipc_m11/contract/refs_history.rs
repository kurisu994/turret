//! M1.1 引用浏览、分支操作、提交历史分页、提交详情与 Amend 基线契约

use super::{Deserialize, FileChangeStatus, RepoSnapshot, Serialize};

// ============================================================================
// 5. 引用浏览、分支管理与检出
// ============================================================================

/// Git 引用类别枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum RefKind {
    LocalBranch,
    RemoteBranch,
    Tag,
}

/// 侧栏引用选中意图枚举（区分只读浏览历史与执行真实检出）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum RefSelectionIntent {
    BrowseHistory,
    Checkout,
}

/// 本地分支相对上游追踪分支的领先/落后计数
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefAheadBehind {
    pub ahead: u32,
    pub behind: u32,
    pub diverged: bool,
}

/// 单个分支或标签引用条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefEntry {
    pub full_name: String,
    pub short_name: String,
    pub kind: RefKind,
    pub target_oid: String,
    pub is_head: bool,
    pub upstream_full_name: Option<String>,
    pub ahead_behind: Option<RefAheadBehind>,
    pub remote_name: Option<String>,
    /// 远端直接引用由有效 fetch refspec 唯一映射出的可跟踪远端源分支短名（如 `release/HEAD`）；
    /// 仅由后端核实非符号直接引用且存在唯一合法映射时填充，向后兼容旧契约缺省为 `None`（R3-P2-01）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trackable_branch_name: Option<String>,
}

/// 列出仓库完整引用树请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRefsRequest {
    pub repo_id: String,
}

/// 仓库引用树快照（按本地分支、远端分支与标签分组）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefTreeSnapshot {
    pub repo_id: String,
    pub state_version: u64,
    pub head_ref: Option<String>,
    pub head_oid: Option<String>,
    pub dirty: bool,
    pub last_fetch_timestamp_ms: Option<u64>,
    pub local_branches: Vec<RefEntry>,
    pub remote_branches: Vec<RefEntry>,
    pub tags: Vec<RefEntry>,
}

/// 创建本地分支请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchCreateRequest {
    pub repo_id: String,
    pub name: String,
    pub start_point: Option<String>,
    pub checkout_after_create: bool,
    /// 是否将 `start_point` 作为远端跟踪分支并建立本地 upstream 跟踪关系（缺省为 `false`）
    #[serde(default)]
    pub track_upstream: bool,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 重命名本地分支请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchRenameRequest {
    pub repo_id: String,
    pub old_name: String,
    pub new_name: String,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 删除本地分支请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchDeleteRequest {
    pub repo_id: String,
    pub name: String,
    pub force: bool,
    pub operation_id: String,
    pub expected_state_version: u64,
    /// 可选的确认目标提交 OID（40/64 位十六进制）；提供时后端在写锁内以原子比较更新保护该引用，目标变化时拒绝并要求重新确认
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_oid: Option<String>,
}

/// 检出目标引用请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRefRequest {
    pub repo_id: String,
    pub target_ref: String,
    pub intent: RefSelectionIntent,
    pub operation_id: String,
    pub expected_state_version: u64,
    /// 可选的确认目标提交 OID（40/64 位十六进制非全零）；提供时写锁内复核解析提交 OID 严格一致，防止确认后标签/引用重指（W4A-R1-P1-08）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_target_oid: Option<String>,
}

/// 合并指定源分支请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeBranchRequest {
    pub repo_id: String,
    pub source_ref: String,
    pub no_fast_forward: bool,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 将当前分支变基至目标引用请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RebaseBranchRequest {
    pub repo_id: String,
    pub onto_ref: String,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 分支与检出写操作统一响应（同时返回最新仓库快照与引用树快照）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchOperationResponse {
    pub operation_id: String,
    pub snapshot: RepoSnapshot,
    pub refs: RefTreeSnapshot,
}

// ============================================================================
// 6. 历史游标、Parent、Commit 详情与 Amend 基准
// ============================================================================

/// 提交历史分页稳定游标（绑定末条 OID、提交者时间戳与偏移以应对同时间戳提交）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitHistoryCursor {
    pub last_oid: String,
    pub last_committer_timestamp_sec: i64,
    pub offset: u64,
}

/// 分页查询提交历史请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitHistoryRequest {
    pub repo_id: String,
    pub ref_name: Option<String>,
    pub cursor: Option<CommitHistoryCursor>,
    pub limit: u32,
    pub request_id: String,
}

/// 提交历史列表单条摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitSummaryEntry {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
    pub author_name: String,
    pub author_email: String,
    pub author_timestamp_sec: i64,
    pub committer_timestamp_sec: i64,
    pub parent_oids: Vec<String>,
    pub ref_badges: Vec<String>,
    pub is_head: bool,
    pub is_merge: bool,
    pub is_root: bool,
}

/// 提交历史单页响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitHistoryPage {
    pub repo_id: String,
    pub ref_name: Option<String>,
    pub request_id: String,
    pub state_version: u64,
    pub entries: Vec<CommitSummaryEntry>,
    pub next_cursor: Option<CommitHistoryCursor>,
    pub has_more: bool,
}

/// 合并提交或普通提交的父提交简要信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitParentSummary {
    pub oid: String,
    pub short_oid: String,
    pub subject: String,
}

/// 单个提交内的变更文件条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFileEntry {
    pub repo_path: String,
    pub display_path: String,
    pub old_path: Option<String>,
    pub status: FileChangeStatus,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
}

/// 查询指定提交详情请求（支持为合并提交显式选择比较基准 `parentOid`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDetailRequest {
    pub repo_id: String,
    pub commit_oid: String,
    pub parent_oid: Option<String>,
    pub request_id: String,
}

/// 指定提交完整元数据与变更文件清单响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDetailResponse {
    pub repo_id: String,
    pub request_id: String,
    pub commit_oid: String,
    pub selected_parent_oid: Option<String>,
    pub parent_oids: Vec<String>,
    pub parents: Vec<CommitParentSummary>,
    pub subject: String,
    pub body: String,
    pub author_name: String,
    pub author_email: String,
    pub author_timestamp_sec: i64,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_timestamp_sec: i64,
    pub ref_badges: Vec<String>,
    pub files: Vec<CommitFileEntry>,
}

/// 获取 Amend 提交基线信息请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmendBaselineRequest {
    pub repo_id: String,
}

/// Amend 提交基线信息响应（暴露根提交、合并提交与已推送上游风险标记）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmendBaselineResponse {
    pub repo_id: String,
    pub state_version: u64,
    pub index_version: u64,
    pub head_oid: String,
    pub parent_oids: Vec<String>,
    pub subject: String,
    pub body: String,
    pub is_root_commit: bool,
    pub is_merge_commit: bool,
    pub is_pushed_to_upstream: bool,
    pub upstream_ref: Option<String>,
    pub can_amend_message_only: bool,
}
