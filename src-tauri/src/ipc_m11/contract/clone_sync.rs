//! M1.1 仓库初始化、克隆流式进度/终态与远程同步（Fetch / Pull / Push）契约

use super::refs_history::RefTreeSnapshot;
use super::{AppError, Deserialize, RepoSnapshot, Serialize};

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
