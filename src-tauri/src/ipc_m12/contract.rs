//! M1.2（Wave 2A）Hunk 局部写、工作区文件 Discard 与追加 `.gitignore` 的 IPC 契约 DTO

use super::{Deserialize, DiffBasis, RepoSnapshot, Serialize};

/// 单个 Hunk 可执行的局部写动作枚举
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HunkAction {
    /// 将 Unstaged 基准下的单个 Hunk 暂存至 Index（`git apply --cached`）
    Stage,
    /// 将 Staged 基准下的单个 Hunk 从 Index 撤回（`git apply --cached --reverse`）
    Unstage,
    /// 丢弃 Unstaged 基准下工作区中的单个 Hunk 改动（`git apply --reverse`）
    Discard,
}

/// 单个 Hunk 局部写请求（严格绑定基准、动作、来源指纹与乐观并发版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApplyHunkRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 目标仓库内相对路径（支持无损 `gitraw:` 编码）
    pub repo_path: String,
    /// Diff 对比基准（仅允许 `Unstaged` 或 `Staged`，严禁 `Commit`）
    pub basis: DiffBasis,
    /// 局部写动作（`Unstaged` 仅允许 `Stage`/`Discard`；`Staged` 仅允许 `Unstage`）
    pub action: HunkAction,
    /// 目标 Hunk 在原始 Diff 中的 0-based 索引
    pub hunk_index: u32,
    /// 可选目标 Hunk 标识（提供时必须与 `hunk-{hunkIndex}` 严格一致）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_id: Option<String>,
    /// 读取原始 Diff 时返回的 `sourceFingerprint`，用于写队列内字节级防过期校验
    pub source_fingerprint: String,
    /// 前端当前是否处于忽略空白视图（为 `true` 时后端一律拒绝局部写）
    pub ignore_whitespace: bool,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 单条待 Discard 目标在用户确认时的文件系统类型分类（P0-04）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiscardTargetKind {
    /// 常规文件
    RegularFile,
    /// 符号链接（或 Windows 重解析点）
    Symlink,
    /// 未跟踪目录
    Directory,
    /// 工作区中当前已缺失（仅已跟踪文件允许按 Index 恢复）
    Missing,
}

/// 用户确认文件 Discard 时绑定的单个目标内容指纹、类型与节点身份锚点（P0-04 / P1-04）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiscardExpectedTarget {
    /// 目标仓内相对路径（支持无损 `gitraw:` 编码，须与 `paths` 中条目精确匹配）
    pub repo_path: String,
    /// 确认时的目标文件系统类型
    pub kind: DiscardTargetKind,
    /// 确认时的完整内容 SHA-256 指纹（`sha256:<64位十六进制>`，禁止首尾采样；非 `Missing` 时必填，`Missing` 时必须为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    /// 确认时的精确字节长度（`RegularFile` / `Symlink` 时必填，`Directory` / `Missing` 时必须为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_len: Option<u64>,
    /// 确认时的底层节点身份令牌（`<volume>:<high>:<low>`；非 `Missing` 时必填，`Missing` 时必须为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_token: Option<String>,
    /// 目录目标在确认时可见的完整成员仓内相对路径清单（`Directory` 时必填且非空，非 `Directory` 时必须为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_entries: Option<Vec<String>>,
    /// 由 `repo_prepare_discard_files` 签发的必填跨进程随机准备代次凭据（`prep-<32位十六进制nonce>-<会话代次>-<单调准备代次>`；
    /// 与当前进程/会话/路径预览代次强绑定，重启、淘汰、重新预览或缺失均拒绝执行，P1-R5-03 / P1-R7-01）
    pub preparation_token: String,
}

/// 文件 Discard 只读预览/准备请求：按请求路径按需采集与当前已发布快照版本绑定的确认锚点（P1-R3-05 / P2-R3-02）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrepareDiscardFilesRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待准备确认锚点的仓内相对路径列表（非空，严禁父子重叠路径，支持无损 `gitraw:` 编码）
    pub paths: Vec<String>,
}

/// 文件 Discard 只读预览/准备响应：返回当前已发布版本号与各路径必填确认锚点，供前端展示确认并原样提交 `repo_discard_files`
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareDiscardFilesResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 与本次确认锚点绑定的已发布仓库状态版本号（回传至 `DiscardFilesRequest.expectedStateVersion`）
    pub state_version: u64,
    /// 与本次确认锚点绑定的已发布 Index 版本号（回传至 `DiscardFilesRequest.expectedIndexVersion`）
    pub index_version: u64,
    /// 按请求路径去重顺序生成的完整确认锚点列表（原样回传至 `DiscardFilesRequest.expectedTargets`）
    pub expected_targets: Vec<DiscardExpectedTarget>,
}

