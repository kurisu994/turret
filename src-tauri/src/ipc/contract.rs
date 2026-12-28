use super::*;

/// 仓库 HEAD 引用状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum HeadKind {
    Normal,
    Unborn,
    Detached,
}

/// 仓库正在进行的合并/变基等状态机类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum RepoOperationKind {
    None,
    Merging,
    Rebasing,
    CherryPicking,
    Reverting,
}

/// 单侧文件变更状态（Index 与 Worktree 分别独立表达）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum FileChangeStatus {
    Unmodified,
    Untracked,
    Added,
    Modified,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Conflicted,
}

/// 工作区单文件状态条目（区分暂存区状态与工作区状态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStatusEntry {
    pub repo_path: String,
    pub display_path: String,
    pub index_status: FileChangeStatus,
    pub worktree_status: FileChangeStatus,
    pub old_path: Option<String>,
    pub is_conflicted: bool,
}

/// 后端计算的仓库可用操作权限集合（hasStagedChanges 与 canCommit 显式分离）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedActions {
    pub has_staged_changes: bool,
    pub can_commit: bool,
    pub can_stage: bool,
    pub can_unstage: bool,
    pub can_continue_operation: bool,
    pub can_skip_operation: bool,
    pub can_abort_operation: bool,
    pub can_create_branch_at_head: bool,
}

/// 单仓库状态快照（携带单调递增版本号用于前端防乱序）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSnapshot {
    pub repo_id: String,
    pub worktree_path: String,
    pub git_dir_path: String,
    pub state_version: u64,
    pub index_version: u64,
    pub head_kind: HeadKind,
    pub head_branch: Option<String>,
    pub head_oid: Option<String>,
    pub operation_kind: RepoOperationKind,
    pub operation_step: Option<u32>,
    pub operation_total: Option<u32>,
    pub conflict_count: u32,
    pub conflicted_paths: Vec<String>,
    #[serde(default)]
    pub files: Vec<FileStatusEntry>,
    pub allowed_actions: AllowedActions,
}

/// 应用窗口类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowKind {
    Main,
    Bookmarks,
}

/// 按当前视口宽度解析出的三栏精确像素宽度（三栏与分隔线之和严格等于视口宽度，防 900px 窗口裁切）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutColumnWidths {
    pub sidebar_width: u32,
    pub middle_width: u32,
    pub right_width: u32,
    pub splitter_width: u32,
}

/// 窗口与三栏/提交面板分割比例持久化快照
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutSnapshot {
    pub version: u32,
    pub repo_id: Option<String>,
    pub window_kind: WindowKind,
    pub display_id: Option<String>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub sidebar_width: u32,
    pub right_panel_width: u32,
    pub sidebar_ratio: f64,
    pub middle_ratio: f64,
    pub right_ratio: f64,
    pub working_copy_composer_ratio: f64,
    /// 可选单调写入序号（用于拦截乱序晚到的旧保存请求；None 表示兼容未启用序号的旧调用且不序列化）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_sequence: Option<u64>,
    /// 可选写入方实例标识（用于多窗口乐观并发控制；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer_id: Option<String>,
    /// 可选单调写入代次（跨窗口接管时必须严格递增；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_epoch: Option<u64>,
    /// 可选读取基线写入方标识（声明本次保存基于的已确认磁盘版本 writerId；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_writer_id: Option<String>,
    /// 可选读取基线写入代次（声明本次保存基于的已确认磁盘版本 writeEpoch；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_epoch: Option<u64>,
    /// 可选读取基线写入序号（声明本次保存基于的已确认磁盘版本 writeSequence；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_sequence: Option<u64>,
}

