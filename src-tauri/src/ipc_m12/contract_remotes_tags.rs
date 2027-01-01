//! M1.2（Wave 4A：12D.1 / 12D.2 / 12E.1）Remotes 与 Tags 读写及同步管理的 IPC 契约 DTO
//!
//! 覆盖 c08（Remotes 管理）、c09（Tags 管理与同步）及 Q12 安全映射约束，严格独立于已冻结的 M1.1 `PushRequest`。

use super::{Deserialize, RepoSnapshot, Serialize, SyncAuthMode};
use crate::ipc::RefTreeSnapshot;
use serde::de::{self, Deserializer, MapAccess, Visitor};
use std::fmt;

/// 辅助函数：供 Serde 在布尔值为 `false` 时省略可选诊断标记
fn is_false(value: &bool) -> bool {
    !*value
}

// ============================================================================
// 模块 A：Remotes 只读查询与串行写操作契约（12D.1 / 12D.2，对应 c08）
// ============================================================================

/// 远端列表只读查询请求（12D.2）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteListRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
}

/// 单条远端配置 URL 条目元数据（保留配置来源、脱敏展示值与稳定不可逆条目标识，W4A-R1-P1-04）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteUrlEntry {
    /// 稳定不可逆条目标识（64 位小写十六进制 SHA-256，绑定来源、顺序与原始值，绝不回传明文凭据）
    pub entry_id: String,
    /// 脱敏后的配置展示 URL
    pub display_url: String,
    /// 该条配置原始值是否包含并已脱敏嵌入凭据或敏感查询参数
    #[serde(default)]
    pub has_redacted_credentials: bool,
    /// 配置来源层级（如 `local`、`included`、`worktree`、`global`、`system`、`command`）
    pub source_scope: String,
    /// 是否允许通过当前仓库本地配置直接编辑（仅直接定义在当前仓库主 `.git/config` 内且非 include/外部来源为 `true`）
    pub editable: bool,
}

/// 单个已配置远端的只读元数据快照（12D.2）
///
/// 安全说明：
/// - `fetch_urls` 与 `push_urls` 分别反映 Git 实际生效的脱敏 Fetch/Push URL 列表（含 `insteadOf` / `pushInsteadOf` 重写结果），
///   `push_url_inherited` 独立表示是否存在显式 `remote.<name>.pushurl`；
/// - `fetch_url_entries` 与 `push_url_entries` 保留各配置条目的来源、可编辑性与稳定 `entry_id`，供多值编辑精确唯一定位；
/// - `config_fingerprint` 为覆盖 URL 顺序、显式继承状态、refspec、关联分支与 tracking 状态的不可逆 SHA-256 指纹。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteEntry {
    /// 远端别名（如 `origin`、`upstream`）
    pub name: String,
    /// 按 Git 配置顺序保留的脱敏有效 Fetch URL 列表（支持多值 `remote.<name>.url` 与 `insteadOf`）
    pub fetch_urls: Vec<String>,
    /// 按 Git 配置顺序保留的脱敏有效 Push URL 列表（含显式 `pushurl` 与 `pushInsteadOf` 重写结果）
    pub push_urls: Vec<String>,
    /// Push URL 是否继承自 Fetch URL（`true` 表示未配置显式 `remote.<name>.pushurl`）
    pub push_url_inherited: bool,
    /// 原始 Fetch/Push URL 中是否包含并已脱敏嵌入凭据或敏感查询参数
    #[serde(default)]
    pub has_redacted_credentials: bool,
    /// 配置来源与稳定条目标识列表（对应 `remote.<name>.url` 生效条目）
    #[serde(default)]
    pub fetch_url_entries: Vec<RemoteUrlEntry>,
    /// 配置来源与稳定条目标识列表（对应显式 `remote.<name>.pushurl` 生效条目；继承时为空）
    #[serde(default)]
    pub push_url_entries: Vec<RemoteUrlEntry>,
    /// 不可逆配置与影响范围指纹（64 位小写十六进制 SHA-256，W4A-R1-P1-01）
    pub config_fingerprint: String,
    /// 当前属于该远端的本地远端追踪分支列表（按有效 fetch refspec 归属，`refs/remotes/` 去前缀，已排除符号引用）
    pub tracking_branches: Vec<String>,
    /// 当前将 `branch.<local>.remote` 指向该远端的本地分支短名列表（供重命名/删除前展示影响范围）
    pub upstream_local_branches: Vec<String>,
}

