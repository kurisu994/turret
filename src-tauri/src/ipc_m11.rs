//! M1.1（波次 11P）前后端冻结 IPC 契约数据结构、白名单校验与 Clone 进度解析辅助

use serde::{Deserialize, Serialize};

use crate::ipc::{
    sanitize_diagnostic, AppError, DiffBasis, DiffRequest, FileChangeStatus, RepoSnapshot,
};

/// JavaScript 安全整数最大正上界（`Number.MAX_SAFE_INTEGER = 2^53 - 1`）
pub const MAX_JS_SAFE_INT: u64 = 9_007_199_254_740_991;

/// 历史分页单次查询条数硬上限（防止单次请求拉取过量提交阻塞前端与 IPC）
pub const MAX_HISTORY_PAGE_LIMIT: u32 = 1_000;

/// 历史分页单次查询条数上限历史别名（统一指向 `MAX_HISTORY_PAGE_LIMIT`）
pub const MAX_COMMIT_HISTORY_LIMIT: u32 = MAX_HISTORY_PAGE_LIMIT;

/// 乐观并发 `expectedStateVersion` 最小合法下界
pub const MIN_EXPECTED_STATE_VERSION: u64 = 1;

/// 单仓身份配置严格白名单 Git 键集合（仅允许读写此三项，严禁扩散到其余 Git 配置）
pub const ALLOWED_REPO_IDENTITY_GIT_KEYS: [&str; 3] = ["user.name", "user.email", "commit.gpgSign"];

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

// ============================================================================
// 3. Init 与 Clone 进度和终态
// ============================================================================

/// 初始化本地新 Git 仓库请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitRepoRequest {
    pub target_path: String,
    pub default_branch: Option<String>,
    pub operation_id: String,
}

/// 初始化本地新 Git 仓库响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitRepoResponse {
    pub repo_id: String,
    pub worktree_path: String,
    pub git_dir_path: String,
    pub default_branch: String,
    pub snapshot: RepoSnapshot,
}

/// 克隆流程执行阶段枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ClonePhase {
    Preparing,
    Enumerating,
    Counting,
    Compressing,
    Receiving,
    Resolving,
    CheckingOut,
    Verifying,
    Delivering,
    CleaningUp,
}

/// 克隆失败或取消后的临时目录清理状态枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum CloneCleanupStatus {
    /// 尚未落盘临时目录或已成功交付，无需清理
    NotNeeded,
    /// 临时目录已确认完全清除
    Cleaned,
    /// 清理存在不确定性，保留临时路径供用户知悉与手动核查
    RetainedUncertain,
    /// 清理过程失败，保留临时路径供诊断
    CleanupFailed,
}

/// 克隆操作终态类别枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloneTerminalKind {
    Completed,
    Failed,
    Cancelled,
}

/// 克隆远端 Git 仓库请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneRepoRequest {
    pub remote_url: String,
    pub target_path: String,
    pub branch: Option<String>,
    pub auth_mode: SyncAuthMode,
    pub operation_id: String,
}

/// 克隆流式进度与互斥终态事件帧联合体（每条 `operationId` 流仅允许唯一终态且位于末尾）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CloneStreamFrame {
    /// 克隆阶段进度帧（未知总量时 `percent` 必须为 `None`，绝不伪造百分比）
    #[serde(rename_all = "camelCase")]
    Progress {
        operation_id: String,
        seq: u64,
        phase: ClonePhase,
        percent: Option<u8>,
        received: Option<u64>,
        total: Option<u64>,
        message: Option<String>,
    },
    /// 克隆成功交付终态帧
    #[serde(rename_all = "camelCase")]
    Completed {
        operation_id: String,
        seq: u64,
        repo_id: String,
        worktree_path: String,
        canonical_git_dir_path: String,
        state_version: u64,
    },
    /// 克隆失败终态帧（附带脱敏错误与临时目录清理状态）
    #[serde(rename_all = "camelCase")]
    Failed {
        operation_id: String,
        seq: u64,
        error: AppError,
        cleanup_status: CloneCleanupStatus,
        retained_temp_path: Option<String>,
    },
    /// 克隆取消终态帧（附带临时目录清理状态）
    #[serde(rename_all = "camelCase")]
    Cancelled {
        operation_id: String,
        seq: u64,
        cleanup_status: CloneCleanupStatus,
        retained_temp_path: Option<String>,
    },
}

/// 克隆命令最终响应摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneRepoResponse {
    pub operation_id: String,
    pub terminal_kind: CloneTerminalKind,
    pub repo_id: Option<String>,
    pub worktree_path: Option<String>,
    pub cleanup_status: CloneCleanupStatus,
    pub retained_temp_path: Option<String>,
}

/// 取消在途克隆任务请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneCancelRequest {
    pub operation_id: String,
}

/// 取消在途克隆任务响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneCancelResponse {
    pub operation_id: String,
    pub accepted: bool,
    pub already_terminal: bool,
    pub cleanup_status: CloneCleanupStatus,
    pub retained_temp_path: Option<String>,
}

// ============================================================================
// 4. 单仓身份（严格白名单：user.name / user.email / commit.gpgSign）
// ============================================================================

/// 单仓身份允许写入的严格白名单 Git 配置键枚举（与 `ALLOWED_REPO_IDENTITY_GIT_KEYS` 一一对应）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RepoIdentityGitConfigKey {
    #[serde(rename = "user.name")]
    UserName,
    #[serde(rename = "user.email")]
    UserEmail,
    #[serde(rename = "commit.gpgSign")]
    CommitGpgSign,
}

impl RepoIdentityGitConfigKey {
    /// 返回当前枚举项对应的严格白名单 Git 配置键名
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::UserName => "user.name",
            Self::UserEmail => "user.email",
            Self::CommitGpgSign => "commit.gpgSign",
        }
    }
}

/// 单仓身份字段局部变更补丁操作枚举（严格限定 `keep` / `set` / `clear`）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RepoIdentityPatchOp {
    #[serde(rename = "keep")]
    Keep,
    #[serde(rename = "set")]
    Set,
    #[serde(rename = "clear")]
    Clear,
}

impl RepoIdentityPatchOp {
    /// 返回补丁操作对应的线协议字符串
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Set => "set",
            Self::Clear => "clear",
        }
    }
}

/// 严格反序列化不含多余字段的空补丁对象（修补 serde 内部标签枚举单元变体默认忽略未知键的行为）
fn deserialize_strict_empty_patch_unit<'de, D>(deserializer: D) -> Result<(), D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EmptyPatchObject {}

    EmptyPatchObject::deserialize(deserializer).map(|_| ())
}

/// 单仓身份允许读写的字段枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RepoIdentityField {
    UserName,
    UserEmail,
    GpgSign,
}

impl RepoIdentityField {
    /// 返回当前身份字段对应的严格白名单 Git 配置键名
    pub const fn git_config_key(&self) -> &'static str {
        self.git_config_key_enum().as_str()
    }

    /// 返回当前身份字段对应的强类型白名单 Git 配置键枚举
    pub const fn git_config_key_enum(&self) -> RepoIdentityGitConfigKey {
        match self {
            Self::UserName => RepoIdentityGitConfigKey::UserName,
            Self::UserEmail => RepoIdentityGitConfigKey::UserEmail,
            Self::GpgSign => RepoIdentityGitConfigKey::CommitGpgSign,
        }
    }
}

/// 单仓 `commit.gpgSign` 三态配置枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum GpgSignSetting {
    Inherit,
    Enabled,
    Disabled,
}

/// 单仓身份生效值的配置来源枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum IdentityValueOrigin {
    Local,
    Global,
    System,
    Inherited,
    Unset,
}

/// 单仓字符串身份字段快照（同时返回 `--local` 覆盖值、实际生效值及来源）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentityStringField {
    pub local_value: Option<String>,
    pub effective_value: Option<String>,
    pub origin: IdentityValueOrigin,
}

/// 单仓 GPG 签名身份字段快照（三态本地覆盖与最终生效布尔值）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentityGpgSignField {
    pub local_setting: GpgSignSetting,
    pub effective_enabled: Option<bool>,
    pub origin: IdentityValueOrigin,
}

/// 查询指定仓库身份配置请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentityRequest {
    pub repo_id: String,
}