impl LayoutSnapshot {
    /// 生成主窗口默认布局快照（与共享契约常量同源）
    pub fn default_main() -> Self {
        Self {
            version: DEFAULT_LAYOUT_VERSION,
            repo_id: None,
            window_kind: WindowKind::Main,
            display_id: None,
            x: 0,
            y: 0,
            width: DEFAULT_LAYOUT_WIDTH,
            height: DEFAULT_LAYOUT_HEIGHT,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            right_panel_width: DEFAULT_RIGHT_PANEL_WIDTH,
            sidebar_ratio: DEFAULT_SIDEBAR_RATIO,
            middle_ratio: DEFAULT_MIDDLE_RATIO,
            right_ratio: DEFAULT_RIGHT_RATIO,
            working_copy_composer_ratio: DEFAULT_WORKING_COPY_COMPOSER_RATIO,
            write_sequence: None,
            writer_id: None,
            write_epoch: None,
            expected_base_writer_id: None,
            expected_base_epoch: None,
            expected_base_sequence: None,
        }
    }

    /// 校验三栏比例是否均为有限正数且归一化后之和接近 1.0
    pub fn has_valid_column_ratios(&self) -> bool {
        let valid_values = self.sidebar_ratio.is_finite()
            && self.middle_ratio.is_finite()
            && self.right_ratio.is_finite()
            && self.sidebar_ratio > 0.0
            && self.middle_ratio > 0.0
            && self.right_ratio > 0.0;
        if !valid_values {
            return false;
        }
        let sum = self.sidebar_ratio + self.middle_ratio + self.right_ratio;
        (sum - 1.0).abs() <= 1e-6
    }

    /// 对三栏比例执行安全校验与归一化；遇到非有限或非正值时回退到默认比例
    pub fn normalized_column_ratios(&self) -> (f64, f64, f64) {
        if self.sidebar_ratio.is_finite()
            && self.middle_ratio.is_finite()
            && self.right_ratio.is_finite()
            && self.sidebar_ratio > 0.0
            && self.middle_ratio > 0.0
            && self.right_ratio > 0.0
        {
            let sum = self.sidebar_ratio + self.middle_ratio + self.right_ratio;
            if sum.is_finite() && sum > 0.0 {
                return (
                    self.sidebar_ratio / sum,
                    self.middle_ratio / sum,
                    self.right_ratio / sum,
                );
            }
        }
        (
            DEFAULT_SIDEBAR_RATIO,
            DEFAULT_MIDDLE_RATIO,
            DEFAULT_RIGHT_RATIO,
        )
    }

    /// 根据视口宽度按比例换算三栏像素宽度并施加最小宽度钳位（`viewport_width >= 900` 时绝不裁切右栏）
    pub fn resolve_column_widths(&self, viewport_width: u32) -> LayoutColumnWidths {
        let (r_side, _r_mid, r_right) = self.normalized_column_ratios();
        let splitter_width = SPLITTER_TOTAL_WIDTH.min(viewport_width);
        let available = viewport_width.saturating_sub(splitter_width);
        let min_total = MIN_SIDEBAR_WIDTH + MIN_MIDDLE_WIDTH + MIN_RIGHT_PANEL_WIDTH;

        if available < min_total {
            let side = ((available as f64) * r_side).round() as u32;
            let side = side.min(available);
            let right = ((available as f64) * r_right).round() as u32;
            let right = right.min(available.saturating_sub(side));
            let middle = available.saturating_sub(side).saturating_sub(right);
            return LayoutColumnWidths {
                sidebar_width: side,
                middle_width: middle,
                right_width: right,
                splitter_width,
            };
        }

        let extra = available - min_total;
        let raw_side = ((available as f64) * r_side).round() as u32;
        let raw_right = ((available as f64) * r_right).round() as u32;
        let want_side = raw_side.saturating_sub(MIN_SIDEBAR_WIDTH);
        let want_right = raw_right.saturating_sub(MIN_RIGHT_PANEL_WIDTH);

        let (side_extra, right_extra) = if want_side + want_right <= extra {
            (want_side, want_right)
        } else {
            let total_want = (want_side + want_right) as f64;
            let scaled_side = ((extra as f64) * (want_side as f64) / total_want).round() as u32;
            let scaled_side = scaled_side.min(extra);
            let scaled_right = extra - scaled_side;
            (scaled_side, scaled_right)
        };
        let mid_extra = extra - side_extra - right_extra;

        LayoutColumnWidths {
            sidebar_width: MIN_SIDEBAR_WIDTH + side_extra,
            middle_width: MIN_MIDDLE_WIDTH + mid_extra,
            right_width: MIN_RIGHT_PANEL_WIDTH + right_extra,
            splitter_width,
        }
    }
}

