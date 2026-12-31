//! M1.2（Wave 3A）Stash 只读列表、详情预览与串行写操作的 IPC 契约 DTO

use super::{
    AppError, Deserialize, DiffTruncatedReason, FileChangeStatus, RepoSnapshot, Serialize,
};

/// Stash 文件变更内容来源区分（解决同路径在工作树 C 与独有暂存 B 同时存在时的精准预览选择，W3A-R3-P1-13）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum StashFileSource {
    /// Stash 工作树相对基准提交（`stash^1 -> stash`）的追踪变更
    #[default]
    Worktree,
    /// Stash 第 2 父提交相对基准提交（`stash^1 -> stash^2`）中未体现在工作树的独有暂存变更
    IndexOnly,
    /// Stash 第 3 父提交（`stash^3`）保存的未跟踪文件
    Untracked,
}

/// Stash 列表只读查询请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StashListRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
}

/// 单条 Stash 条目的稳定身份与摘要元数据
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashEntry {
    /// Stash 提交对象的稳定完整 OID（40/64 位小写十六进制），唯一权威身份标识
    pub stash_oid: String,
    /// 当前在 `refs/stash` reflog 中的 0-based 序号（可能随增删漂移，绝不单独作为写操作身份）
    pub index: u32,
    /// 当前 reflog 引用名（如 `stash@{0}`）
    pub ref_name: String,
    /// 创建 Stash 时所在的原分支名（分离头或无法识别时为 `None`）
    pub branch_name: Option<String>,
    /// Stash 备注说明
    pub message: String,
    /// 作者创建时间戳（毫秒，UNIX epoch ms）
    pub timestamp_ms: i64,
    /// 基准提交 OID（即创建 Stash 时的 HEAD 提交 `stash^1`）
    pub base_commit_oid: String,
    /// 是否包含未跟踪文件（第 3 父提交树非空）
    pub has_untracked: bool,
    /// 是否包含与工作树不同的独立暂存内容（第 2 父提交 `stash^2` 相对基准存在独有暂存改动）
    #[serde(default)]
    pub has_index_changes: bool,
    /// 本条 Stash 包含的变更文件总数（追踪变更、仅暂存变更与未跟踪文件合计）
    pub file_count: u32,
}

/// Stash 列表只读查询响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashListResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 读取时仓库对应的状态版本号
    pub state_version: u64,
    /// 按 reflog 顺序排列的全部 Stash 条目（从 `stash@{0}` 起）
    pub stashes: Vec<StashEntry>,
}

/// Stash 详情与单文件 Diff 预览只读查询请求（按 `expectedStashOid` 校验身份，防序号漂移读错条目）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StashDetailRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标 Stash 的稳定完整提交 OID（40/64 位非全零十六进制）
    pub expected_stash_oid: String,
    /// 可选：指定要预览 Diff 的仓内相对路径（支持追踪变更、仅暂存变更与第 3 父提交未跟踪文件，支持无损 `gitraw:` 编码）；
    /// 省略或为 `None` 时自动预览变更文件列表中的首条文件
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
    /// 可选：当同一 `previewPath` 同时存在工作树与独有暂存两条记录时，精确限定要预览的内容来源（W3A-R3-P1-13）；
    /// 指定该字段时必须同时提供 `previewPath`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_source: Option<StashFileSource>,
}

/// Stash 详情中的单条文件变更记录（覆盖追踪变更、第 2 父提交独有暂存变更与第 3 父提交未跟踪文件）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashFileEntry {
    /// 规范化仓内相对路径（支持无损 `gitraw:` 编码）
    pub repo_path: String,
    /// 面向界面展示的路径文本
    pub display_path: String,
    /// 重命名或复制场景下的旧路径（其余情况为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// 文件变更状态（第 3 父提交未跟踪文件为 `FileChangeStatus::Untracked`）
    pub status: FileChangeStatus,
    /// 文件内容来源（与 `is_untracked` / `is_index_only` 保持严格一致，便于同路径分别选择预览）
    #[serde(default)]
    pub source: StashFileSource,
    /// 是否来自 Stash 第 3 父提交的未跟踪文件
    pub is_untracked: bool,
    /// 是否为仅保存在 Stash 第 2 父提交（Index）中而未体现在工作树差异里的独有暂存变更
    #[serde(default)]
    pub is_index_only: bool,
    /// 新增行数（二进制文件或无法统计时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u32>,
    /// 删除行数（二进制文件或无法统计时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u32>,
}

/// Stash 单文件只读 Diff 预览载荷
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashFileDiffPreview {
    /// 被预览文件的规范化仓内路径
    pub repo_path: String,
    /// 被预览文件的展示路径
    pub display_path: String,
    /// 被预览文件的内容来源（工作树 / 独有暂存 / 未跟踪）
    #[serde(default)]
    pub source: StashFileSource,
    /// 是否来自 Stash 第 3 父提交的未跟踪文件
    pub is_untracked: bool,
    /// 是否来自 Stash 第 2 父提交（Index）的独有暂存变更
    #[serde(default)]
    pub is_index_only: bool,
    /// 是否为二进制文件
    pub is_binary: bool,
    /// 是否因超过安全预览阈值（行数、字节数或单行标量上限）而被截断或降级摘要
    pub truncated: bool,
    /// 触发截断/摘要的具体阈值原因集合（未截断时为空）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub truncated_reasons: Vec<DiffTruncatedReason>,
    /// Unified Diff 文本预览（二进制时为简明摘要，超限时为有界安全摘要/片段）
    pub diff_text: String,
    /// 预览文本总行数（有界捕获超限时为观测到的下界行数）
    pub total_lines: u32,
}