/// 单仓身份只读快照（携带 `configVersion` 与 `commonGitDirPath` 供写前防并发覆盖校验）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentitySnapshot {
    pub repo_id: String,
    pub git_dir_path: String,
    pub common_git_dir_path: String,
    pub shares_git_dir: bool,
    pub config_version: String,
    pub user_name: RepoIdentityStringField,
    pub user_email: RepoIdentityStringField,
    pub gpg_sign: RepoIdentityGpgSignField,
}

/// 字符串身份字段局部变更补丁（`keep` / `set` / `clear`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum StringFieldPatch {
    /// 保持现有 `--local` 配置不变
    #[serde(deserialize_with = "deserialize_strict_empty_patch_unit")]
    Keep,
    /// 设置新的 `--local` 值
    #[serde(rename_all = "camelCase")]
    Set { value: String },
    /// 清除 `--local` 覆盖以回退继承值
    #[serde(deserialize_with = "deserialize_strict_empty_patch_unit")]
    Clear,
}

impl StringFieldPatch {
    /// 返回当前补丁对应的强类型操作枚举
    pub const fn op(&self) -> RepoIdentityPatchOp {
        match self {
            Self::Keep => RepoIdentityPatchOp::Keep,
            Self::Set { .. } => RepoIdentityPatchOp::Set,
            Self::Clear => RepoIdentityPatchOp::Clear,
        }
    }
}

/// GPG 签名身份字段局部变更补丁（`keep` / `set` / `clear`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum GpgSignFieldPatch {
    /// 保持现有 `--local` 配置不变
    #[serde(deserialize_with = "deserialize_strict_empty_patch_unit")]
    Keep,
    /// 设置新的三态签名配置
    #[serde(rename_all = "camelCase")]
    Set { value: GpgSignSetting },
    /// 清除 `--local` 覆盖以回退继承值
    #[serde(deserialize_with = "deserialize_strict_empty_patch_unit")]
    Clear,
}

impl GpgSignFieldPatch {
    /// 返回当前补丁对应的强类型操作枚举
    pub const fn op(&self) -> RepoIdentityPatchOp {
        match self {
            Self::Keep => RepoIdentityPatchOp::Keep,
            Self::Set { .. } => RepoIdentityPatchOp::Set,
            Self::Clear => RepoIdentityPatchOp::Clear,
        }
    }
}

/// 更新指定仓库 `--local` 身份配置的请求（受 `expectedConfigVersion` 与 `expectedCommonGitDirPath` 保护）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepoIdentityUpdateRequest {
    pub repo_id: String,
    pub operation_id: String,
    pub expected_config_version: String,
    pub expected_common_git_dir_path: String,
    pub user_name: StringFieldPatch,
    pub user_email: StringFieldPatch,
    pub gpg_sign: GpgSignFieldPatch,
}

/// 单个身份字段写入结果明细
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentityFieldWriteResult {
    pub field: RepoIdentityField,
    pub git_config_key: RepoIdentityGitConfigKey,
    pub requested_op: RepoIdentityPatchOp,
    pub succeeded: bool,
    pub error: Option<AppError>,
}

/// 更新单仓身份配置响应（返回逐项写入明细与回读后的最新快照）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoIdentityUpdateResponse {
    pub repo_id: String,
    pub operation_id: String,
    pub all_succeeded: bool,
    pub results: Vec<RepoIdentityFieldWriteResult>,
    pub snapshot: RepoIdentitySnapshot,
}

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

// ============================================================================
// 7. 前台认证与远程同步参数
// ============================================================================

/// 远程网络操作认证模式枚举（区分前台允许系统凭据助手交互与后台静默非交互）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncAuthMode {
    ForegroundInteractive,
    NonInteractive,
}

/// Pull 整合策略枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PullStrategy {
    Merge,
    Rebase,
}

/// 执行远端 Fetch 请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchRequest {
    pub repo_id: String,
    pub remote_name: Option<String>,
    pub prune: bool,
    pub auth_mode: SyncAuthMode,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 执行远端 Pull 请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub repo_id: String,
    pub remote_name: Option<String>,
    pub branch_name: Option<String>,
    pub strategy: PullStrategy,
    pub auth_mode: SyncAuthMode,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 执行远端 Push 请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushRequest {
    pub repo_id: String,
    pub remote_name: Option<String>,
    pub branch_name: Option<String>,
    pub set_upstream: bool,
    pub publish: bool,
    pub auth_mode: SyncAuthMode,
    pub operation_id: String,
    pub expected_state_version: u64,
}

/// 远程同步（Fetch / Pull / Push）流式进度与认证等待事件帧联合体
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SyncStreamFrame {
    /// 同步阶段进度帧
    #[serde(rename_all = "camelCase")]
    Progress {
        operation_id: String,
        seq: u64,
        phase: String,
        percent: Option<u8>,
        message: Option<String>,
    },
    /// 等待系统凭据助手或 SSH 交互确认帧
    #[serde(rename_all = "camelCase")]
    AuthWaiting {
        operation_id: String,
        seq: u64,
        prompt_hint: Option<String>,
    },
    /// 同步成功终态帧
    #[serde(rename_all = "camelCase")]
    Completed {
        operation_id: String,
        seq: u64,
        state_version: u64,
    },
    /// 同步失败终态帧
    #[serde(rename_all = "camelCase")]
    Failed {
        operation_id: String,
        seq: u64,
        error: AppError,
    },
    /// 同步取消终态帧
    #[serde(rename_all = "camelCase")]
    Cancelled { operation_id: String, seq: u64 },
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// 远程同步（Fetch / Pull / Push）操作统一响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOperationResponse {
    pub operation_id: String,
    pub snapshot: RepoSnapshot,
    pub refs: RefTreeSnapshot,
    pub rejected_non_fast_forward: bool,
    pub has_conflicts: bool,
    pub diagnostic_output: String,
    /// 写入已成功但后续状态或引用刷新失败标记（为 false 时省略序列化，保持既有金样无损往返）
    #[serde(default, skip_serializing_if = "is_false")]
    pub refresh_failed: bool,
    /// 写后刷新失败时的脱敏诊断说明（无失败时为 None 且省略序列化）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

// ============================================================================
// 8. 校验辅助与 Clone 进度解析辅助函数
// ============================================================================

/// 校验无符号整数不超过 JavaScript 安全整数上界 `MAX_JS_SAFE_INT`
fn validate_js_safe_u64(field_name: &str, value: u64) -> Result<(), AppError> {
    if value > MAX_JS_SAFE_INT {
        return Err(AppError::invalid_input(format!(
            "{field_name}（{value}）超出 JS 安全整数上界 {MAX_JS_SAFE_INT}"
        )));
    }
    Ok(())
}

/// 校验有符号整数绝对值不超过 JavaScript 安全整数上界 `MAX_JS_SAFE_INT`
fn validate_js_safe_i64(field_name: &str, value: i64) -> Result<(), AppError> {
    if value.unsigned_abs() > MAX_JS_SAFE_INT {
        return Err(AppError::invalid_input(format!(
            "{field_name}（{value}）超出 JS 安全整数范围 ±{MAX_JS_SAFE_INT}"
        )));
    }
    Ok(())
}

/// 校验正整数位于 `1..=MAX_JS_SAFE_INT` 安全区间内
fn validate_positive_js_safe_u64(field_name: &str, value: u64) -> Result<(), AppError> {
    if value == 0 || value > MAX_JS_SAFE_INT {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 1..={MAX_JS_SAFE_INT} 安全整数区间内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验乐观并发版本号位于 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT` 安全区间内
fn validate_expected_state_version(field_name: &str, value: u64) -> Result<(), AppError> {
    if !(MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT).contains(&value) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 {MIN_EXPECTED_STATE_VERSION}..={MAX_JS_SAFE_INT} 安全整数区间内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验可选百分比仅允许 `None` 或 `Some(0..=100)`
fn validate_optional_percent(field_name: &str, percent: Option<u8>) -> Result<(), AppError> {
    if let Some(value) = percent {
        if value > 100 {
            return Err(AppError::invalid_input(format!(
                "{field_name} 仅允许 None 或 0..=100（收到 {value}）"
            )));
        }
    }
    Ok(())
}

/// 校验可选非空且无控制字符的字符串字段
fn validate_optional_non_empty_token(field_name: &str, raw: Option<&str>) -> Result<(), AppError> {
    if let Some(value) = raw {
        validate_required_token(field_name, value)?;
    }
    Ok(())
}

/// 校验结构化错误中的消息与可选版本号安全边界
fn validate_stream_frame_error(error: &AppError) -> Result<(), AppError> {
    if error.message.trim().is_empty() {
        return Err(AppError::invalid_input("终态帧 error.message 不能为空"));
    }
    if let Some(v) = error.latest_state_version {
        validate_js_safe_u64("error.latestStateVersion", v)?;
    }
    if let Some(v) = error.latest_index_version {
        validate_js_safe_u64("error.latestIndexVersion", v)?;
    }
    Ok(())
}

/// 校验必填标识符字符串非空且不含任何控制字符
fn validate_required_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(())
}

/// 校验可选 Git 引用或远端名称：指定时必须非空、无空白或控制字符且不得以 `'-'` 开头（防止 Git CLI 选项注入）
fn validate_optional_git_arg_name(field_name: &str, raw: Option<&str>) -> Result<(), AppError> {
    let Some(value) = raw else {
        return Ok(());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty when specified"
        )));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain whitespace or control characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not start with '-'"
        )));
    }
    Ok(())
}

/// 校验可选的完整提交 OID（仅允许 40 位 SHA-1 或 64 位 SHA-256 十六进制字符串，拒绝空白、控制字符与非法前缀）
pub fn validate_optional_commit_oid(field_name: &str, raw: Option<&str>) -> Result<(), AppError> {
    let Some(value) = raw else {
        return Ok(());
    };
    validate_optional_git_arg_name(field_name, Some(value))?;
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为 40 位或 64 位十六进制完整提交 OID（收到 '{value}'）"
        )));
    }
    Ok(())
}

/// 严格校验 Git 本地/来源分支短名（对齐 `git check-ref-format --branch` 词法规则）：
/// - 拒绝空值、空白、控制字符、以 `'-'` 开头（防选项注入）；
/// - 拒绝包含 `':'`（杜绝 `src:dst` refspec 写入语义）及 `refs/` 完整前缀（必须传纯分支短名）；
/// - 拒绝 Git 保留名 `HEAD` / `@` 及 `..`、`@{`、`//`、首尾 `/`、末尾 `.`、段首 `.`、`.lock` 结尾、`~ ^ ? * [ \` 等非法引用格式；
/// - `allow_leading_plus == false` 时额外拒绝 `'+'` 前缀（用于 Pull 来源分支名防强制 refspec 语法）。
pub fn validate_plain_branch_name(
    field_name: &str,
    raw: &str,
    allow_leading_plus: bool,
) -> Result<(), AppError> {
    validate_optional_git_arg_name(field_name, Some(raw))?;

    if raw.contains(':') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不允许包含 ':' refspec 映射语义（收到 '{raw}'）"
        )));
    }
    if !allow_leading_plus && raw.starts_with('+') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不允许以 '+' 强制更新前缀开头（收到 '{raw}'）"
        )));
    }
    if raw.starts_with("refs/") {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为单一分支短名，禁止传入完整 'refs/...' 引用路径（收到 '{raw}'）"
        )));
    }
    if raw == "HEAD" || raw == "@" {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不允许使用 Git 保留引用名 '{raw}'"
        )));
    }
    if raw.starts_with('/')
        || raw.ends_with('/')
        || raw.ends_with('.')
        || raw.contains("//")
        || raw.contains("..")
        || raw.contains("@{")
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含非法 Git 分支引用格式（收到 '{raw}'）"
        )));
    }
    if raw
        .chars()
        .any(|ch| matches!(ch, '~' | '^' | '?' | '*' | '[' | '\\' | '\x7f'))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含 Git 分支名禁止字符（收到 '{raw}'）"
        )));
    }
    for segment in raw.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.starts_with('.')
            || segment.ends_with(".lock")
        {
            return Err(AppError::invalid_input(format!(
                "{field_name} 包含非法 Git 分支路径段 '{segment}'（收到 '{raw}'）"
            )));
        }
    }
    Ok(())
}

