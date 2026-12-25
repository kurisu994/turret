use super::*;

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