/// Stash 详情与 Diff 预览只读响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashDetailResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 读取时仓库对应的状态版本号
    pub state_version: u64,
    /// 经身份核验的 Stash 条目元数据
    pub entry: StashEntry,
    /// 本条 Stash 的完整文件变更清单（追踪变更 + 独有暂存变更 + 未跟踪文件）
    pub files: Vec<StashFileEntry>,
    /// 选定文件（或默认首个文件）的 Diff 预览；无变更文件时为 `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<StashFileDiffPreview>,
}

/// 创建 Stash 请求（写队列内串行执行）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StashSaveRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 可选自定义备注（省略或空串时沿用 Git 默认备注）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 是否包含未跟踪文件（对应 `git stash push -u`，省略时默认为 `false`）
    #[serde(default)]
    pub include_untracked: bool,
    /// 贮藏后是否保留暂存区改动（对应 `git stash push --keep-index`，省略时默认为 `false`）
    #[serde(default)]
    pub keep_index: bool,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 创建 Stash 响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashSaveResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 新创建的 Stash 稳定提交 OID；若发生外部并发新增多条 Stash 导致无法唯一归属时为 `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_stash_oid: Option<String>,
    /// 写入已生效但因外部并发改动无法唯一归属具体 OID（此时须提示刷新 Stash 列表核对）
    #[serde(default)]
    pub identity_uncertain: bool,
    /// 新创建的 Stash 条目摘要（仅唯一归属且摘要读取成功时返回）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_entry: Option<StashEntry>,
    /// 脱敏后的诊断提示信息（无诊断时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_output: Option<String>,
}

/// Stash 删除阶段状态枚举（用于明确区分 Apply 不删、已精确删除、部分完成保留备份、结果待确认）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum StashDropStatus {
    /// 未请求删除（Apply 场景）
    #[default]
    NotRequested,
    /// 目标条目已按精确 OID 原子删除
    Dropped,
    /// 目标条目未删除（冲突、Pop 阶段取消、锁竞争、不支持原子删或检测到重复/缺失），原备份已按实测保留状态反馈
    Preserved,
    /// 删除结果或写后保留状态无法可靠确认，请手动刷新 Stash 列表核实
    Uncertain,
}

/// 应用 Stash 请求（按稳定 OID 核验身份，成功后必须保留原条目）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StashApplyRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标 Stash 的稳定完整提交 OID（40/64 位非全零十六进制）
    pub expected_stash_oid: String,
    /// 是否尝试恢复暂存区状态（对应 `git stash apply --index`，默认 `false`）
    #[serde(default)]
    pub restore_index: bool,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 弹出 Stash 请求（按稳定 OID 核验身份；仅在干净无冲突应用成功后原子删除该精确条目，冲突或无法原子删除时绝不误删）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StashPopRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标 Stash 的稳定完整提交 OID（40/64 位非全零十六进制）
    pub expected_stash_oid: String,
    /// 是否尝试恢复暂存区状态（对应 `--index`，默认 `false`）
    #[serde(default)]
    pub restore_index: bool,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 删除 Stash 请求（写锁内持锁按稳定 OID 唯一匹配并原子删除对应 Stash，绝不误删其他条目）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StashDropRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标 Stash 的稳定完整提交 OID（40/64 位非全零十六进制）
    pub expected_stash_oid: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// Stash Apply / Pop / Drop 统一写操作响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashMutationResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 本次锁定的目标 Stash 稳定提交 OID
    pub target_stash_oid: String,
    /// 本次应用是否产生合并冲突（为 `true` 时原 Stash 绝不主动删除）
    pub has_conflicts: bool,
    /// 写后重新核对 `refs/stash` reflog 得到的目标 Stash 保留状态
    pub stash_preserved: bool,
    /// 目标 Stash 是否已由本次操作确认删除（Apply 恒为 `false`；Pop 仅原子删除成功后为 `true`；Drop 成功后为 `true`）
    pub stash_dropped: bool,
    /// 删除阶段明确状态（区分未请求、已删除、保留备份、结果待确认）
    #[serde(default)]
    pub drop_status: StashDropStatus,
    /// 写后复核 `refs/stash` 失败导致保留态无法确认时为 `true`
    #[serde(default)]
    pub preservation_uncertain: bool,
    /// Pop 第二阶段删除失败、拒绝、取消或复核未通过时的完整结构化错误诊断（已脱敏，保留 `code`/`retryable`/`details`，W3A-R3-P1-07）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop_error: Option<AppError>,
    /// 脱敏后的诊断输出（无诊断时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_output: Option<String>,
}