/// 判定给定 Git 配置键名是否属于严格白名单（仅允许 `user.name`、`user.email`、`commit.gpgSign`）
pub fn is_allowed_repo_identity_git_key(key: &str) -> bool {
    ALLOWED_REPO_IDENTITY_GIT_KEYS.contains(&key)
}

/// 校验单仓身份更新请求的必填标识与字段补丁合法性（拒绝空值与 NUL/换行/控制字符）
pub fn validate_repo_identity_update_request(
    req: &RepoIdentityUpdateRequest,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_required_token("expectedConfigVersion", &req.expected_config_version)?;
    validate_required_token(
        "expectedCommonGitDirPath",
        &req.expected_common_git_dir_path,
    )?;

    for (field_name, patch) in [("userName", &req.user_name), ("userEmail", &req.user_email)] {
        if let StringFieldPatch::Set { value } = patch {
            if value.trim().is_empty() {
                return Err(AppError::invalid_input(format!(
                    "{field_name} patch set value must not be empty (use clear op to unset)"
                )));
            }
            if value.chars().any(char::is_control) {
                return Err(AppError::invalid_input(format!(
                    "{field_name} patch set value must not contain NUL, newline, or control characters"
                )));
            }
        }
    }

    Ok(())
}

/// 校验克隆请求参数（拒绝空路径/空远端/控制字符以及 `'-'` 开头选项注入）
pub fn validate_clone_request(req: &CloneRepoRequest) -> Result<(), AppError> {
    validate_required_token("remoteUrl", &req.remote_url)?;
    if req.remote_url.trim().starts_with('-') {
        return Err(AppError::invalid_input("remoteUrl must not start with '-'"));
    }
    validate_required_token("targetPath", &req.target_path)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_optional_git_arg_name("branch", req.branch.as_deref())?;
    Ok(())
}

/// 校验提交历史分页查询请求参数（含 `limit` 边界、可选 `refName` 与游标安全整数边界）
pub fn validate_history_request(req: &CommitHistoryRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("requestId", &req.request_id)?;
    if req.limit == 0 || req.limit > MAX_HISTORY_PAGE_LIMIT {
        return Err(AppError::invalid_input(format!(
            "历史分页 limit 必须位于 1..={MAX_HISTORY_PAGE_LIMIT}（收到 {}）",
            req.limit
        )));
    }
    validate_optional_git_arg_name("refName", req.ref_name.as_deref())?;
    if let Some(ref cursor) = req.cursor {
        validate_optional_git_arg_name("cursor.lastOid", Some(cursor.last_oid.as_str()))?;
        validate_js_safe_i64(
            "cursor.lastCommitterTimestampSec",
            cursor.last_committer_timestamp_sec,
        )?;
        validate_js_safe_u64("cursor.offset", cursor.offset)?;
    }
    Ok(())
}

/// 校验远程同步通用参数（`repoId`、`operationId` 与可选远端/分支名防选项注入）
pub fn validate_sync_request(
    repo_id: &str,
    operation_id: &str,
    remote_name: Option<&str>,
    branch_name: Option<&str>,
) -> Result<(), AppError> {
    validate_required_token("repoId", repo_id)?;
    validate_required_token("operationId", operation_id)?;
    validate_optional_git_arg_name("remoteName", remote_name)?;
    validate_optional_git_arg_name("branchName", branch_name)?;
    Ok(())
}

