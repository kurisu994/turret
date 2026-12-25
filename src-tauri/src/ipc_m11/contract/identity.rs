//! M1.1 单仓身份配置契约（严格白名单：`user.name` / `user.email` / `commit.gpgSign`）

use super::{AppError, Deserialize, Serialize};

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