/// 远端列表只读查询响应（12D.2）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteListResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 与本次读取一致的仓库状态版本号
    pub state_version: u64,
    /// 当前仓库已配置的全部远端条目
    pub remotes: Vec<RemoteEntry>,
}

/// 新增远端请求（12D.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteAddRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待新增远端别名（严禁重名、空白、控制字符及 `-` 开头）
    pub name: String,
    /// 必填 Fetch URL（禁止嵌入明文凭据或 HTTP(S) 用户信息）
    pub fetch_url: String,
    /// 可选显式初始 Push URL（`None` 表示继承 `fetch_url`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_url: Option<String>,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 编辑远端 Fetch URL / Push URL 或恢复 Push URL 继承请求（12D.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteSetUrlRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 目标已配置远端别名
    pub name: String,
    /// 可选：新的 Fetch URL（`Some` 时更新 Fetch URL）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_url: Option<String>,
    /// 可选：新的显式 Push URL（与 `reset_push_url_to_inherited = true` 互斥）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_url: Option<String>,
    /// 可选：是否清除显式 `remote.<name>.pushurl` 以恢复继承 Fetch URL（与 `push_url` 互斥，默认 `false`）
    #[serde(default)]
    pub reset_push_url_to_inherited: bool,
    /// 必填：写前乐观并发核对的远端配置与影响范围指纹（64 位十六进制 SHA-256，W4A-R1-P1-01）
    pub expected_config_fingerprint: String,
    /// 可选：多值 Fetch URL 场景下唯一定位待编辑条目的稳定 `entryId`（W4A-R1-P1-04）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_fetch_url_entry_id: Option<String>,
    /// 可选：多值 Push URL 场景下唯一定位待编辑条目的稳定 `entryId`（W4A-R1-P1-04）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_push_url_entry_id: Option<String>,
    /// 可选：写前乐观并发核对的预期当前 Fetch URL
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_fetch_url: Option<String>,
    /// 可选：写前乐观并发核对的预期当前有效 Push URL
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_push_url: Option<String>,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 重命名远端请求（12D.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteRenameRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待重命名的已存在远端别名
    pub old_name: String,
    /// 目标新远端别名（不得与旧名或已有远端重名）
    pub new_name: String,
    /// 必填：写前乐观并发核对的远端配置与影响范围指纹（64 位十六进制 SHA-256，W4A-R1-P1-01）
    pub expected_config_fingerprint: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 删除本地远端配置请求（12D.1，仅删本地配置与 `refs/remotes/<name>/*`，绝不触碰远端实体）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemoteDeleteRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待删除的已存在远端别名
    pub name: String,
    /// 必填：写前乐观并发核对的远端配置与影响范围指纹（64 位十六进制 SHA-256，W4A-R1-P1-01）
    pub expected_config_fingerprint: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 远端本地配置变更（Add / SetUrl / Rename / Delete）统一响应（12D.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteMutationResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 写后强制重读的最新远端列表（写后专项元数据刷新失败时为空且 `refresh_failed = true`）
    pub remotes: Vec<RemoteEntry>,
    /// 本次生效的目标远端名（重命名时为新名，删除时为被删远端名）
    pub affected_remote_name: String,
    /// 仅重命名时返回原远端名
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_remote_name: Option<String>,
    /// 删除远端时通过写前后真实引用差异计算出的被清理远端追踪分支列表
    #[serde(default)]
    pub removed_tracking_branches: Vec<String>,
    /// 重命名时同步更新 upstream 或删除时失去 upstream 的本地分支短名列表
    #[serde(default)]
    pub affected_upstream_branches: Vec<String>,
    /// 脱敏诊断输出
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic_output: Option<String>,
    /// 写入已成功但写后专项元数据刷新失败时的标记（禁止把已确定的写入结论报成写入失败，W4A-R1-P1-07）
    #[serde(default, skip_serializing_if = "is_false")]
    pub refresh_failed: bool,
    /// 写后刷新失败的脱敏错误说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