/// 校验 Fetch 请求参数（含 `expectedStateVersion` 安全边界）
pub fn validate_fetch_request(req: &FetchRequest) -> Result<(), AppError> {
    validate_sync_request(
        &req.repo_id,
        &req.operation_id,
        req.remote_name.as_deref(),
        None,
    )?;
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验 Pull 请求参数（含 `expectedStateVersion` 安全边界，并严格限制 `branchName` 为单一来源分支短名，拒绝 `:` 与 `+` 前缀）
pub fn validate_pull_request(req: &PullRequest) -> Result<(), AppError> {
    validate_sync_request(
        &req.repo_id,
        &req.operation_id,
        req.remote_name.as_deref(),
        req.branch_name.as_deref(),
    )?;
    if let Some(ref branch) = req.branch_name {
        validate_plain_branch_name("branchName", branch, false)?;
    }
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验 Push 请求参数（含 `expectedStateVersion` 安全边界、分支短名校验，并禁止前台 `publish=true` 使用 `NonInteractive` 模式）
pub fn validate_push_request(req: &PushRequest) -> Result<(), AppError> {
    validate_sync_request(
        &req.repo_id,
        &req.operation_id,
        req.remote_name.as_deref(),
        req.branch_name.as_deref(),
    )?;
    if let Some(ref branch) = req.branch_name {
        validate_plain_branch_name("branchName", branch, true)?;
    }
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    if req.publish && req.auth_mode == SyncAuthMode::NonInteractive {
        return Err(AppError::invalid_input(
            "发布分支（publish=true）必须使用前台交互认证模式，禁止传入 nonInteractive",
        ));
    }
    Ok(())
}

/// 校验检出目标引用请求参数（仅允许 `RefSelectionIntent::Checkout`，拒绝 `BrowseHistory`，并校验必填字段与版本边界）
pub fn validate_checkout_ref_request(req: &CheckoutRefRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_optional_git_arg_name("targetRef", Some(req.target_ref.as_str()))?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    if req.intent != RefSelectionIntent::Checkout {
        return Err(AppError::invalid_input(
            "检出写命令 intent 仅允许 Checkout，禁止传入只读浏览意图 BrowseHistory",
        ));
    }
    Ok(())
}

/// 校验 Commit Diff 请求参数（含 Parent 绑定与数值安全上界）：
/// - 当 `basis == DiffBasis::Commit` 时要求非空合法 `commit_oid`；
/// - `parent_oid: None` 表示根提交相对空树有效，若为 `Some(s)` 则要求非空合法；
/// - 校验 `state_version` 与 `index_version` 不超过 `MAX_JS_SAFE_INT`。
pub fn validate_commit_diff_request(req: &DiffRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("repoPath", &req.repo_path)?;
    validate_optional_non_empty_token("requestId", req.request_id.as_deref())?;
    validate_js_safe_u64("stateVersion", req.state_version)?;
    validate_js_safe_u64("indexVersion", req.index_version)?;

    if req.basis == DiffBasis::Commit {
        let Some(commit_oid) = req.commit_oid.as_deref() else {
            return Err(AppError::invalid_input(
                "Commit 基准 Diff 请求必须提供非空 commitOid",
            ));
        };
        validate_optional_git_arg_name("commitOid", Some(commit_oid))?;
        validate_optional_git_arg_name("parentOid", req.parent_oid.as_deref())?;
    } else {
        validate_optional_git_arg_name("commitOid", req.commit_oid.as_deref())?;
        validate_optional_git_arg_name("parentOid", req.parent_oid.as_deref())?;
    }
    Ok(())
}

/// 校验单个 Clone 流式帧的字段完整性、JS 安全整数边界与进度/总量/百分比不变量
pub fn validate_clone_stream_frame(frame: &CloneStreamFrame) -> Result<(), AppError> {
    match frame {
        CloneStreamFrame::Progress {
            operation_id,
            seq,
            phase: _,
            percent,
            received,
            total,
            message: _,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_optional_percent("percent", *percent)?;

            if let Some(r) = *received {
                validate_js_safe_u64("received", r)?;
            }
            match *total {
                Some(0) => {
                    return Err(AppError::invalid_input(
                        "Clone 进度帧 total 若指定则必须大于 0",
                    ));
                }
                Some(t) => {
                    validate_js_safe_u64("total", t)?;
                    if let Some(r) = *received {
                        if r > t {
                            return Err(AppError::invalid_input(format!(
                                "Clone 进度帧 received（{r}）不得大于 total（{t}）"
                            )));
                        }
                    }
                }
                None => {
                    if percent.is_some() {
                        return Err(AppError::invalid_input(
                            "Clone 进度帧在 total 为空（未知总量）时 percent 必须为 None，禁止伪造百分比",
                        ));
                    }
                }
            }
            Ok(())
        }
        CloneStreamFrame::Completed {
            operation_id,
            seq,
            repo_id,
            worktree_path,
            canonical_git_dir_path,
            state_version,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_required_token("repoId", repo_id)?;
            validate_required_token("worktreePath", worktree_path)?;
            validate_required_token("canonicalGitDirPath", canonical_git_dir_path)?;
            validate_expected_state_version("stateVersion", *state_version)?;
            Ok(())
        }
        CloneStreamFrame::Failed {
            operation_id,
            seq,
            error,
            cleanup_status: _,
            retained_temp_path,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_stream_frame_error(error)?;
            validate_optional_non_empty_token("retainedTempPath", retained_temp_path.as_deref())?;
            Ok(())
        }
        CloneStreamFrame::Cancelled {
            operation_id,
            seq,
            cleanup_status: _,
            retained_temp_path,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_optional_non_empty_token("retainedTempPath", retained_temp_path.as_deref())?;
            Ok(())
        }
    }
}

/// 校验单个 Sync 流式帧的字段完整性、JS 安全整数边界与百分比范围
pub fn validate_sync_stream_frame(frame: &SyncStreamFrame) -> Result<(), AppError> {
    match frame {
        SyncStreamFrame::Progress {
            operation_id,
            seq,
            phase,
            percent,
            message: _,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_required_token("phase", phase)?;
            validate_optional_percent("percent", *percent)?;
            Ok(())
        }
        SyncStreamFrame::AuthWaiting {
            operation_id,
            seq,
            prompt_hint,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_optional_non_empty_token("promptHint", prompt_hint.as_deref())?;
            Ok(())
        }
        SyncStreamFrame::Completed {
            operation_id,
            seq,
            state_version,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_expected_state_version("stateVersion", *state_version)?;
            Ok(())
        }
        SyncStreamFrame::Failed {
            operation_id,
            seq,
            error,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_stream_frame_error(error)?;
            Ok(())
        }
        SyncStreamFrame::Cancelled { operation_id, seq } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            Ok(())
        }
    }
}

/// 解析 `git clone --progress` stderr 单条进度行的结构化输出
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCloneProgress {
    pub phase: ClonePhase,
    pub percent: Option<u8>,
    pub received: Option<u64>,
    pub total: Option<u64>,
    pub message: Option<String>,
}

/// 生产级跨块分片 `git clone --progress` stderr 增量流式进度累积器
///
/// 同时支持任意字符边界切片（`push_chunk`）与任意 UTF-8 原始字节边界切片（`push_bytes`），
/// 正确重组跨块 `\r` 覆盖更新与 `\n` 换行帧，并在 `finish` 时刷新末尾残余缓冲。
#[derive(Debug, Clone, Default)]
pub struct CloneProgressStreamAccumulator {
    pending_bytes: Vec<u8>,
}

impl CloneProgressStreamAccumulator {
    /// 创建空的流式进度累积器
    pub fn new() -> Self {
        Self::default()
    }

    /// 喂入一段任意字符边界切分的 stderr 文本块，解析并输出全部已完成分段的进度条目
    pub fn push_chunk(&mut self, chunk: &str) -> Vec<ParsedCloneProgress> {
        self.push_bytes(chunk.as_bytes())
    }

    /// 喂入一段任意字节边界（含多字节 UTF-8 字符内部截断）的 stderr 字节块，
    /// 仅在遇到完整 `\r` 或 `\n` 分隔符后解码并解析已完成分段，未完成字节保留至后续分块重组
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<ParsedCloneProgress> {
        if bytes.is_empty() {
            return Vec::new();
        }
        self.pending_bytes.extend_from_slice(bytes);

        // UTF-8 多字节序列永远不会包含 ASCII 0x0D('\r') 或 0x0A('\n')，可直接按字节安全定界
        let Some(last_sep_idx) = self
            .pending_bytes
            .iter()
            .rposition(|&b| b == b'\r' || b == b'\n')
        else {
            return Vec::new();
        };

        let ready_bytes: Vec<u8> = self.pending_bytes.drain(..=last_sep_idx).collect();
        let ready_text = String::from_utf8_lossy(&ready_bytes);
        parse_git_clone_progress_chunk(&ready_text)
    }

    /// 刷新流末尾残余缓冲并解析最后一段进度文本（重复调用幂等返回空列表）
    pub fn finish(&mut self) -> Vec<ParsedCloneProgress> {
        if self.pending_bytes.is_empty() {
            return Vec::new();
        }
        let tail_bytes = std::mem::take(&mut self.pending_bytes);
        let tail_text = String::from_utf8_lossy(&tail_bytes);
        parse_git_clone_progress_chunk(&tail_text)
    }
}

/// 剥离终端行内 ANSI CSI 控制序列（如 `\x1b[K` 清除行尾），避免干扰进度前缀匹配
fn strip_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for next_ch in chars.by_ref() {
                if ('@'..='~').contains(&next_ch) {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

/// 大小写不敏感匹配行首前缀并返回剩余子串
fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() || !input.is_char_boundary(prefix.len()) {
        return None;
    }
    let (head, tail) = input.split_at(prefix.len());
    if head.eq_ignore_ascii_case(prefix) {
        Some(tail)
    } else {
        None
    }
}

/// 严格解析纯无符号十进制整数并要求不超过 JS 安全整数上界 `MAX_JS_SAFE_INT`
fn parse_strict_js_safe_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|&v| v <= MAX_JS_SAFE_INT)
}