/// 工作区文件 Discard 请求（已跟踪文件恢复至 Index，未跟踪文件移入系统废纸篓）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiscardFilesRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待丢弃的仓内相对路径列表（非空，严禁父子重叠路径，支持无损 `gitraw:` 编码）
    pub paths: Vec<String>,
    /// 用户确认时各目标路径绑定的完整内容指纹、类型、节点身份与目录成员锚点（必填，省略或 null 一律拒绝）
    pub expected_targets: Vec<DiscardExpectedTarget>,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 单条路径执行 Discard 后的处理方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiscardFileOutcomeKind {
    /// 已跟踪文件已按当前 Index 恢复工作区内容
    RestoredTracked,
    /// 未跟踪条目已安全移入系统废纸篓（或隔离废纸篓目录）
    TrashedUntracked,
}

/// 单条路径执行 Discard 后的结构化回执
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardFileResult {
    /// 规范化后的仓内路径
    pub repo_path: String,
    /// 执行方式分类
    pub kind: DiscardFileOutcomeKind,
    /// 若移入废纸篓且可获取落点路径，返回对应路径（否则为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trashed_path: Option<String>,
}

/// 批次部分失败、中途取消或结果不确定时未能确认完成的单条路径记录（P1-05 / P1-N04）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardPendingItem {
    /// 规范化后的仓内路径
    pub repo_path: String,
    /// 未处理或不确定原因分类（`Failed` / `Cancelled` / `SkippedAfterFailure` / `UncertainOutcome`）
    pub reason: String,
    /// 若已取得回收站逐项回执落点但整体状态不确定，保留已知恢复位置绝不丢弃（P1-N04）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trashed_path: Option<String>,
}

/// 工作区文件 Discard 响应（含写后重扫快照、已完成项含恢复位置、未处理项、部分失败与重扫失败诊断）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardFilesResponse {
    /// 写后强制重扫发布的最新仓库快照（若重扫失败则保留写前兜底快照并置位 `refresh_failed`）
    pub snapshot: RepoSnapshot,
    /// 按执行顺序记录的已完成路径结果（未跟踪项含 `trashedPath` 恢复位置）
    pub results: Vec<DiscardFileResult>,
    /// 混合批次部分失败、中途取消或结果不确定时的路径列表（全量成功时为空数组）
    #[serde(default)]
    pub pending_paths: Vec<DiscardPendingItem>,
    /// 本次批次是否发生了部分失败、结果不确定或中途取消（全量成功时为 `false`）
    #[serde(default)]
    pub partial_failure: bool,
    /// 本次批次是否因取消而提前中断（全量成功或非取消失败时为 `false`）
    #[serde(default)]
    pub cancelled: bool,
    /// 触发部分失败、不确定结果或取消的脱敏错误说明（全量成功时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// 写操作已完成（或部分完成）但写后强制重扫失败时为 `true`，此时仍完整保留 `results` 与回收位置（P1-05）
    #[serde(default)]
    pub refresh_failed: bool,
    /// 写后重扫失败时的脱敏错误说明（`refresh_failed == false` 时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

/// 追加 `.gitignore` 规则的匹配粒度
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum IgnoreRuleMode {
    /// 精确路径规则（锚定仓库根，例如 `/logs/app.log`）
    ExactPath,
    /// 扩展名通配规则（例如 `*.log`）
    Extension,
    /// 所属目录规则（锚定仓库根，例如 `/logs/`）
    Directory,
}

/// 向仓库根目录 `.gitignore` 追加忽略规则请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppendGitignoreRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 目标文件或目录的仓内相对路径
    pub repo_path: String,
    /// 生成规则的模式（精确路径 / 扩展名 / 目录）
    pub mode: IgnoreRuleMode,
    /// 用户确认时目标在工作区中是否为目录（必填，队列内严格核验防止目录变文件导致规则范围扩大，P1-08）
    pub expected_is_directory: bool,
    /// 用户确认时展示的预期 `.gitignore` 规则原文（必填，队列内严格逐字节比对，P1-08）
    pub expected_rule: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 追加 `.gitignore` 规则响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppendGitignoreResponse {
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 生成或已匹配的 `.gitignore` 规则原文
    pub rule: String,
    /// 仓库根 `.gitignore` 中是否已存在相同规则（为 `true` 时未重复写入）
    pub already_present: bool,
}
