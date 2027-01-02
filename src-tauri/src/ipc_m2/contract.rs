//! Milestone 2 Wave 1A（20P / 20A.2 / 20B.1）仓库级本地撤销栈 IPC 契约 DTO

use super::{Deserialize, RepoSnapshot, Serialize};

/// 撤销预览签发、执行时强校验的重验令牌前缀
pub const UNDO_REVALIDATION_TOKEN_PREFIX: &str = "undo-reval-";

/// 支持仓库级本地撤销的操作类型枚举（覆盖全部 d04 场景，并预留 Wave 3A `LineDiscard`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum UndoActionKind {
    /// 普通提交（含仓库首个 root commit）
    Commit,
    /// 修正上一次提交（Amend）
    Amend,
    /// 合并分支（含 fast-forward 与普通 merge commit）
    Merge,
    /// 重置当前分支（Soft 模式）
    ResetSoft,
    /// 重置当前分支（Mixed 模式）
    ResetMixed,
    /// 重置当前分支（Hard 模式）
    ResetHard,
    /// 切换本地分支或检出目标引用
    CheckoutBranch,
    /// 删除本地分支
    DeleteBranch,
    /// 删除 Stash 条目（Drop）
    DropStash,
    /// 丢弃工作区文件更改（File Discard）
    FileDiscard,
    /// 丢弃单个 Hunk 更改（Hunk Discard）
    HunkDiscard,
    /// 丢弃选中行更改（为 Wave 3A Line Discard 预留变体）
    LineDiscard,
}

impl UndoActionKind {
    /// 返回面向用户的中文操作类型名称
    pub fn display_label(self) -> &'static str {
        match self {
            Self::Commit => "提交",
            Self::Amend => "修正提交",
            Self::Merge => "合并分支",
            Self::ResetSoft => "重置提交（Soft）",
            Self::ResetMixed => "重置提交（Mixed）",
            Self::ResetHard => "重置提交（Hard）",
            Self::CheckoutBranch => "切换分支",
            Self::DeleteBranch => "删除分支",
            Self::DropStash => "删除贮藏",
            Self::FileDiscard => "丢弃文件更改",
            Self::HunkDiscard => "丢弃代码块更改",
            Self::LineDiscard => "丢弃行更改",
        }
    }
}

/// 撤销预览中受影响的对象范围类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum UndoScopeItemKind {
    /// HEAD 指向（分支或分离头）
    Head,
    /// 本地分支引用 OID
    BranchRef,
    /// 分支本地配置（如 upstream remote/merge/rebase）
    BranchConfig,
    /// 暂存区（Index）
    Index,
    /// 工作区文件或目录
    WorktreeFile,
    /// 本地 Stash 引用栈
    Stash,
}

/// 撤销预览或执行前重验检出的外部二次修改类别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum UndoExternalChangeKind {
    /// HEAD 符号引用或指向的提交发生外部变化
    HeadMoved,
    /// 受影响的本地分支引用发生外部创建、删除或移动
    BranchRefMoved,
    /// 暂存区（Index）发生外部修改
    IndexModified,
    /// 受影响的工作区文件发生外部内容或权限修改
    WorktreeFileModified,
    /// 预期不存在的路径被外部新建了文件或目录
    WorktreeFileCreated,
    /// 预期存在的工作区文件被外部删除
    WorktreeFileDeleted,
    /// Stash 引用栈发生外部变更
    StashChanged,
    /// 仓库当前处于进行中操作（Merge/Rebase/Cherry-pick/Revert）或存在未解决冲突
    RepoOperationActive,
}

/// 撤销栈条目的公开摘要信息（绝不泄露大文件原始字节）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoEntrySummary {
    /// 撤销条目全局唯一标识
    pub entry_id: String,
    /// 归属仓库唯一标识
    pub repo_id: String,
    /// 操作类型
    pub action_kind: UndoActionKind,
    /// 面向用户的中文操作摘要
    pub summary: String,
    /// 入栈时间戳（Unix 毫秒）
    pub created_at_ms: u64,
    /// 受影响的工作区路径展示清单（去重有序）
    pub affected_paths: Vec<String>,
    /// 受影响的本地引用名称清单（去重有序）
    pub affected_refs: Vec<String>,
}

/// 查询仓库撤销栈状态请求 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UndoStateRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
}