/// 严格解析 `(received/total)` 之前的 `<0..=100>%` 百分比字段：
/// - 必须为完整无符号十进制整数（检查数字前界，拒绝 `-1%`、`+10%`、`12.5%`、`abc50%`、`101%` 等）；
/// - 无 `%` 且前面为空白时返回 `Ok(None)`；含非法前缀或越界百分比时返回 `Err(())`。
fn parse_strict_percent_before_paren(before_paren: &str) -> Result<Option<u8>, ()> {
    let Some(pct_idx) = before_paren.find('%') else {
        if before_paren.trim().is_empty() {
            return Ok(None);
        }
        return Err(());
    };

    // `%` 之后到 `(` 之间只允许空白，拒绝多 `%` 或夹杂尾缀
    if !before_paren[pct_idx + 1..].trim().is_empty() {
        return Err(());
    }

    // 校验数字前界：去除前后空白后整体必须全为 ASCII 数字，杜绝 `-1%`、`+1%`、`12.5%`、`foo50%`
    let token = before_paren[..pct_idx].trim();
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }

    let val = token.parse::<u8>().map_err(|_| ())?;
    if val > 100 {
        return Err(());
    }
    Ok(Some(val))
}

/// 从 `git clone --progress` 的阶段内容区严格提取 `(percent, received, total)`：
/// - 若包含 `(received/total)`：严格要求 `total > 0`、`received <= total`、均不超过 `MAX_JS_SAFE_INT`，
///   且前置百分比必须满足 `0..=100` 无符号完整整数约束；违背任一规则返回 `None` 拒绝整行；
/// - 若无 `(received/total)`：禁止出现 `%`（未知总量绝不伪造百分比），支持未知总量无符号安全计数或纯状态文本（如 `done.`）。
fn parse_clone_progress_metrics(rest: &str) -> Option<(Option<u8>, Option<u64>, Option<u64>)> {
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return Some((None, None, None));
    }

    // 1. 若存在括号对，优先严格校验 `(received/total)` 计数对与前置百分比
    if let Some(open_idx) = trimmed.find('(') {
        let rel_close = trimmed[open_idx + 1..].find(')')?;
        let inside = &trimmed[open_idx + 1..open_idx + 1 + rel_close];
        if let Some((raw_r, raw_t)) = inside.split_once('/') {
            let r = parse_strict_js_safe_u64(raw_r.trim())?;
            let t = parse_strict_js_safe_u64(raw_t.trim())?;
            if t == 0 || r > t {
                return None;
            }
            let percent = parse_strict_percent_before_paren(&trimmed[..open_idx]).ok()?;
            return Some((percent, Some(r), Some(t)));
        }
        // 非 `(r/t)` 括号但前置含 `%` 时视为未知总量伪造百分比，直接拒绝
        if trimmed[..open_idx].contains('%') {
            return None;
        }
    }

    // 2. 无 `(received/total)` 时绝不允许出现 `%`（拒绝未知总量伪造百分比与非法负百分比）
    if trimmed.contains('%') {
        return None;
    }

    // 3. 拒绝以 `+` / `-` 开头的带符号数值行
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return None;
    }

    // 4. 检查前缀起始处是否为未知总量的合法无符号安全整数计数
    let digit_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    if digit_end > 0 {
        let after_digits = &trimmed[digit_end..];
        let valid_boundary = after_digits.is_empty()
            || after_digits
                .starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | ';'));
        if !valid_boundary {
            return None;
        }
        let count = parse_strict_js_safe_u64(&trimmed[..digit_end])?;
        return Some((None, Some(count), None));
    }

    Some((None, None, None))
}