/// 清理指定远端失效远端追踪分支请求（12D.1 / Q12：严格仅清理指定远端失效 tracking refs，绝不删标签或碰其他远端）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RemotePruneRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 目标已配置远端别名
    pub name: String,
    /// 必填：写前乐观并发核对的远端配置与影响范围指纹（64 位十六进制 SHA-256，W4A-R1-P1-01）
    pub expected_config_fingerprint: String,
    /// 远端同步认证模式（复用 M1.1 `SyncAuthMode`）
    pub auth_mode: SyncAuthMode,
    /// 本次同步写操作的唯一追踪标识（支持 `operation.cancel:<operationId>` 取消）
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 远端 Prune 响应（12D.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePruneResponse {
    /// 本次操作的唯一追踪标识
    pub operation_id: String,
    /// 被执行清理的远端别名
    pub remote_name: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 写锁内对齐同版本的最新引用树快照
    pub refs: RefTreeSnapshot,
    /// 写后最新远端列表（元数据复读失败时为空并配合 `refresh_failed = true`）
    pub remotes: Vec<RemoteEntry>,
    /// 本次实际清理掉的失效远端追踪分支短名列表（如 `origin/stale`；复读失败时为空且 `pruned_tracking_branches_unknown = true`）
    pub pruned_tracking_branches: Vec<String>,
    /// 写后元数据复读失败导致清理明细未知时的显式标记（禁止误报全部清理，W4A-R1-P1-07）
    #[serde(default, skip_serializing_if = "is_false")]
    pub pruned_tracking_branches_unknown: bool,
    /// 脱敏后的诊断输出
    pub diagnostic_output: String,
    /// 写入已成功但写后刷新失败时的标记
    #[serde(default, skip_serializing_if = "is_false")]
    pub refresh_failed: bool,
    /// 写后刷新失败的脱敏错误说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

// ============================================================================
// 模块 B：Tags 只读元数据、本地创建/删除与远端推送/删除契约（12D.2 / 12E.1，对应 c06 / c09）
// ============================================================================

/// 标签类型枚举（区分轻量标签与附注标签）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum TagKind {
    /// 轻量标签（引用直接指向目标对象，无独立 tag 对象与附注说明）
    Lightweight,
    /// 附注标签（独立 tag 对象，含 tagger 元数据、说明与可选 GPG/SSH 签名）
    Annotated,
}

/// 标签签名核验状态枚举（兼容 GPG 与 SSH 签名）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum TagSignatureStatus {
    /// 未签名（轻量标签，或不含签名块的附注标签）
    Unsigned,
    /// 签名有效且签名密钥受信任
    SignedValid,
    /// 签名校验失败或标签内容已被篡改
    SignedInvalid,
    /// 签名密码学匹配但密钥未完全受信任、已过期或已吊销
    SignedUntrusted,
    /// 找不到签名公钥或未配置 `gpg.ssh.allowedSignersFile` 导致无法核验
    SignedUnknownKey,
    /// 检测到签名载荷但本次查询未执行深度只读核验（`verifySignatures = false`）
    Unverified,
}

/// 标签列表只读查询请求（12D.2）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagListRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 是否对含签名块的附注标签执行非交互只读 `git verify-tag` 核验（默认 `false`）
    #[serde(default)]
    pub verify_signatures: bool,
}

/// 单条标签完整元数据 DTO（12D.2）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagEntry {
    /// 标签短名（如 `v1.0.0`，不含 `refs/tags/` 前缀）
    pub name: String,
    /// 标签完整引用名（`refs/tags/<name>`）
    pub full_name: String,
    /// 标签类型（`Lightweight` / `Annotated`）
    pub kind: TagKind,
    /// 标签引用直接指向的对象 OID（附注标签为最外层 tag 对象 OID，轻量标签等于 `target_oid`）
    pub object_oid: String,
    /// 完整解引用嵌套 tag 后的最终目标对象 OID（例如目标提交/树/blob OID）
    pub target_oid: String,
    /// 完整解引用后的最终目标对象类型（如 `commit`、`tree`、`blob`）
    pub target_type: String,
    /// 附注标签的创建者姓名（轻量标签为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagger_name: Option<String>,
    /// 附注标签的创建者邮箱（轻量标签为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagger_email: Option<String>,
    /// 附注标签的创建时间戳毫秒（轻量标签为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tagger_timestamp_ms: Option<i64>,
    /// 附注标签首行主题（轻量标签为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// 附注标签完整说明正文（不含签名块，保留多行与特殊字符；轻量标签为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 标签签名状态
    pub signature_status: TagSignatureStatus,
    /// 脱敏后的签名摘要或核验详情
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_detail: Option<String>,
}

/// 标签列表只读查询响应（12D.2）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagListResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 与本次读取一致的仓库状态版本号
    pub state_version: u64,
    /// 当前仓库 `refs/tags/*` 全部标签元数据列表
    pub tags: Vec<TagEntry>,
}