/// 查询仓库撤销栈状态响应 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoStateResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 当前是否可撤销（栈顶存在可用记录）
    pub can_undo: bool,
    /// 当前仓库撤销栈深度
    pub stack_depth: u32,
    /// 单仓撤销栈最大容量上限
    pub max_stack_depth: u32,
    /// 栈顶撤销条目摘要（栈空时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_entry: Option<UndoEntrySummary>,
    /// 最近一次因体积超限等保护策略而拒绝记录入栈的可读中文说明（无跳过记录时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_skipped_reason: Option<String>,
}

/// 预览仓库撤销操作请求 DTO（纯只读，绝不消耗或修改任何备份）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UndoPreviewRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 可选：期望预览的栈顶条目 ID（提供时严格校验归属当前仓库且位于栈顶）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_entry_id: Option<String>,
}

/// 撤销预览中的单条恢复范围对比项
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoPreviewScopeItem {
    /// 受影响对象类别
    pub kind: UndoScopeItemKind,
    /// 受影响目标标识（如 `HEAD`、`refs/heads/main`、文件相对路径或 `refs/stash`）
    pub target: String,
    /// 撤销后将恢复到的目标值说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_target_value: Option<String>,
    /// 当前仓库实时观测值说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    /// 面向用户的中文范围说明
    pub description: String,
}

/// 撤销预览中检出的单条外部二次修改项
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoExternalChangeItem {
    /// 外部二次修改类别
    pub kind: UndoExternalChangeKind,
    /// 受影响目标标识（引用名、文件路径或仓库状态）
    pub target: String,
    /// 原写操作完成后的预期值说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_post_write_value: Option<String>,
    /// 当前实时观测到的外部变更后值说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_current_value: Option<String>,
    /// 面向用户的中文冲突/二改说明
    pub description: String,
}

/// 预览仓库撤销操作响应 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoPreviewResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 本次预览对应的栈顶撤销条目 ID
    pub entry_id: String,
    /// 操作类型
    pub action_kind: UndoActionKind,
    /// 面向用户的中文操作摘要
    pub summary: String,
    /// 原记录入栈时间戳（Unix 毫秒）
    pub created_at_ms: u64,
    /// 本次撤销的操作范围与新旧值对比清单
    pub scope_items: Vec<UndoPreviewScopeItem>,
    /// 是否检出外部二次修改
    pub has_external_changes: bool,
    /// 检出的外部二次修改明细列表
    pub external_changes: Vec<UndoExternalChangeItem>,
    /// 当前预览状态下是否允许执行撤销（无强制安全阻断时为 `true`；命中硬阻断时为 `false`，即使勾选确认覆盖也不可执行，R2-26）
    pub can_execute: bool,
    /// 当 `can_execute == false` 时的中文强制阻断原因说明（允许执行时省略，R2-26）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocking_reason: Option<String>,
    /// 是否需要用户明确确认覆盖外部二次修改（仅当 `can_execute && has_external_changes` 时为 `true`，R2-26）
    pub requires_overwrite_confirmation: bool,
    /// 绑定当前观测状态、仓库规范路径与 `entry_id` 的重验令牌（执行撤销时必须原样回传）
    pub revalidation_token: String,
    /// 预览时观测到的仓库已发布状态版本号
    pub observed_state_version: u64,
    /// 预览时观测到的仓库已发布 Index 版本号
    pub observed_index_version: u64,
}

/// 执行仓库撤销操作请求 DTO（写前必须重验实时状态与 `revalidationToken`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecuteUndoRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：待执行的栈顶撤销条目 ID（严格绑定当前仓库）
    pub entry_id: String,
    /// 必填：最近一次 `repo_preview_undo` 返回的重验令牌（格式 `undo-reval-<64位hex>`）
    pub revalidation_token: String,
    /// 是否经用户明确确认覆盖检出的外部二次修改（默认 `false`）
    #[serde(default)]
    pub allow_overwrite_external_changes: bool,
    /// 本次撤销写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 可选：写前乐观并发预期 Index 版本号
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_index_version: Option<u64>,
}

/// 执行仓库撤销操作响应 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecuteUndoResponse {
    /// 本次撤销写操作的唯一追踪标识
    pub operation_id: String,
    /// 已完成撤销并弹出的条目 ID
    pub undone_entry_id: String,
    /// 已撤销的操作类型
    pub action_kind: UndoActionKind,
    /// 已撤销操作的中文摘要
    pub summary: String,
    /// 本次执行是否按用户确认覆盖了外部二次修改
    pub overwrote_external_changes: bool,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 弹出当前条目后剩余的撤销栈深度
    pub remaining_undo_count: u32,
    /// 弹出后新的栈顶撤销条目摘要（栈空时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_undo_entry: Option<UndoEntrySummary>,
}