/// 解析由 `\r` / `\n` 分隔的 `git clone --progress` stderr 文本块为结构化阶段进度列表
///
/// 支持 `Cloning into`、`Enumerating objects`、`Counting objects`、`Compressing objects`、
/// `Receiving objects`、`Resolving deltas`、`Checking out files`、`Updating files` 与
/// `Checking connectivity`；遇到无百分比的未知总量行时绝不伪造百分比（返回 `percent: None`）；
/// 遇到非法百分比前缀（如 `-1% (1/100)`）、`total == 0`（如 `100% (0/0)`）、`received > total`
/// 或越界整数时严格拒绝并丢弃该畸形行。
pub fn parse_git_clone_progress_chunk(chunk: &str) -> Vec<ParsedCloneProgress> {
    let mut parsed = Vec::new();

    for raw_segment in chunk.split(['\r', '\n']) {
        let cleaned = strip_ansi_csi(raw_segment);
        let line = cleaned.trim();
        if line.is_empty() {
            continue;
        }

        // 剥离可选 `remote:` 前缀
        let body = strip_ascii_prefix_ignore_case(line, "remote:")
            .map(str::trim_start)
            .unwrap_or(line);
        if body.is_empty() {
            continue;
        }

        let sanitized_msg = Some(sanitize_diagnostic(line));

        if strip_ascii_prefix_ignore_case(body, "cloning into ").is_some() {
            parsed.push(ParsedCloneProgress {
                phase: ClonePhase::Preparing,
                percent: None,
                received: None,
                total: None,
                message: sanitized_msg,
            });
            continue;
        }

        let phase_and_rest = [
            ("enumerating objects:", ClonePhase::Enumerating),
            ("counting objects:", ClonePhase::Counting),
            ("compressing objects:", ClonePhase::Compressing),
            ("receiving objects:", ClonePhase::Receiving),
            ("resolving deltas:", ClonePhase::Resolving),
            ("checking out files:", ClonePhase::CheckingOut),
            ("updating files:", ClonePhase::CheckingOut),
            ("checking connectivity:", ClonePhase::Verifying),
        ]
        .into_iter()
        .find_map(|(prefix, phase)| {
            strip_ascii_prefix_ignore_case(body, prefix).map(|rest| (phase, rest))
        });

        if let Some((phase, rest)) = phase_and_rest {
            if let Some((percent, received, total)) = parse_clone_progress_metrics(rest) {
                parsed.push(ParsedCloneProgress {
                    phase,
                    percent,
                    received,
                    total,
                    message: sanitized_msg,
                });
            }
        }
    }

    parsed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AppErrorCode;

    #[test]
    fn tagged_enums_serialize_struct_variant_fields_as_camel_case() {
        let mutation = BookmarkMutationRequest::UpdateBookmark {
            bookmark_id: "bm-1".to_string(),
            name: "Turret".to_string(),
            folder_id: Some("folder-1".to_string()),
        };
        let mutation_json =
            serde_json::to_value(&mutation).expect("serialize BookmarkMutationRequest");
        assert_eq!(mutation_json["kind"], serde_json::json!("updateBookmark"));
        assert_eq!(mutation_json["bookmarkId"], serde_json::json!("bm-1"));
        assert_eq!(mutation_json["folderId"], serde_json::json!("folder-1"));
        assert!(mutation_json.get("bookmark_id").is_none());

        let clone_frame = CloneStreamFrame::Completed {
            operation_id: "op-clone-1".to_string(),
            seq: 3,
            repo_id: "repo-1".to_string(),
            worktree_path: "/tmp/repo".to_string(),
            canonical_git_dir_path: "/tmp/repo/.git".to_string(),
            state_version: 1,
        };
        let clone_json = serde_json::to_value(&clone_frame).expect("serialize CloneStreamFrame");
        assert_eq!(clone_json["kind"], serde_json::json!("completed"));
        assert_eq!(clone_json["operationId"], serde_json::json!("op-clone-1"));
        assert_eq!(
            clone_json["canonicalGitDirPath"],
            serde_json::json!("/tmp/repo/.git")
        );
        assert_eq!(clone_json["stateVersion"], serde_json::json!(1));
        assert!(clone_json.get("operation_id").is_none());

        let sync_frame = SyncStreamFrame::AuthWaiting {
            operation_id: "op-sync-1".to_string(),
            seq: 2,
            prompt_hint: Some("Touch SSH security key".to_string()),
        };
        let sync_json = serde_json::to_value(&sync_frame).expect("serialize SyncStreamFrame");
        assert_eq!(sync_json["kind"], serde_json::json!("authWaiting"));
        assert_eq!(sync_json["operationId"], serde_json::json!("op-sync-1"));
        assert_eq!(
            sync_json["promptHint"],
            serde_json::json!("Touch SSH security key")
        );
        assert!(sync_json.get("prompt_hint").is_none());

        let str_patch = StringFieldPatch::Set {
            value: "Alice".to_string(),
        };
        assert_eq!(
            serde_json::to_value(&str_patch).expect("serialize StringFieldPatch"),
            serde_json::json!({ "op": "set", "value": "Alice" })
        );

        let gpg_patch = GpgSignFieldPatch::Set {
            value: GpgSignSetting::Enabled,
        };
        assert_eq!(
            serde_json::to_value(&gpg_patch).expect("serialize GpgSignFieldPatch"),
            serde_json::json!({ "op": "set", "value": "Enabled" })
        );
    }

    #[test]
    fn repo_identity_allowlist_and_validation_enforce_strict_three_key_boundary() {
        assert_eq!(
            ALLOWED_REPO_IDENTITY_GIT_KEYS,
            ["user.name", "user.email", "commit.gpgSign"]
        );
        assert_eq!(RepoIdentityField::UserName.git_config_key(), "user.name");
        assert_eq!(RepoIdentityField::UserEmail.git_config_key(), "user.email");
        assert_eq!(
            RepoIdentityField::GpgSign.git_config_key(),
            "commit.gpgSign"
        );

        assert!(is_allowed_repo_identity_git_key("user.name"));
        assert!(is_allowed_repo_identity_git_key("user.email"));
        assert!(is_allowed_repo_identity_git_key("commit.gpgSign"));
        assert!(!is_allowed_repo_identity_git_key("user.signingKey"));
        assert!(!is_allowed_repo_identity_git_key("core.editor"));
        assert!(!is_allowed_repo_identity_git_key("commit.gpgsign"));

        let valid = RepoIdentityUpdateRequest {
            repo_id: "repo-1".to_string(),
            operation_id: "op-id-1".to_string(),
            expected_config_version: "cfg-v1".to_string(),
            expected_common_git_dir_path: "/tmp/repo/.git".to_string(),
            user_name: StringFieldPatch::Set {
                value: "Alice Dev".to_string(),
            },
            user_email: StringFieldPatch::Clear,
            gpg_sign: GpgSignFieldPatch::Set {
                value: GpgSignSetting::Disabled,
            },
        };
        validate_repo_identity_update_request(&valid).expect("valid identity update must pass");

        let mut bad_newline = valid.clone();
        bad_newline.user_name = StringFieldPatch::Set {
            value: "Alice\nBob".to_string(),
        };
        assert_eq!(
            validate_repo_identity_update_request(&bad_newline)
                .expect_err("newline in userName must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        let mut bad_empty = valid;
        bad_empty.user_email = StringFieldPatch::Set {
            value: "   ".to_string(),
        };
        assert_eq!(
            validate_repo_identity_update_request(&bad_empty)
                .expect_err("blank set value must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    #[test]
    fn clone_history_and_sync_validators_reject_invalid_inputs_and_option_injection() {
        let valid_clone = CloneRepoRequest {
            remote_url: "https://example.com/org/repo.git".to_string(),
            target_path: "/tmp/clone-dest".to_string(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-clone-1".to_string(),
        };
        validate_clone_request(&valid_clone).expect("valid clone request must pass");

        let mut bad_clone_url = valid_clone.clone();
        bad_clone_url.remote_url = "--upload-pack=evil".to_string();
        assert_eq!(
            validate_clone_request(&bad_clone_url)
                .expect_err("leading dash remoteUrl must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );

        let valid_history = CommitHistoryRequest {
            repo_id: "repo-1".to_string(),
            ref_name: Some("refs/heads/main".to_string()),
            cursor: Some(CommitHistoryCursor {
                last_oid: "0123456789abcdef0123456789abcdef01234567".to_string(),
                last_committer_timestamp_sec: 1_700_000_000,
                offset: 50,
            }),
            limit: 50,
            request_id: "req-hist-1".to_string(),
        };
        validate_history_request(&valid_history).expect("valid history request must pass");

        let mut zero_limit = valid_history;
        zero_limit.limit = 0;
        assert_eq!(
            validate_history_request(&zero_limit)
                .expect_err("limit=0 must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );

        let valid_fetch = FetchRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            prune: true,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-fetch-1".to_string(),
            expected_state_version: 2,
        };
        validate_fetch_request(&valid_fetch).expect("valid fetch request must pass");

        let valid_pull = PullRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some("main".to_string()),
            strategy: PullStrategy::Rebase,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-pull-1".to_string(),
            expected_state_version: 2,
        };
        validate_pull_request(&valid_pull).expect("valid pull request must pass");

        let valid_push = PushRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some("main".to_string()),
            set_upstream: true,
            publish: false,
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: "op-push-1".to_string(),
            expected_state_version: 2,
        };
        validate_push_request(&valid_push).expect("valid push request must pass");

        assert_eq!(
            validate_sync_request("repo-1", "op-1", Some("--all"), None)
                .expect_err("leading dash remoteName must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    #[test]
    fn parse_git_clone_progress_chunk_handles_phases_cr_updates_and_never_fakes_unknown_percent() {
        let stderr_chunk = concat!(
            "Cloning into '/tmp/turret-demo'...\n",
            "remote: Enumerating objects: 42, done.\n",
            "remote: Counting objects:  50% (21/42)\r",
            "remote: Counting objects: 100% (42/42), done.\n",
            "remote: Compressing objects:  75% (15/20)\r",
            "Receiving objects: 12, 128.00 KiB | 64.00 KiB/s\r",
            "Receiving objects:  64% (64/100), 1.25 MiB | 2.50 MiB/s\r",
            "Resolving deltas: 100% (20/20), done.\n",
            "Checking out files:  30% (3/10)\r",
            "Updating files: 100% (10/10), done.\n",
        );

        let frames = parse_git_clone_progress_chunk(stderr_chunk);
        assert_eq!(frames.len(), 10);

        assert_eq!(frames[0].phase, ClonePhase::Preparing);
        assert_eq!(frames[0].percent, None);
        assert_eq!(frames[0].received, None);
        assert_eq!(frames[0].total, None);

        assert_eq!(frames[1].phase, ClonePhase::Enumerating);
        assert_eq!(frames[1].percent, None);
        assert_eq!(frames[1].received, Some(42));
        assert_eq!(frames[1].total, None);

        assert_eq!(frames[2].phase, ClonePhase::Counting);
        assert_eq!(frames[2].percent, Some(50));
        assert_eq!(frames[2].received, Some(21));
        assert_eq!(frames[2].total, Some(42));

        assert_eq!(frames[4].phase, ClonePhase::Compressing);
        assert_eq!(frames[4].percent, Some(75));
        assert_eq!(frames[4].received, Some(15));
        assert_eq!(frames[4].total, Some(20));

        // 未知总量行绝不伪造百分比
        assert_eq!(frames[5].phase, ClonePhase::Receiving);
        assert_eq!(frames[5].percent, None);
        assert_eq!(frames[5].received, Some(12));
        assert_eq!(frames[5].total, None);

        assert_eq!(frames[6].phase, ClonePhase::Receiving);
        assert_eq!(frames[6].percent, Some(64));
        assert_eq!(frames[6].received, Some(64));
        assert_eq!(frames[6].total, Some(100));

        assert_eq!(frames[7].phase, ClonePhase::Resolving);
        assert_eq!(frames[7].percent, Some(100));
        assert_eq!(frames[7].received, Some(20));
        assert_eq!(frames[7].total, Some(20));

        assert_eq!(frames[8].phase, ClonePhase::CheckingOut);
        assert_eq!(frames[8].percent, Some(30));
        assert_eq!(frames[8].received, Some(3));
        assert_eq!(frames[8].total, Some(10));

        assert_eq!(frames[9].phase, ClonePhase::CheckingOut);
        assert_eq!(frames[9].percent, Some(100));
        assert_eq!(frames[9].received, Some(10));
        assert_eq!(frames[9].total, Some(10));
    }

    #[test]
    fn repo_identity_strict_allowlist_denies_unknown_fields_and_locks_enums() {
        // 顶层含未知字段（如 userSigningKey）必须反序列化失败
        let with_unknown_top = serde_json::json!({
            "repoId": "repo-1",
            "operationId": "op-1",
            "expectedConfigVersion": "cfg-1",
            "expectedCommonGitDirPath": "/tmp/repo/.git",
            "userName": { "op": "keep" },
            "userEmail": { "op": "keep" },
            "gpgSign": { "op": "keep" },
            "userSigningKey": "DEADBEEF"
        });
        assert!(
            serde_json::from_value::<RepoIdentityUpdateRequest>(with_unknown_top).is_err(),
            "RepoIdentityUpdateRequest must deny unknown field userSigningKey"
        );

        // Set / Keep / Clear 补丁含多余未知键必须全部拒绝
        let set_extra = serde_json::json!({ "op": "set", "value": "Alice", "extra": true });
        assert!(serde_json::from_value::<StringFieldPatch>(set_extra).is_err());

        let keep_extra = serde_json::json!({ "op": "keep", "value": "unexpected" });
        assert!(serde_json::from_value::<StringFieldPatch>(keep_extra).is_err());

        let clear_extra = serde_json::json!({ "op": "clear", "extra": 1 });
        assert!(serde_json::from_value::<GpgSignFieldPatch>(clear_extra).is_err());

        // 合法 Keep / Set / Clear 补丁正常反序列化
        assert_eq!(
            serde_json::from_value::<StringFieldPatch>(serde_json::json!({ "op": "keep" }))
                .expect("valid keep patch"),
            StringFieldPatch::Keep
        );
        assert_eq!(
            serde_json::from_value::<GpgSignFieldPatch>(serde_json::json!({ "op": "clear" }))
                .expect("valid clear patch"),
            GpgSignFieldPatch::Clear
        );

        // RepoIdentityFieldWriteResult 强类型白名单枚举校验
        let valid_result = RepoIdentityFieldWriteResult {
            field: RepoIdentityField::GpgSign,
            git_config_key: RepoIdentityGitConfigKey::CommitGpgSign,
            requested_op: RepoIdentityPatchOp::Clear,
            succeeded: true,
            error: None,
        };
        let encoded = serde_json::to_value(&valid_result).expect("serialize write result");
        assert_eq!(encoded["gitConfigKey"], serde_json::json!("commit.gpgSign"));
        assert_eq!(encoded["requestedOp"], serde_json::json!("clear"));
        let decoded: RepoIdentityFieldWriteResult =
            serde_json::from_value(encoded).expect("deserialize write result");
        assert_eq!(decoded, valid_result);

        let illegal_key = serde_json::json!({
            "field": "gpgSign",
            "gitConfigKey": "user.signingKey",
            "requestedOp": "set",
            "succeeded": true,
            "error": null
        });
        assert!(serde_json::from_value::<RepoIdentityFieldWriteResult>(illegal_key).is_err());

        let illegal_op = serde_json::json!({
            "field": "userName",
            "gitConfigKey": "user.name",
            "requestedOp": "delete",
            "succeeded": true,
            "error": null
        });
        assert!(serde_json::from_value::<RepoIdentityFieldWriteResult>(illegal_op).is_err());
    }

    #[test]
    fn validators_enforce_publish_auth_checkout_intent_commit_diff_and_integer_bounds() {
        // P1-08: publish=true + NonInteractive 被拒；ForegroundInteractive 放行
        let publish_noninteractive = PushRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some("feat/m11".to_string()),
            set_upstream: true,
            publish: true,
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: "op-push-bad".to_string(),
            expected_state_version: 1,
        };
        assert_eq!(
            validate_push_request(&publish_noninteractive)
                .expect_err("publish + nonInteractive must fail")
                .code,
            AppErrorCode::InvalidInput
        );
        let mut publish_interactive = publish_noninteractive;
        publish_interactive.auth_mode = SyncAuthMode::ForegroundInteractive;
        validate_push_request(&publish_interactive).expect("publish + foreground must pass");

        // P2-10: CheckoutRefRequest 拒绝 BrowseHistory，放行 Checkout，校验 expectedStateVersion
        let checkout_browse = CheckoutRefRequest {
            repo_id: "repo-1".to_string(),
            target_ref: "refs/heads/main".to_string(),
            intent: RefSelectionIntent::BrowseHistory,
            operation_id: "op-co-bad".to_string(),
            expected_state_version: 1,
        };
        assert_eq!(
            validate_checkout_ref_request(&checkout_browse)
                .expect_err("BrowseHistory must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
        let mut checkout_ok = checkout_browse;
        checkout_ok.intent = RefSelectionIntent::Checkout;
        validate_checkout_ref_request(&checkout_ok).expect("Checkout intent must pass");
        checkout_ok.expected_state_version = MAX_JS_SAFE_INT + 1;
        assert_eq!(
            validate_checkout_ref_request(&checkout_ok)
                .expect_err("expectedStateVersion > MAX_JS_SAFE_INT must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        // P1-06: validate_commit_diff_request Parent 绑定与根提交空树语义
        let commit_diff_p1 = DiffRequest {
            repo_id: "repo-1".to_string(),
            repo_path: "src/lib/ipc.ts".to_string(),
            basis: DiffBasis::Commit,
            ignore_whitespace: false,
            state_version: 11,
            index_version: 4,
            request_id: Some("diff-p1".to_string()),
            hunk_index: Some(0),
            chunk_index: Some(0),
            commit_oid: Some("cccccccccccccccccccccccccccccccccccccccc".to_string()),
            parent_oid: Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string()),
        };
        validate_commit_diff_request(&commit_diff_p1).expect("commit diff vs parent 1 must pass");

        let mut commit_diff_root = commit_diff_p1.clone();
        commit_diff_root.parent_oid = None;
        validate_commit_diff_request(&commit_diff_root)
            .expect("root commit diff with parent_oid=None must pass");

        let mut missing_commit_oid = commit_diff_p1.clone();
        missing_commit_oid.commit_oid = None;
        assert_eq!(
            validate_commit_diff_request(&missing_commit_oid)
                .expect_err("Commit basis without commitOid must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        let mut blank_parent_oid = commit_diff_p1.clone();
        blank_parent_oid.parent_oid = Some("   ".to_string());
        assert_eq!(
            validate_commit_diff_request(&blank_parent_oid)
                .expect_err("blank parentOid must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        let mut overflow_diff = commit_diff_p1;
        overflow_diff.state_version = MAX_JS_SAFE_INT + 1;
        assert_eq!(
            validate_commit_diff_request(&overflow_diff)
                .expect_err("stateVersion > MAX_JS_SAFE_INT must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        // P1-09: limit > MAX_HISTORY_PAGE_LIMIT 与流式帧边界校验
        let over_limit = CommitHistoryRequest {
            repo_id: "repo-1".to_string(),
            ref_name: None,
            cursor: None,
            limit: MAX_HISTORY_PAGE_LIMIT + 1,
            request_id: "hist-over".to_string(),
        };
        assert_eq!(
            validate_history_request(&over_limit)
                .expect_err("limit > 1000 must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        let bad_clone_frames = [
            // percent > 100
            CloneStreamFrame::Progress {
                operation_id: "op-1".to_string(),
                seq: 1,
                phase: ClonePhase::Receiving,
                percent: Some(101),
                received: Some(50),
                total: Some(100),
                message: None,
            },
            // total == 0
            CloneStreamFrame::Progress {
                operation_id: "op-1".to_string(),
                seq: 1,
                phase: ClonePhase::Receiving,
                percent: Some(100),
                received: Some(0),
                total: Some(0),
                message: None,
            },
            // received > total
            CloneStreamFrame::Progress {
                operation_id: "op-1".to_string(),
                seq: 1,
                phase: ClonePhase::Receiving,
                percent: Some(100),
                received: Some(101),
                total: Some(100),
                message: None,
            },
            // total == None 但 percent == Some(_)
            CloneStreamFrame::Progress {
                operation_id: "op-1".to_string(),
                seq: 1,
                phase: ClonePhase::Receiving,
                percent: Some(10),
                received: Some(10),
                total: None,
                message: None,
            },
            // seq 超出 JS 安全上界
            CloneStreamFrame::Cancelled {
                operation_id: "op-1".to_string(),
                seq: MAX_JS_SAFE_INT + 1,
                cleanup_status: CloneCleanupStatus::Cleaned,
                retained_temp_path: None,
            },
        ];
        for frame in &bad_clone_frames {
            assert_eq!(
                validate_clone_stream_frame(frame)
                    .expect_err("invalid clone frame must be rejected")
                    .code,
                AppErrorCode::InvalidInput
            );
        }

        let bad_sync_percent = SyncStreamFrame::Progress {
            operation_id: "op-sync".to_string(),
            seq: 1,
            phase: "Fetching".to_string(),
            percent: Some(101),
            message: None,
        };
        assert_eq!(
            validate_sync_stream_frame(&bad_sync_percent)
                .expect_err("sync percent=101 must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    #[test]
    fn clone_progress_accumulator_and_strict_parser_reject_malformed_metrics_and_reassemble_utf8() {
        // 严格拒绝带负号/非法前缀、total==0、received>total 与越界整数
        for malformed in [
            "Receiving objects: -1% (1/100)",
            "Receiving objects: +50% (50/100)",
            "Receiving objects: abc50% (50/100)",
            "Receiving objects: 12.5% (12/100)",
            "Receiving objects: 101% (100/100)",
            "Receiving objects: 100% (0/0)",
            "Receiving objects: 0% (0/0)",
            "Receiving objects: 50% (101/100)",
            "Receiving objects: 50% (9007199254740992/9007199254740992)",
            "Receiving objects: 9007199254740992, done.",
            "Receiving objects: -5, done.",
            "Receiving objects: 50%",
        ] {
            assert!(
                parse_git_clone_progress_chunk(malformed).is_empty(),
                "malformed clone progress line must be rejected: {malformed:?}"
            );
        }

        // 生产流式累积器：跨 UTF-8 多字节字符切分 + `\r` 覆盖 + 末尾 finish 刷新
        let raw_stream = concat!(
            "Cloning into '/tmp/中文仓库'...\n",
            "remote: Counting objects:  50% (5/10)\r",
            "Receiving objects:  64% (64/100), 1.25 MiB | 2.50 MiB/s\r",
            "Updating files: 100% (10/10), done."
        );
        let bytes = raw_stream.as_bytes();
        let mut acc = CloneProgressStreamAccumulator::new();
        let mut collected = Vec::new();
        // 按 3 字节步长硬切片，刻意切断中文多字节 UTF-8 字符与数字边界
        for chunk in bytes.chunks(3) {
            collected.extend(acc.push_bytes(chunk));
        }
        collected.extend(acc.finish());
        assert!(acc.finish().is_empty());

        assert_eq!(collected.len(), 4);
        assert_eq!(collected[0].phase, ClonePhase::Preparing);
        assert!(collected[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("中文仓库"));
        assert_eq!(collected[1].phase, ClonePhase::Counting);
        assert_eq!(collected[1].percent, Some(50));
        assert_eq!(collected[2].phase, ClonePhase::Receiving);
        assert_eq!(collected[2].percent, Some(64));
        assert_eq!(collected[2].received, Some(64));
        assert_eq!(collected[2].total, Some(100));
        assert_eq!(collected[3].phase, ClonePhase::CheckingOut);
        assert_eq!(collected[3].percent, Some(100));
    }

    #[test]
    fn pull_and_push_validators_enforce_refspec_and_plain_branch_boundaries() {
        // R1-P1-06：Pull 拒绝任何带 ':' 的写入映射、'+' 强制前缀、refs/ 完整路径及非法引用格式
        let invalid_pull_branches = [
            "main:refs/heads/other",
            "main:other",
            ":other",
            "+main",
            "+main:refs/heads/main",
            "refs/heads/main",
            "HEAD",
            "@",
            "feat..bar",
            "feat@{0}",
            "feat//bar",
            "/main",
            "main/",
            "main.",
            ".hidden",
            "feat/.hidden",
            "main.lock",
            "feat~1",
            "feat^2",
            "feat*wild",
            "feat?mark",
            "feat[0]",
            "feat\\slash",
        ];
        for bad in invalid_pull_branches {
            let req = PullRequest {
                repo_id: "repo-1".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some(bad.to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-pull-bad-ref".to_string(),
                expected_state_version: 1,
            };
            assert_eq!(
                validate_pull_request(&req)
                    .expect_err(&format!("pull branch '{bad}' must be rejected"))
                    .code,
                AppErrorCode::InvalidInput
            );
        }

        for good in ["main", "feat/sync-r2", "release-1.2.3", "hotfix/v2.0"] {
            let req = PullRequest {
                repo_id: "repo-1".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some(good.to_string()),
                strategy: PullStrategy::Rebase,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-pull-good-ref".to_string(),
                expected_state_version: 1,
            };
            validate_pull_request(&req)
                .unwrap_or_else(|err| panic!("valid pull branch '{good}' should pass: {err:?}"));
        }

        // R1-P0-01：Push 拒绝 ':' refspec、refs/ 完整路径与非法引用格式，允许合法本地分支短名（含 '+main'）
        for bad in [
            "main:refs/heads/other",
            "+main:main",
            ":main",
            "refs/heads/main",
            "HEAD",
            "@",
            "feat..bar",
            "main.lock",
        ] {
            let req = PushRequest {
                repo_id: "repo-1".to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some(bad.to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-push-bad-ref".to_string(),
                expected_state_version: 1,
            };
            assert_eq!(
                validate_push_request(&req)
                    .expect_err(&format!("push branch '{bad}' must be rejected"))
                    .code,
                AppErrorCode::InvalidInput
            );
        }

        let plus_branch_push = PushRequest {
            repo_id: "repo-1".to_string(),
            remote_name: Some("origin".to_string()),
            branch_name: Some("+main".to_string()),
            set_upstream: false,
            publish: false,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: "op-push-plus-branch".to_string(),
            expected_state_version: 1,
        };
        validate_push_request(&plus_branch_push)
            .expect("valid local branch short name '+main' must pass lexical push validation");
    }

    #[test]
    fn sync_operation_response_refresh_failed_fields_preserve_golden_compatibility() {
        let base_json = serde_json::json!({
            "operationId": "op-sync-1",
            "snapshot": {
                "repoId": "repo-1",
                "worktreePath": "/tmp/repo",
                "gitDirPath": "/tmp/repo/.git",
                "stateVersion": 2,
                "indexVersion": 1,
                "headKind": "Normal",
                "headBranch": "main",
                "headOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "operationKind": "None",
                "operationStep": null,
                "operationTotal": null,
                "conflictCount": 0,
                "conflictedPaths": [],
                "files": [],
                "allowedActions": {
                    "hasStagedChanges": false,
                    "canCommit": false,
                    "canStage": false,
                    "canUnstage": false,
                    "canContinueOperation": false,
                    "canSkipOperation": false,
                    "canAbortOperation": false,
                    "canCreateBranchAtHead": true
                }
            },
            "refs": {
                "repoId": "repo-1",
                "stateVersion": 2,
                "headRef": "refs/heads/main",
                "headOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "dirty": false,
                "lastFetchTimestampMs": null,
                "localBranches": [],
                "remoteBranches": [],
                "tags": []
            },
            "rejectedNonFastForward": false,
            "hasConflicts": false,
            "diagnosticOutput": ""
        });

        let decoded: SyncOperationResponse =
            serde_json::from_value(base_json.clone()).expect("deserialize legacy golden response");
        assert!(!decoded.refresh_failed);
        assert!(decoded.refresh_error.is_none());

        // 默认 refresh_failed=false / refresh_error=None 时省略序列化，保证既有金样无损往返
        let roundtrip = serde_json::to_value(&decoded).expect("re-serialize golden response");
        assert_eq!(roundtrip, base_json);
        assert!(roundtrip.get("refreshFailed").is_none());
        assert!(roundtrip.get("refreshError").is_none());

        // 刷新失败时序列化为 camelCase refreshFailed + refreshError
        let mut with_refresh_err = decoded;
        with_refresh_err.refresh_failed = true;
        with_refresh_err.refresh_error = Some("refs refresh failed".to_string());
        let encoded_err =
            serde_json::to_value(&with_refresh_err).expect("serialize refresh failed response");
        assert_eq!(encoded_err["refreshFailed"], serde_json::json!(true));
        assert_eq!(
            encoded_err["refreshError"],
            serde_json::json!("refs refresh failed")
        );
        let decoded_err: SyncOperationResponse =
            serde_json::from_value(encoded_err).expect("roundtrip refresh failed response");
        assert_eq!(decoded_err, with_refresh_err);
    }
}