/// 创建本地标签请求（12E.1：支持轻量、附注与 GPG/SSH 签名附注标签，严禁静默覆盖重名标签，强绑定目标 OID）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagCreateRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待创建的标签短名（严禁 `refs/` 前缀、`-` 开头及非法字符）
    pub name: String,
    /// 目标引用或提交 OID（如 `HEAD`、历史提交完整 OID 或 `refs/heads/main`）
    pub target_ref: String,
    /// 必填：确认时绑定的目标对象完整 OID（40/64 位非全零十六进制，写锁内复核一致否则返回 `StaleState`，W4A-R1-P1-08）
    pub expected_target_oid: String,
    /// 标签类型（`Lightweight` / `Annotated`）
    pub kind: TagKind,
    /// 附注说明（`Annotated` 必填非空，`Lightweight` 必须省略或为 `None`；经 stdin `-F -` 传递保留换行与特殊字符）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// 是否签名（为 `true` 时 `kind` 必须为 `Annotated`；为 `false` 时显式传 `--no-sign` 防止 `tag.gpgSign=true` 触发默认签名）
    #[serde(default)]
    pub sign: bool,
    /// 可选：显式指定签名密钥（对应 `-u <key>`，仅当 `sign = true` 时允许提供）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 创建本地标签响应（12E.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagCreateResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 新建标签的短名（即使写后元数据复读失败也保留已确认创建的标签名）
    pub created_tag_name: String,
    /// 新建标签的完整元数据（仅当写后专项元数据复读失败时为 `None` 且 `refresh_failed = true`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_tag: Option<TagEntry>,
    /// 写入已成功但写后专项元数据刷新失败时的标记（W4A-R1-P1-07）
    #[serde(default, skip_serializing_if = "is_false")]
    pub refresh_failed: bool,
    /// 写后刷新失败的脱敏错误说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

/// 删除本地标签请求（12E.1：严格仅删除本地 `refs/tags/<name>`，强制走 `update-ref --no-deref -d` 原子比较删除，绝不触碰远端或同名分支）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagDeleteLocalRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 待删除的本地标签短名
    pub name: String,
    /// 必填：预期标签对象 OID（经 `git update-ref --no-deref -d refs/tags/<name> <expectedObjectOid>` 原子比较删除，W4A-R1-P1-08）
    pub expected_object_oid: String,
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 删除本地标签响应（12E.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagDeleteLocalResponse {
    /// 本次写操作的唯一追踪标识
    pub operation_id: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 已删除的标签短名
    pub deleted_tag_name: String,
    /// 删除前该标签指向的对象 OID
    pub deleted_object_oid: String,
}

/// 推送标签时逐项绑定的预期标签对象快照（W4A-R1-P1-08）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagPushExpectedRef {
    /// 标签短名（不含 `refs/tags/` 前缀）
    pub tag_name: String,
    /// 确认时本地 `refs/tags/<tagName>` 直接指向的完整对象 OID（40/64 位十六进制非全零）
    pub object_oid: String,
}

/// 标签推送模式枚举（明确区分单个指定标签与全部本地标签 `Push Tags`；自定义严格反序列化杜绝 `kind="all"` 附带 `tagName` 等多余字段，W4A-R1-P1-15）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum TagPushMode {
    /// 推送单个指定本地标签（按确认对象 OID 精确推送至 `refs/tags/<tagName>`）
    Single {
        #[serde(rename = "tagName")]
        tag_name: String,
    },
    /// 推送全部已确认的本地标签快照集合（严禁通配符漂移或夹带任何分支）
    All,
}

impl<'de> Deserialize<'de> for TagPushMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct TagPushModeVisitor;

        impl<'de> Visitor<'de> for TagPushModeVisitor {
            type Value = TagPushMode;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "TagPushMode 对象（{\"kind\":\"single\",\"tagName\":\"...\"} 或 {\"kind\":\"all\"}）",
                )
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut kind: Option<String> = None;
                let mut tag_name: Option<String> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "kind" => {
                            if kind.is_some() {
                                return Err(de::Error::duplicate_field("kind"));
                            }
                            kind = Some(map.next_value()?);
                        }
                        "tagName" => {
                            if tag_name.is_some() {
                                return Err(de::Error::duplicate_field("tagName"));
                            }
                            tag_name = Some(map.next_value()?);
                        }
                        other => {
                            return Err(de::Error::unknown_field(other, &["kind", "tagName"]));
                        }
                    }
                }

                let kind_val = kind.ok_or_else(|| de::Error::missing_field("kind"))?;
                match kind_val.as_str() {
                    "single" => {
                        let tag_name_val =
                            tag_name.ok_or_else(|| de::Error::missing_field("tagName"))?;
                        Ok(TagPushMode::Single {
                            tag_name: tag_name_val,
                        })
                    }
                    "all" => {
                        if tag_name.is_some() {
                            return Err(de::Error::unknown_field("tagName", &["kind"]));
                        }
                        Ok(TagPushMode::All)
                    }
                    other => Err(de::Error::unknown_variant(other, &["single", "all"])),
                }
            }
        }

        deserializer.deserialize_map(TagPushModeVisitor)
    }
}