/// Diff 内容展现类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffKind {
    Text,
    Image,
    ModeOnly,
    RenameOnly,
    Binary,
}

/// Diff 比较基准
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffBasis {
    Unstaged,
    Staged,
    Commit,
}

/// 大体积 Diff 触发摘要模式的阈值原因
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffTruncatedReason {
    MaxLines,
    MaxBytes,
    MaxLineChars,
}

/// 文本 Diff 行类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum DiffLineKind {
    Context,
    Addition,
    Deletion,
    NoNewline,
}

/// 文本 Diff 单行结构（含原始旧新行号与稳定 hunkId）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub hunk_id: String,
    pub old_line_number: Option<u32>,
    pub new_line_number: Option<u32>,
    pub content: String,
}

/// 分块切片定位元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffChunkSlice {
    pub hunk_id: String,
    pub hunk_index: u32,
    pub chunk_index: u32,
    pub total_chunks: u32,
    pub offset_lines: usize,
    pub offset_bytes: usize,
    pub line_count: usize,
    pub byte_size: usize,
}

/// 单侧图片预览元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSideMetadata {
    pub fingerprint: String,
    pub preview_handle: Option<String>,
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub format: String,
}

/// 图片 Diff 两侧对比元信息
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDiffMetadata {
    pub old_side: Option<ImageSideMetadata>,
    pub new_side: Option<ImageSideMetadata>,
}

/// 向前端公开的 Diff 体积保护阈值配置
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffThresholds {
    pub max_diff_lines: usize,
    pub max_diff_bytes: usize,
    pub max_diff_line_chars: usize,
    pub diff_chunk_max_lines: usize,
    pub diff_chunk_max_bytes: usize,
}

/// 请求单文件或单 Hunk Diff 的入参
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRequest {
    pub repo_id: String,
    pub repo_path: String,
    pub basis: DiffBasis,
    pub ignore_whitespace: bool,
    pub state_version: u64,
    pub index_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_oid: Option<String>,
}

/// 单文件 Diff 响应（含行号、hunkId、分块定位及图片两侧预览元数据）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffResponse {
    pub repo_id: String,
    pub repo_path: String,
    pub display_path: String,
    pub basis: DiffBasis,
    pub kind: DiffKind,
    pub state_version: u64,
    pub index_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub ignore_whitespace: bool,
    pub source_fingerprint: String,
    pub total_lines: usize,
    pub total_bytes: usize,
    pub max_line_chars: usize,
    pub summary_only: bool,
    pub truncated_reasons: Vec<DiffTruncatedReason>,
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub hunk_count: u32,
    pub chunk_index: u32,
    pub total_chunks: u32,
    pub offset_lines: usize,
    pub offset_bytes: usize,
    #[serde(default)]
    pub lines: Vec<DiffLine>,
    #[serde(default)]
    pub chunks: Vec<DiffChunkSlice>,
    pub content_text: Option<String>,
    pub image_diff: Option<ImageDiffMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_oid: Option<String>,
}

/// 暂存指定路径请求 DTO（绑定操作标识与写前预期版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StagePathsRequest {
    pub repo_id: String,
    pub paths: Vec<String>,
    pub operation_id: String,
    pub expected_state_version: u64,
    pub expected_index_version: u64,
}

/// 取消暂存指定路径请求 DTO（绑定操作标识与写前预期版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnstagePathsRequest {
    pub repo_id: String,
    pub paths: Vec<String>,
    pub operation_id: String,
    pub expected_state_version: u64,
    pub expected_index_version: u64,
}

/// 执行 Git 提交请求 DTO（绑定操作标识与写前预期版本）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitRequest {
    pub repo_id: String,
    pub subject: String,
    pub body: String,
    pub amend: bool,
    pub no_verify: bool,
    pub operation_id: String,
    pub expected_state_version: u64,
    pub expected_index_version: u64,
}

