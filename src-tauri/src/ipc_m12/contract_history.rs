//! M1.2（Wave 3A）History 右键动作（Revert / Reset）与独立安全 Force-Push（显式 lease）的 IPC 契约 DTO
//!
//! 严禁在本模块引入任何发起 Cherry-pick 的命令或请求结构（已拍板延后至 M2 20B.1）。

use super::{Deserialize, RepoSnapshot, Serialize, SyncAuthMode};

/// Git Reset 模式枚举（区分 Soft / Mixed / Hard）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ResetMode {
    /// 仅移动 HEAD 至目标提交，保留暂存区（Index）与工作区内容
    Soft,
    /// 移动 HEAD 并重置暂存区（Index）至目标提交，保留工作区文件修改
    Mixed,
    /// 移动 HEAD 并同步重置暂存区（Index）与受影响工作区至目标提交
    Hard,
}

/// 历史提交 Revert 请求（写队列内串行执行，禁止 Cherry-pick）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevertCommitRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：待反向提交的目标提交完整 OID（40/64 位十六进制）
    pub target_commit_oid: String,
    /// 必填：用户确认时的当前 HEAD 完整 OID（40/64 位十六进制），写锁内复核防 HEAD 漂移
    pub expected_head_oid: String,
    /// 可选：合并提交的 1-based 主线父提交序号（对应 `git revert -m <mainline>`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mainline: Option<u32>,
    /// 可选：是否仅将反向改动应用到工作区与 Index 而不创建提交（对应 `--no-commit`，默认 `false`）
    #[serde(default)]
    pub no_commit: bool,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 继续进行中的 Revert 请求（对应 `git revert --continue`，非交互环境禁止拉起编辑器）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevertContinueRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 可选：写前乐观并发预期 Index 版本号
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_index_version: Option<u64>,
}

/// 中止进行中的 Revert 请求（对应 `git revert --abort`）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevertAbortRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 可选：写前乐观并发预期 Index 版本号
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_index_version: Option<u64>,
}

/// Revert（发起 / 继续 / 中止）统一响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertCommitResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 是否发生冲突并进入（或保持在）Revert 进行中状态
    pub has_conflicts: bool,
    /// 成功生成反向提交时的新提交 OID；`noCommit=true`、中止或发生冲突时为 `None`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_commit_oid: Option<String>,
    /// 脱敏后的诊断输出（无诊断时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_output: Option<String>,
}

/// 历史提交 Reset 请求（严格核验 `targetCommitOid`、`expectedHeadOid` 与双版本，写队列内串行执行）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResetCommitRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标提交完整 OID（40/64 位十六进制）
    pub target_commit_oid: String,
    /// 必填：Reset 模式（`Soft` / `Mixed` / `Hard`）
    pub mode: ResetMode,
    /// 必填：用户确认时的预期当前 HEAD 完整 OID（40/64 位十六进制），写锁内复核防漂移
    pub expected_head_oid: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
    /// 写前乐观并发预期 Index 版本号
    pub expected_index_version: u64,
}

/// 历史提交 Reset 响应
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCommitResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// Reset 执行前的原 HEAD 提交 OID
    pub previous_head_oid: String,
    /// Reset 完成后的新 HEAD 提交 OID
    pub new_head_oid: String,
    /// 实际执行的 Reset 模式
    pub mode: ResetMode,
}

/// 独立安全 Force-Push 请求（固定构造 `--force-with-lease=<canonical_remote_ref>:<expected_remote_oid>`）
///
/// 严格独立于已冻结的 M1.1 `PushRequest`，强制绑定唯一已配置远端、唯一有效推送地址、本地源提交 OID 与远端预期 OID。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForcePushWithLeaseRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：已配置的目标远端别名（如 `origin`，严禁路径或 URL）
    pub remote_name: String,
    /// 必填：用户确认时该远端解析出的唯一有效推送地址（写锁内二次核验防多地址与地址漂移）
    pub expected_push_url: String,
    /// 必填：本地源分支短名（如 `main`、`feature/login`，不可携带 `refs/` 前缀或 `:`）
    pub local_branch: String,
    /// 必填：用户确认时本地源分支指向的完整提交 OID（40/64 位非全零十六进制，临写前复核并直接作为固定推送源）
    pub expected_local_oid: String,
    /// 必填：目标远端分支完整引用（仅允许 `refs/heads/<branch>`，严禁非 `refs/heads/` 目标或通配符）
    pub remote_ref: String,
    /// 必填：用户确认时远端目标引用的预期完整提交 OID（40/64 位非全零十六进制，绝不可为空、省略或全零）
    pub expected_remote_oid: String,
    /// 远程同步认证模式（复用 M1.1 `SyncAuthMode`）
    pub auth_mode: SyncAuthMode,
    /// 本次同步写操作的唯一追踪标识（支持 `operation.cancel:<operationId>` 取消，禁止首尾空白）
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}