/// 推送标签到指定远端请求（12E.1：支持单推与 `Push Tags`，强绑定唯一推送地址与确认快照集合，绝不夹带分支、绝不自动强推）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagPushRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标已配置远端别名
    pub remote_name: String,
    /// 必填：已确认的唯一实际推送端点地址（禁止多 pushurl、禁止嵌入明文凭据，W4A-R1-P0-03 / P1-10）
    pub expected_push_url: String,
    /// 推送模式（`Single` / `All`）
    pub mode: TagPushMode,
    /// 必填：确认时绑定的待推送本地标签快照集合（`Single` 须恰含该单条标签；`All` 须与当前仓库全量 `refs/tags/*` 完全一致，W4A-R1-P1-08）
    pub expected_tags: Vec<TagPushExpectedRef>,
    /// 远端同步认证模式
    pub auth_mode: SyncAuthMode,
    /// 本次同步写操作的唯一追踪标识（支持 `operation.cancel:<operationId>` 取消）
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 单个远端标签推送或删除的逐 ref 结果状态
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum TagPushRefStatus {
    /// 远端新建标签成功
    Created,
    /// 远端更新标签成功
    Updated,
    /// 远端删除标签成功
    Deleted,
    /// 远端标签已是最新状态
    UpToDate,
    /// 远端拒绝（如标签已存在冲突或远端策略拒绝，绝不自动强推）
    Rejected,
    /// 其他推送或删除失败
    Failed,
    /// porcelain 回执缺失、重复、目标异常或流截断导致结果无法确认（绝不合成成功，W4A-R1-P1-09）
    Unknown,
}

/// 单条远端标签同步的逐 ref 反馈记录（严禁隐藏部分成功、部分拒绝或结果未知）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagPushRefResult {
    /// 标签短名
    pub tag_name: String,
    /// 完整远端引用名（`refs/tags/<tagName>`）
    pub remote_ref: String,
    /// 该标签的精确同步结果状态
    pub status: TagPushRefStatus,
    /// 脱敏后的原因、porcelain 摘要或远端核实说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 推送标签响应（12E.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagPushResponse {
    /// 本次操作的唯一追踪标识
    pub operation_id: String,
    /// 目标远端别名
    pub remote_name: String,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 写锁内对齐同版本的最新引用树快照
    pub refs: RefTreeSnapshot,
    /// 逐 ref 推送结果明细（完整呈现成功、已最新、被拒绝、失败与未知项）
    pub ref_results: Vec<TagPushRefResult>,
    /// 是否所有预期目标标签均经完整 porcelain 确认成功或已最新，且无拒绝、失败、未知或异常目标
    pub all_succeeded: bool,
    /// 是否存在任意被拒绝或失败的标签
    pub has_rejected: bool,
    /// 是否存在缺失回执、重复记录、异常目标或输出流截断等结果未知项（W4A-R1-P1-09）
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_unknown: bool,
    /// 脱敏后的诊断输出
    pub diagnostic_output: String,
    /// 写入已成功但写后刷新失败时的标记
    #[serde(default, skip_serializing_if = "is_false")]
    pub refresh_failed: bool,
    /// 写后刷新失败的脱敏错误说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}

/// 默认非交互式认证模式（供只读远端准备命令可选缺省反序列化使用，W4A-R2-P1-05）
fn default_non_interactive_auth_mode() -> SyncAuthMode {
    SyncAuthMode::NonInteractive
}

/// 准备删除指定远端标签的只读探针请求（12E.1 / W4A-R2-P1-05）：
/// 保持 `repo_list_tags` 纯本地离线，按需通过唯一实际推送端点只读查询远端标签对象 OID、解引用目标、配置指纹与当前版本号。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PrepareTagDeleteRemoteRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标已配置远端别名
    pub remote_name: String,
    /// 必填：待删除的远端标签短名
    pub tag_name: String,
    /// 本次只读准备操作的唯一追踪标识（支持 `operation.cancel:<operationId>` 取消）
    pub operation_id: String,
    /// 可选：远端只读探针认证模式（默认 `NonInteractive`，与删除确认流一致）
    #[serde(default = "default_non_interactive_auth_mode")]
    pub auth_mode: SyncAuthMode,
}