/// AI 生成提交模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiCommitMode {
    Normal,
    Amend,
}

/// AI 生成 Commit Message 请求 DTO（冻结 1:1 requestId/operationId、草稿修订号与可选配置版本/端点绑定）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiGenerateCommitRequest {
    pub repo_id: String,
    pub request_id: String,
    pub operation_id: String,
    pub index_version: u64,
    pub commit_mode: AiCommitMode,
    pub base_oid: Option<String>,
    pub draft_revision: u64,
    /// 可选绑定的已确认 AI 配置版本号（生产生成入口校验与当前进程级 active 一致；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_version: Option<u64>,
    /// 可选绑定的预期 AI 端点 Base URL（与当前进程级 active 端点一致；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_base_url: Option<String>,
    /// 可选绑定的预期 AI 模型名称（与当前进程级 active 模型一致；None 时不序列化以保持黄金契约兼容）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_model: Option<String>,
}

/// IPC 连通性探测请求
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingRequest {
    pub nonce: String,
}

/// IPC 连通性探测响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResponse {
    pub pong: String,
    pub nonce: String,
    pub server_time_ms: u64,
    pub platform: PlatformTarget,
}

/// 反序列化可选布尔字段：省略字段时由 `#[serde(default)]` 得到 `None`，
/// 字段显式出现时仅接受布尔值，显式 `null`、字符串、数字或对象一律拒绝（与 TypeScript 生产入口校验严格对齐）。
fn deserialize_optional_strict_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

/// 应用启动引导信息
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppBootstrapResponse {
    pub app_name: String,
    pub app_version: String,
    pub platform: PlatformTarget,
    pub arch: String,
    pub app_data_dir: String,
    pub default_layout: LayoutSnapshot,
    pub diff_thresholds: DiffThresholds,
    pub git_available: bool,
    pub git_version: Option<String>,
    /// 是否处于 D0 隔离模式（由 `TURRET_ISOLATED_DATA_DIR` 或环境隔离态启用；可选字段，省略时兼容旧金样，出现时必须为布尔值）
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_strict_bool"
    )]
    pub isolated_mode: Option<bool>,
}

/// Tauri Channel 流式帧联合体
/// 关联规则：每次流式任务绑定唯一的 `(requestId, operationId)` 组合，
/// 所有 `Delta` / `Completed` / `Failed` / `Cancelled` 帧必须同时携带两者且保持 `seq` 严格递增。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IpcStreamFrame {
    #[serde(rename_all = "camelCase")]
    Progress {
        operation_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        seq: u64,
        phase: String,
        percent: Option<u8>,
        message: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Delta {
        request_id: String,
        operation_id: String,
        seq: u64,
        chunk: String,
    },
    #[serde(rename_all = "camelCase")]
    Completed {
        request_id: String,
        operation_id: String,
        seq: u64,
        state_version: u64,
    },
    #[serde(rename_all = "camelCase")]
    Failed {
        request_id: String,
        operation_id: String,
        seq: u64,
        error: AppError,
    },
    #[serde(rename_all = "camelCase")]
    Cancelled {
        request_id: String,
        operation_id: String,
        seq: u64,
    },
}

/// 带仓库与版本上下文的通用事件信封
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcEventEnvelope<T = serde_json::Value> {
    pub event_name: String,
    pub repo_id: Option<String>,
    pub state_version: Option<u64>,
    pub seq: u64,
    pub payload: T,
}

/// 使用系统外部编辑器打开工作区文件请求 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenInEditorRequest {
    /// 已打开仓库唯一标识（必填非空）
    pub repo_id: String,
    /// 仓库工作区相对路径（保留首尾空白，严禁自动裁剪）
    pub path: String,
}

/// 使用系统外部编辑器打开工作区文件响应 DTO
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenInEditorResult {
    /// 已打开仓库唯一标识
    pub repo_id: String,
    /// 请求打开的仓库工作区相对路径
    pub path: String,
    /// 是否已成功向系统外部编辑器发起打开请求
    pub opened: bool,
}
