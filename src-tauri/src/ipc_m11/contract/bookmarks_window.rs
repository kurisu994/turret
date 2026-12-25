//! M1.1 书签、最近仓库与多仓窗口聚焦去重路由契约

use super::{Deserialize, RepoSnapshot, Serialize};

// ============================================================================
// 1. 书签与最近列表
// ============================================================================

/// 书签分组文件夹条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkFolder {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub sort_order: u32,
}

/// 书签关联仓库的轻量状态摘要（用于书签页展示 HEAD、领先/落后与脏状态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkRepoSummary {
    pub repo_id: Option<String>,
    pub head_ref: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub diverged: bool,
    pub dirty: bool,
    pub last_fetch_timestamp_ms: Option<u64>,
}

/// 单个持久化仓库书签条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkEntry {
    pub id: String,
    pub name: String,
    pub worktree_path: String,
    pub canonical_git_dir_path: String,
    pub folder_id: Option<String>,
    pub sort_order: u32,
    pub added_at_ms: u64,
    pub summary: Option<BookmarkRepoSummary>,
}

/// 最近打开仓库记录条目
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentRepoEntry {
    pub worktree_path: String,
    pub canonical_git_dir_path: String,
    pub display_name: String,
    pub last_opened_at_ms: u64,
}

/// 书签与最近仓库持久化存储完整快照
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkStoreSnapshot {
    pub schema_version: u32,
    pub folders: Vec<BookmarkFolder>,
    pub bookmarks: Vec<BookmarkEntry>,
    pub recents: Vec<RecentRepoEntry>,
}

/// 书签与分组目录变更请求联合体（按 `kind` 区分操作类型）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum BookmarkMutationRequest {
    /// 新增仓库书签
    #[serde(rename_all = "camelCase")]
    AddBookmark {
        name: String,
        worktree_path: String,
        folder_id: Option<String>,
    },
    /// 更新已有书签名称或所属文件夹
    #[serde(rename_all = "camelCase")]
    UpdateBookmark {
        bookmark_id: String,
        name: String,
        folder_id: Option<String>,
    },
    /// 删除指定书签
    #[serde(rename_all = "camelCase")]
    RemoveBookmark { bookmark_id: String },
    /// 新建书签文件夹
    #[serde(rename_all = "camelCase")]
    CreateFolder {
        name: String,
        parent_id: Option<String>,
    },
    /// 重命名指定书签文件夹
    #[serde(rename_all = "camelCase")]
    RenameFolder { folder_id: String, name: String },
    /// 删除指定书签文件夹
    #[serde(rename_all = "camelCase")]
    RemoveFolder { folder_id: String },
    /// 批量重排文件夹与书签顺序
    #[serde(rename_all = "camelCase")]
    Reorder {
        folder_ids: Vec<String>,
        bookmark_ids: Vec<String>,
    },
}

// ============================================================================
// 2. 窗口聚焦与多仓去重路由
// ============================================================================

/// 按路径聚焦已有仓库窗口或打开新仓库窗口的请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowFocusRequest {
    pub path: String,
    pub preferred_window_label: Option<String>,
    pub request_id: String,
}

/// 窗口聚焦或开窗操作的路由结果枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum WindowFocusOutcome {
    /// 已创建并打开新的独立仓库窗口
    OpenedNew,
    /// 同仓已存在对应窗口，已直接激活聚焦
    FocusedExisting,
    /// 同仓正在并发打开中，当前请求复用并发占位等待结果
    ReservedConcurrent,
}

/// 窗口聚焦或开窗响应（返回规范化路径、窗口标签与可选初始仓库快照）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowFocusResponse {
    pub outcome: WindowFocusOutcome,
    pub window_label: String,
    pub repo_id: String,
    pub canonical_worktree_path: String,
    pub canonical_git_dir_path: String,
    pub snapshot: Option<RepoSnapshot>,
}
