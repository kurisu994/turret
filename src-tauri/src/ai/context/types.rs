use super::*;

/// Git SHA-256 空树对象 OID（兼容 `extensions.objectFormat = sha256` 仓库）
pub(super) const EMPTY_TREE_OID_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// Git SHA-1 空 Blob 对象 OID（精确 40 位十六进制：`e69de29bb2d1d6434b8b29ae775ad8c2e48c5391`）
pub(super) const EMPTY_BLOB_OID: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";

/// Git SHA-256 空 Blob 对象 OID（兼容 `extensions.objectFormat = sha256` 仓库）
pub(super) const EMPTY_BLOB_OID_SHA256: &str =
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813";

/// AI Commit 上下文默认字符预算上限
pub const DEFAULT_AI_CONTEXT_CHAR_BUDGET: usize = 12_000;

/// AI Commit 上下文默认附带的近期提交标题条数上限
pub const DEFAULT_RECENT_TITLE_LIMIT: usize = 8;

/// AI 上下文只读 Git 命令超时上限（15 秒）
pub(super) const AI_CONTEXT_GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// 受监督子进程树取消/超时后的优雅终止宽限时间（与 `env_fix` 保持一致）
pub(super) const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);

/// 受监督子进程树强杀后的退出确认超时时间（与 `env_fix` 保持一致）
pub(super) const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);

/// 受监督子进程 stdout/stderr 管道排流超时时间（与 `env_fix` 保持一致）
pub(super) const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

/// 单个 Hunk 参与均衡分配时的最小可读字符预算
pub(super) const MIN_READABLE_HUNK_CHARS: usize = 72;

/// 纯只读 AI 上下文 Git 全局固定参数：
/// 禁用替换对象、禁可选锁、字面路径、禁 Split Index、禁刷新 Index、禁色、禁路径转义、锁定标准 Diff 前缀
pub(super) const AI_GIT_GLOBAL_ARGS: &[&str] = &[
    "--no-replace-objects",
    "--no-optional-locks",
    "--literal-pathspecs",
    "-c",
    "core.splitIndex=false",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.quotePath=false",
    "-c",
    "gc.auto=0",
    "-c",
    "diff.autoRefreshIndex=false",
    "-c",
    "diff.noprefix=false",
    "-c",
    "diff.mnemonicPrefix=false",
    "-c",
    "diff.relative=false",
    "-c",
    "diff.renames=true",
    "-c",
    "color.ui=false",
];

/// AI Commit 上下文提取配置选项
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiContextOptions {
    /// 提交模式（普通提交或 Amend 修正上次提交）
    pub commit_mode: AiCommitMode,
    /// 最终提示文本的字符预算上限（按 Unicode 字符数计数，默认 `12_000`）
    pub char_budget: usize,
    /// 是否附带当前仓库近期提交标题作为风格参考（默认 `false`）
    pub include_recent_titles: bool,
    /// 附带近期提交标题的最大条数（默认 `8`）
    pub recent_title_limit: usize,
}

impl Default for AiContextOptions {
    fn default() -> Self {
        Self {
            commit_mode: AiCommitMode::Normal,
            char_budget: DEFAULT_AI_CONTEXT_CHAR_BUDGET,
            include_recent_titles: false,
            recent_title_limit: DEFAULT_RECENT_TITLE_LIMIT,
        }
    }
}

/// AI 提交上下文中的文件变更类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AiFileChangeKind {
    /// 新增文件
    Added,
    /// 修改文件
    Modified,
    /// 删除文件
    Deleted,
    /// 重命名文件（携带源路径）
    Renamed {
        #[serde(rename = "oldPath")]
        old_path: String,
    },
    /// 复制文件（携带源路径）
    Copied {
        #[serde(rename = "oldPath")]
        old_path: String,
    },
    /// 文件类型变更（例如普通文件与符号链接互变）
    TypeChanged,
    /// 二进制文件变更
    Binary,
}

/// AI 提交上下文中的单文件变更摘要
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiContextFileSummary {
    /// 仓库内相对路径（沿用 `git::reader` 无碰撞编码）
    pub repo_path: String,
    /// 文件变更类型
    pub kind: AiFileChangeKind,
    /// 新增行数（二进制文件为 `None`）
    pub additions: Option<usize>,
    /// 删除行数（二进制文件为 `None`）
    pub deletions: Option<usize>,
    /// 是否为二进制文件
    pub is_binary: bool,
    /// 重命名或复制时的源路径
    pub old_path: Option<String>,
    /// 重命名或复制的相似度百分比（例如 `R100` 为 `Some(100)`）
    pub similarity: Option<u8>,
}

/// 独立于 UI Diff 分块的 AI Commit 上下文提取结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiCommitContext {
    /// 提交模式（普通提交或 Amend）
    pub commit_mode: AiCommitMode,
    /// 基线引用标签（`"HEAD"` / `"HEAD^1"` / `"EMPTY_TREE"`）
    pub base_ref_label: String,
    /// 对比基线的 Git 对象 OID（空树场景为对应空树对象 OID）
    pub base_oid: Option<String>,
    /// 绑定的不可变 `FixedIndexSnapshot` 标识
    pub snapshot_id: String,
    /// 绑定的 Index 版本号
    pub index_version: u64,
    /// 全量已暂存变更文件摘要列表（尊重开发者选择权，绝不按敏感文件名黑名单过滤）
    pub files: Vec<AiContextFileSummary>,
    /// 可选近期提交标题列表（关闭或 Unborn 仓库为空）
    pub recent_commit_titles: Vec<String>,
    /// `git diff --stat` 统计摘要文本
    pub stat_summary: String,
    /// 经均衡 Hunk 预算裁剪后的 Diff 正文（二进制文件仅保留统计摘要）
    pub diff_body: String,
    /// 最终 `prompt_text` 的 Unicode 字符总数
    pub total_chars: usize,
    /// 是否触发了字符预算裁剪
    pub truncated: bool,
    /// 可直接送入 AI 模型的完整结构化提示文本
    pub prompt_text: String,
}

/// 解析后的真实提交对比基线
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedBaseScope {
    pub(super) base_ref_label: String,
    pub(super) base_oid: String,
}