/// 准备删除远端标签的只读探针响应（12E.1 / W4A-R2-P1-05）：
/// 直接向 `TagDeleteRemoteRequest` 提供唯一 `pushUrl`、`remoteObjectOid`、`configFingerprint` 与 `stateVersion` 确认锚点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareTagDeleteRemoteResponse {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 本次准备操作的唯一追踪标识
    pub operation_id: String,
    /// 目标远端别名
    pub remote_name: String,
    /// 目标标签短名
    pub tag_name: String,
    /// 完整远端标签引用名（`refs/tags/<tagName>`）
    pub remote_ref: String,
    /// 唯一实际生效推送端点地址（可直接传入 `TagDeleteRemoteRequest.expectedPushUrl`）
    pub push_url: String,
    /// 脱敏展示地址（用于确认弹窗安全展示）
    pub display_push_url: String,
    /// 目标远端上当前是否存在 `refs/tags/<tagName>`
    pub exists_on_remote: bool,
    /// 远端 `refs/tags/<tagName>` 直接指向的对象 OID（不存在时为 `None`；可直接传入 `TagDeleteRemoteRequest.expectedRemoteObjectOid`）
    pub remote_object_oid: Option<String>,
    /// 远端标签解引用后的最终目标对象 OID（附注标签取 `^{}` 尾行，轻量标签等于 `remoteObjectOid`，不存在时为 `None`）
    pub peeled_target_oid: Option<String>,
    /// 纯本地只读探针可识别的目标对象类型（如 `"commit"` / `"tree"` / `"blob"`；对象不在本地对象库或远端不存在时为 `None`）
    pub target_type: Option<String>,
    /// 目标远端当前配置 SHA-256 指纹
    pub config_fingerprint: String,
    /// 准备完成时最新仓库状态版本号（可直接传入 `TagDeleteRemoteRequest.expectedStateVersion`）
    pub state_version: u64,
}

/// 删除指定远端上指定标签请求（12E.1：绑定实际唯一推送端点与远端标签对象 OID，严格条件保护 `:refs/tags/<tagName>`，W4A-R1-P0-03）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TagDeleteRemoteRequest {
    /// 目标仓库唯一标识
    pub repo_id: String,
    /// 必填：目标已配置远端别名
    pub remote_name: String,
    /// 必填：已确认的唯一实际推送端点地址（禁止多 pushurl 与嵌入凭据，W4A-R1-P0-03）
    pub expected_push_url: String,
    /// 必填：待删除的远端标签短名
    pub tag_name: String,
    /// 必填：已确认的远端标签对象 OID（40/64 位非全零十六进制，写前核验且通过 `--force-with-lease` 条件保护，W4A-R1-P0-03）
    pub expected_remote_object_oid: String,
    /// 远端同步认证模式
    pub auth_mode: SyncAuthMode,
    /// 本次同步写操作的唯一追踪标识（支持 `operation.cancel:<operationId>` 取消）
    pub operation_id: String,
    /// 写前乐观并发预期状态版本号
    pub expected_state_version: u64,
}

/// 删除远端标签响应（12E.1）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagDeleteRemoteResponse {
    /// 本次操作的唯一追踪标识
    pub operation_id: String,
    /// 目标远端别名
    pub remote_name: String,
    /// 目标标签短名
    pub tag_name: String,
    /// 完整远端标签引用名（`refs/tags/<tagName>`）
    pub remote_ref: String,
    /// 远端是否经完整 porcelain 回执确认已删除该标签（缺失回执/截断时恒为 `false`）
    pub deleted: bool,
    /// 对应的逐 ref 远端反馈结果
    pub ref_result: TagPushRefResult,
    /// 写后强制重扫发布的最新仓库快照
    pub snapshot: RepoSnapshot,
    /// 写锁内对齐同版本的最新引用树快照
    pub refs: RefTreeSnapshot,
    /// 脱敏后的诊断输出
    pub diagnostic_output: String,
    /// 写入已成功但写后刷新失败时的标记
    #[serde(default, skip_serializing_if = "is_false")]
    pub refresh_failed: bool,
    /// 写后刷新失败的脱敏错误说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_error: Option<String>,
}
