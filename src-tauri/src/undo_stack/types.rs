//! 进程内存撤销栈内部快照数据结构与精确内存字节统计（P0-01~P0-11 / P1-01~P1-14）

use std::collections::HashMap;
use std::fs::Permissions;
use std::path::PathBuf;

use crate::git::reader::{CE_INTENT_TO_ADD_FLAG, CE_SKIP_WORKTREE_FLAG, CE_VALID_FLAG};
use crate::ipc::{UndoActionKind, UndoEntrySummary, UndoExternalChangeItem, UndoPreviewScopeItem};
use crate::repo_manager::RepoPhysicalIdentity;

/// 精确探测单个完整引用时的三态结果（严禁吞错为 `Missing`，P0-04 / P0-07）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExactRefState {
    /// 经严格校验确凿不存在
    Missing,
    /// 直接指向有效提交 OID
    Direct(String),
    /// 符号引用（指向另一目标引用）
    Symbolic(String),
}

impl ExactRefState {
    /// 返回用于指纹令牌计算的确定性编码
    pub(crate) fn fingerprint_token(&self) -> String {
        match self {
            Self::Missing => "missing".to_string(),
            Self::Direct(oid) => format!("direct:{oid}"),
            Self::Symbolic(target) => format!("symbolic:{target}"),
        }
    }

    /// 返回面向用户的中文可读描述
    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Missing => "不存在".to_string(),
            Self::Direct(oid) => short_oid(oid).to_string(),
            Self::Symbolic(target) => format!("符号引用 -> {target}"),
        }
    }
}

/// 写前/写后捕获的 HEAD 精确状态（显式区分 Unborn / 本地分支 / 分离头）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CapturedHeadState {
    /// 仓库尚未有提交，HEAD 为指向不存在分支的符号引用（如 `refs/heads/main`）
    Unborn { branch_ref: String },
    /// HEAD 指向本地分支且已存在提交 OID
    Branch {
        branch_ref: String,
        short_name: String,
        oid: String,
    },
    /// HEAD 处于分离头状态，直接指向提交 OID
    Detached { oid: String },
}

impl CapturedHeadState {
    /// 返回用于预览与诊断的人类可读描述
    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Unborn { branch_ref } => {
                let short = branch_ref.strip_prefix("refs/heads/").unwrap_or(branch_ref);
                format!("{short}（尚无提交 / Unborn）")
            }
            Self::Branch {
                short_name, oid, ..
            } => format!("{short_name} @ {}", short_oid(oid)),
            Self::Detached { oid } => format!("分离头 @ {}", short_oid(oid)),
        }
    }

    /// 返回当前 HEAD 对应的提交 OID（Unborn 时为 `None`）
    pub(crate) fn oid(&self) -> Option<&str> {
        match self {
            Self::Unborn { .. } => None,
            Self::Branch { oid, .. } | Self::Detached { oid } => Some(oid.as_str()),
        }
    }

    /// 若 HEAD 附着在某个本地分支（含 Unborn），返回完整引用名
    pub(crate) fn branch_ref(&self) -> Option<&str> {
        match self {
            Self::Unborn { branch_ref } | Self::Branch { branch_ref, .. } => {
                Some(branch_ref.as_str())
            }
            Self::Detached { .. } => None,
        }
    }

    /// 返回规范化指纹编码字符串
    pub(crate) fn fingerprint_token(&self) -> String {
        match self {
            Self::Unborn { branch_ref } => format!("unborn:{branch_ref}"),
            Self::Branch {
                branch_ref, oid, ..
            } => format!("branch:{branch_ref}:{oid}"),
            Self::Detached { oid } => format!("detached:{oid}"),
        }
    }

    /// 计算精确内存占用字节数
    pub(crate) fn exact_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::Unborn { branch_ref } => base.saturating_add(branch_ref.len()),
            Self::Branch {
                branch_ref,
                short_name,
                oid,
            } => base
                .saturating_add(branch_ref.len())
                .saturating_add(short_name.len())
                .saturating_add(oid.len()),
            Self::Detached { oid } => base.saturating_add(oid.len()),
        }
    }
}

/// 单条权威 Index 条目（保留完整 `ce_flags` 语义位：`assume-unchanged`、`intent-to-add`、`skip-worktree`，P1-03）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedIndexEntry {
    pub(crate) raw_path: Vec<u8>,
    pub(crate) stage: u8,
    pub(crate) mode: u32,
    pub(crate) blob_oid: String,
    pub(crate) semantic_flags: u32,
}

impl CapturedIndexEntry {
    pub(crate) fn is_intent_to_add(&self) -> bool {
        (self.semantic_flags & CE_INTENT_TO_ADD_FLAG) != 0
    }

    pub(crate) fn is_assume_unchanged(&self) -> bool {
        (self.semantic_flags & CE_VALID_FLAG) != 0
    }

    pub(crate) fn is_skip_worktree(&self) -> bool {
        (self.semantic_flags & CE_SKIP_WORKTREE_FLAG) != 0
    }

    pub(crate) fn is_gitlink(&self) -> bool {
        self.mode == 0o160000
    }

    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.raw_path.len())
            .saturating_add(self.blob_oid.len())
    }
}

/// 捕获的完整权威 Index 快照（含扩展标志语义指纹与有序条目表，P0-03 / P1-03 / P1-11）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedIndexSnapshot {
    /// 按 `(raw_path, stage)` 有序排列的全部 Index 条目
    pub(crate) entries: Vec<CapturedIndexEntry>,
    /// 覆盖全部条目 `(raw_path, stage, mode, blob_oid, semantic_flags)` 的 64 位小写 SHA-256 指纹
    pub(crate) sha256_hex: String,
    /// Index 条目数量（用于预览展示）
    pub(crate) entry_count: usize,
}

impl CapturedIndexSnapshot {
    pub(crate) fn exact_bytes(&self) -> usize {
        let entries_bytes = self
            .entries
            .iter()
            .fold(0usize, |acc, e| acc.saturating_add(e.exact_bytes()));
        std::mem::size_of::<Self>()
            .saturating_add(self.sha256_hex.len())
            .saturating_add(entries_bytes)
    }
}

/// 本地分支配置节中的单条有序配置键值（支持多值键、description、pushRemote 等完整无损恢复，P1-05）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedBranchConfigEntry {
    pub(crate) key: String,
    pub(crate) value: Option<String>,
}

impl CapturedBranchConfigEntry {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.key.len())
            .saturating_add(self.value.as_ref().map_or(0, String::len))
    }

    /// 返回经安全键白名单与凭据 URL 脱敏的预览展示文本（绝不向 IPC 返回明文自定义凭据、含密码 URL 或原始自由文本，R2-20 / R3-14）
    pub(crate) fn sanitized_display_pair(&self) -> String {
        let Some(raw_val) = self.value.as_deref() else {
            return self.key.clone();
        };
        let var_name = self
            .key
            .rsplit_once('.')
            .map(|(_, var)| var)
            .unwrap_or(self.key.as_str())
            .to_ascii_lowercase();

        match var_name.as_str() {
            "remote" | "merge" | "pushremote" | "rebase" | "autosetupmerge"
            | "autosetuprebase" => {
                // R3-14：一旦 URL 凭据检测器判定整值或任意分词含内嵌凭据/敏感查询参数，直接整值隐藏，
                // 绝不回落至通用诊断文本脱敏以免因标点边界差异（如 `,`、`)`、`]` 等）漏脱密码原文
                let (url_safe, had_creds) =
                    crate::git::reader::sanitize_remote_url_for_display(raw_val);
                let any_token_has_creds = had_creds
                    || raw_val
                        .split_whitespace()
                        .any(crate::ipc_m12::push_url_contains_embedded_credentials);
                if any_token_has_creds {
                    return format!("{}=<已脱敏>", self.key);
                }
                let safe = crate::ipc::sanitize_diagnostic(&url_safe);
                if safe != raw_val {
                    return format!("{}=<已脱敏>", self.key);
                }
                format!("{}={safe}", self.key)
            }
            "description" => {
                // R3-14：自由文本描述仅返回不含原文的安全摘要，原始描述文本仅在 Rust 内存恢复数据中保留
                format!(
                    "{}=<分支描述已脱敏，共 {} 字符>",
                    self.key,
                    raw_val.chars().count()
                )
            }
            _ => format!("{}=<已脱敏>", self.key),
        }
    }
}

/// 单个 Stash 栈条目身份与消息（用于保存并精确还原 Stash 顺序，P1-06）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CapturedStashEntry {
    pub(crate) oid: String,
    pub(crate) message: String,
}

impl CapturedStashEntry {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.oid.len())
            .saturating_add(self.message.len())
    }
}

/// 冲突解决后提交对应的合并状态文件上下文（撤销该提交时无损重建 `.git/MERGE_*`，防止再次提交变成单亲提交，P1-04）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MergeResolutionContext {
    pub(crate) merge_head_bytes: Vec<u8>,
    pub(crate) merge_mode_bytes: Option<Vec<u8>>,
    pub(crate) merge_msg_bytes: Option<Vec<u8>>,
}

impl MergeResolutionContext {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.merge_head_bytes.len())
            .saturating_add(self.merge_mode_bytes.as_ref().map_or(0, Vec::len))
            .saturating_add(self.merge_msg_bytes.as_ref().map_or(0, Vec::len))
    }
}

/// 未跟踪目录内单个常规文件的精确内容与元数据快照（P0-10 / P1-10）
#[derive(Debug, Clone)]
pub(crate) struct CapturedDirChildFile {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) content: Vec<u8>,
    pub(crate) permissions_mode: u32,
    pub(crate) permissions: Permissions,
    pub(crate) xattrs: Vec<(Vec<u8>, Vec<u8>)>,
    pub(crate) acl: Option<Vec<u8>>,
}

impl CapturedDirChildFile {
    pub(crate) fn exact_bytes(&self) -> usize {
        let xattrs_bytes = self.xattrs.iter().fold(0usize, |acc, (k, v)| {
            acc.saturating_add(k.len())
                .saturating_add(v.len())
                .saturating_add(std::mem::size_of::<(Vec<u8>, Vec<u8>)>())
        });
        std::mem::size_of::<Self>()
            .saturating_add(self.raw_path_bytes.len())
            .saturating_add(self.content.len())
            .saturating_add(xattrs_bytes)
            .saturating_add(self.acl.as_ref().map_or(0, Vec::len))
    }
}

/// 未跟踪目录内的子目录节点（含空子目录与精确目录权限，P1-10）
#[derive(Debug, Clone)]
pub(crate) struct CapturedDirSubdir {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) permissions_mode: u32,
    pub(crate) permissions: Permissions,
}

impl CapturedDirSubdir {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(self.raw_path_bytes.len())
    }
}

/// 未跟踪目录内的符号链接节点（P1-10）
#[derive(Debug, Clone)]
pub(crate) struct CapturedDirChildSymlink {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) target: PathBuf,
    pub(crate) target_is_dir: bool,
}

impl CapturedDirChildSymlink {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.raw_path_bytes.len())
            .saturating_add(self.target.as_os_str().as_encoded_bytes().len())
    }
}

/// 工作区单条路径在写前的精确可恢复状态（支持缺失、常规文件、符号链接与含空子目录/链接的未跟踪目录，P0-10 / P1-10）
#[derive(Debug, Clone)]
pub(crate) enum CapturedWorktreeEntryState {
    /// 写前工作区该路径不存在
    Missing,
    /// 写前为常规文件，保存精确字节、哈希、完整权限、扩展属性与文件级 ACL
    RegularFile {
        content: Vec<u8>,
        content_sha256: String,
        permissions_mode: u32,
        permissions: Permissions,
        xattrs: Vec<(Vec<u8>, Vec<u8>)>,
        acl: Option<Vec<u8>>,
        acl_sha256: Option<String>,
    },
    /// 写前为符号链接，保存精确链接目标与目标目录属性
    Symlink {
        target: PathBuf,
        target_is_dir: bool,
        target_sha256: String,
    },
    /// 写前为未跟踪目录，递归保存全部空子目录、子文件、子符号链接与目录权限
    UntrackedDirectory {
        root_permissions_mode: u32,
        root_permissions: Permissions,
        subdirs: Vec<CapturedDirSubdir>,
        files: Vec<CapturedDirChildFile>,
        symlinks: Vec<CapturedDirChildSymlink>,
        entries_sha256: String,
    },
}

impl CapturedWorktreeEntryState {
    /// 精确统计该状态对象持有的内存字节数（P1-11）
    pub(crate) fn exact_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::Missing => base,
            Self::RegularFile {
                content,
                content_sha256,
                xattrs,
                acl,
                acl_sha256,
                ..
            } => {
                let xattrs_bytes = xattrs.iter().fold(0usize, |acc, (k, v)| {
                    acc.saturating_add(k.len())
                        .saturating_add(v.len())
                        .saturating_add(std::mem::size_of::<(Vec<u8>, Vec<u8>)>())
                });
                base.saturating_add(content.len())
                    .saturating_add(content_sha256.len())
                    .saturating_add(xattrs_bytes)
                    .saturating_add(acl.as_ref().map_or(0, Vec::len))
                    .saturating_add(acl_sha256.as_ref().map_or(0, String::len))
            }
            Self::Symlink {
                target,
                target_sha256,
                ..
            } => base
                .saturating_add(target.as_os_str().as_encoded_bytes().len())
                .saturating_add(target_sha256.len()),
            Self::UntrackedDirectory {
                subdirs,
                files,
                symlinks,
                entries_sha256,
                ..
            } => {
                let subdirs_bytes = subdirs
                    .iter()
                    .fold(0usize, |acc, d| acc.saturating_add(d.exact_bytes()));
                let files_bytes = files
                    .iter()
                    .fold(0usize, |acc, f| acc.saturating_add(f.exact_bytes()));
                let links_bytes = symlinks
                    .iter()
                    .fold(0usize, |acc, l| acc.saturating_add(l.exact_bytes()));
                base.saturating_add(subdirs_bytes)
                    .saturating_add(files_bytes)
                    .saturating_add(links_bytes)
                    .saturating_add(entries_sha256.len())
            }
        }
    }

    /// 返回面向用户的中文预览描述
    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Missing => "不存在（已删除）".to_string(),
            Self::RegularFile {
                content,
                content_sha256,
                permissions_mode,
                ..
            } => {
                let short_hash = &content_sha256[..content_sha256.len().min(12)];
                format!(
                    "文件（{} 字节，权限 {:04o}，#{short_hash}）",
                    content.len(),
                    permissions_mode
                )
            }
            Self::Symlink { target_sha256, .. } => {
                let short_hash = &target_sha256[..target_sha256.len().min(12)];
                format!("符号链接（#{short_hash}）")
            }
            Self::UntrackedDirectory {
                subdirs,
                files,
                symlinks,
                entries_sha256,
                ..
            } => {
                let short_hash = &entries_sha256[..entries_sha256.len().min(12)];
                format!(
                    "目录（{} 个文件，{} 个子目录，{} 个链接，#{short_hash}）",
                    files.len(),
                    subdirs.len(),
                    symlinks.len()
                )
            }
        }
    }
}

/// 工作区单条路径的轻量精确指纹（包含内容、类型、完整权限位、xattr 与 ACL 摘要，P0-10）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CapturedWorktreeEntryFingerprint {
    Missing,
    RegularFile {
        byte_len: u64,
        content_sha256: String,
        permissions_mode: u32,
        xattrs_digest: [u8; 32],
        acl_sha256: Option<String>,
    },
    Symlink {
        target_sha256: String,
        xattrs_digest: [u8; 32],
    },
    Directory {
        entries_sha256: String,
        permissions_mode: u32,
    },
}

impl CapturedWorktreeEntryFingerprint {
    pub(crate) fn exact_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::Missing => base,
            Self::RegularFile {
                content_sha256,
                acl_sha256,
                ..
            } => base
                .saturating_add(content_sha256.len())
                .saturating_add(acl_sha256.as_ref().map_or(0, String::len)),
            Self::Symlink { target_sha256, .. } => base.saturating_add(target_sha256.len()),
            Self::Directory { entries_sha256, .. } => base.saturating_add(entries_sha256.len()),
        }
    }

    pub(crate) fn is_directory(&self) -> bool {
        matches!(self, Self::Directory { .. })
    }

    pub(crate) fn display_label(&self) -> String {
        match self {
            Self::Missing => "不存在".to_string(),
            Self::RegularFile {
                byte_len,
                content_sha256,
                permissions_mode,
                ..
            } => {
                let short_hash = &content_sha256[..content_sha256.len().min(12)];
                format!("文件（{byte_len} 字节，权限 {permissions_mode:04o}，#{short_hash}）")
            }
            Self::Symlink { target_sha256, .. } => {
                let short_hash = &target_sha256[..target_sha256.len().min(12)];
                format!("符号链接（#{short_hash}）")
            }
            Self::Directory {
                entries_sha256,
                permissions_mode,
            } => {
                let short_hash = &entries_sha256[..entries_sha256.len().min(12)];
                format!("目录（权限 {permissions_mode:04o}，#{short_hash}）")
            }
        }
    }

    pub(crate) fn fingerprint_token(&self) -> String {
        match self {
            Self::Missing => "missing".to_string(),
            Self::RegularFile {
                byte_len,
                content_sha256,
                permissions_mode,
                xattrs_digest,
                acl_sha256,
            } => {
                let x_hex = encode_hex_32(xattrs_digest);
                let acl_tok = acl_sha256.as_deref().unwrap_or("none");
                format!("file:{byte_len}:{permissions_mode:o}:{content_sha256}:{x_hex}:{acl_tok}")
            }
            Self::Symlink {
                target_sha256,
                xattrs_digest,
            } => {
                let x_hex = encode_hex_32(xattrs_digest);
                format!("symlink:{target_sha256}:{x_hex}")
            }
            Self::Directory {
                entries_sha256,
                permissions_mode,
            } => format!("dir:{permissions_mode:o}:{entries_sha256}"),
        }
    }
}

/// 单条工作区路径的完整撤销恢复记录（写前可恢复字节 + 写后预期指纹）
#[derive(Debug, Clone)]
pub(crate) struct CapturedFileUndoItem {
    pub(crate) repo_path: String,
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) display_path: String,
    pub(crate) is_tracked: bool,
    pub(crate) pre_state: CapturedWorktreeEntryState,
    pub(crate) post_fingerprint: CapturedWorktreeEntryFingerprint,
    pub(crate) trashed_path: Option<String>,
}

impl CapturedFileUndoItem {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.repo_path.len())
            .saturating_add(self.raw_path_bytes.len())
            .saturating_add(self.display_path.len())
            .saturating_add(self.pre_state.exact_bytes())
            .saturating_add(self.post_fingerprint.exact_bytes())
            .saturating_add(self.trashed_path.as_ref().map_or(0, String::len))
    }
}

/// 合并操作影响的单个工作区路径恢复计划（精准区分合并前既有本地脏改动与合并引入的树变更，P0-02）
#[derive(Debug, Clone)]
pub(crate) enum MergePathRestorePlan {
    /// 合并前该路径已存在本地工作区修改且合并未改动该工作区内容：撤销时完整保留工作区文件不动
    PreservePreExistingWorktree {
        post_fingerprint: CapturedWorktreeEntryFingerprint,
    },
    /// 合并前该路径存在本地修改且合并修改了工作区内容：撤销时恢复为合并前捕获的精确工作区状态
    RestoreCapturedState {
        pre_state: CapturedWorktreeEntryState,
        post_fingerprint: CapturedWorktreeEntryFingerprint,
    },
    /// 合并前工作区干净且路径存在于旧提交树：撤销时从合并前提交树还原
    RestoreFromPreTree {
        post_fingerprint: CapturedWorktreeEntryFingerprint,
    },
    /// 合并前不存在（本次合并新增）：撤销时安全移除该文件或链接
    RemoveAddedPath {
        post_fingerprint: CapturedWorktreeEntryFingerprint,
    },
}

impl MergePathRestorePlan {
    pub(crate) fn post_fingerprint(&self) -> &CapturedWorktreeEntryFingerprint {
        match self {
            Self::PreservePreExistingWorktree { post_fingerprint }
            | Self::RestoreCapturedState {
                post_fingerprint, ..
            }
            | Self::RestoreFromPreTree { post_fingerprint }
            | Self::RemoveAddedPath { post_fingerprint } => post_fingerprint,
        }
    }

    pub(crate) fn exact_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::PreservePreExistingWorktree { post_fingerprint }
            | Self::RestoreFromPreTree { post_fingerprint }
            | Self::RemoveAddedPath { post_fingerprint } => {
                base.saturating_add(post_fingerprint.exact_bytes())
            }
            Self::RestoreCapturedState {
                pre_state,
                post_fingerprint,
            } => base
                .saturating_add(pre_state.exact_bytes())
                .saturating_add(post_fingerprint.exact_bytes()),
        }
    }
}

/// 合并操作影响的单个工作区路径记录（用于预览二改与撤销恢复）
#[derive(Debug, Clone)]
pub(crate) struct MergeAffectedPath {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) display_path: String,
    pub(crate) plan: MergePathRestorePlan,
}

impl MergeAffectedPath {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.raw_path_bytes.len())
            .saturating_add(self.display_path.len())
            .saturating_add(self.plan.exact_bytes())
    }
}

/// Checkout 切换分支受影响的工作区路径记录（含 Unborn 检出新增路径、与目标树重合的切前暂存工作区备份与精确内容/权限指纹，P0-01 / P1-13 / R2-18）
#[derive(Debug, Clone)]
pub(crate) struct CheckoutAffectedPath {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) display_path: String,
    pub(crate) existed_in_pre_tree: bool,
    pub(crate) created_from_unborn: bool,
    pub(crate) post_fingerprint: CapturedWorktreeEntryFingerprint,
    /// 若切换前该路径相对原 HEAD 存在暂存差异（例如与目标分支内容重合导致切回时被 Git 覆写为原树版本），保存切前工作区精确状态（R2-18）
    pub(crate) pre_staged_worktree_state: Option<CapturedWorktreeEntryState>,
}

impl CheckoutAffectedPath {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.raw_path_bytes.len())
            .saturating_add(self.display_path.len())
            .saturating_add(self.post_fingerprint.exact_bytes())
            .saturating_add(
                self.pre_staged_worktree_state
                    .as_ref()
                    .map_or(0, CapturedWorktreeEntryState::exact_bytes),
            )
    }
}

/// 工作区轻量路径指纹记录条目
#[derive(Debug, Clone)]
pub(crate) struct WorktreePathFingerprintEntry {
    pub(crate) raw_path_bytes: Vec<u8>,
    pub(crate) display_path: String,
    pub(crate) fingerprint: CapturedWorktreeEntryFingerprint,
}

impl WorktreePathFingerprintEntry {
    pub(crate) fn exact_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(self.raw_path_bytes.len())
            .saturating_add(self.display_path.len())
            .saturating_add(self.fingerprint.exact_bytes())
    }
}

/// 按操作类型区分的精确写前快照与写后预期数据载荷
#[derive(Debug, Clone)]
pub(crate) enum UndoPayload {
    /// 普通提交（含首个 root commit Unborn）、冲突解决提交与 Amend
    CommitOrAmend {
        pre_head: CapturedHeadState,
        pre_index: CapturedIndexSnapshot,
        /// 严格锚定本次确认创建的提交 OID（绝不采用 post-commit Hook 追加的提交，P0-08）
        post_head: CapturedHeadState,
        /// 严格锚定与本次确认提交树匹配的预期写后 Index 摘要（绝不吸收 post-commit Hook 额外暂存，R2-09）
        post_index_sha256: String,
        /// 若提交完成瞬间即观测到 post-commit Hook 额外推进了 HEAD，保留漂移观测供预览警示（P0-08）
        hook_drifted_head: Option<CapturedHeadState>,
        /// 若提交完成瞬间即观测到 post-commit Hook 额外修改了暂存区，保留标记供预览精准说明（R2-09）
        hook_drifted_index: bool,
        /// 冲突解决提交对应的 `.git/MERGE_*` 上下文（P1-04）
        merge_resolution: Option<MergeResolutionContext>,
    },
    /// 合并分支（fast-forward 与普通 merge commit）
    Merge {
        source_ref: String,
        pre_head: CapturedHeadState,
        pre_index: CapturedIndexSnapshot,
        post_head: CapturedHeadState,
        post_index_sha256: String,
        affected_paths: Vec<MergeAffectedPath>,
    },
    /// Reset Soft / Mixed（恢复 HEAD 与 Index，不破坏工作区）
    ResetSoftOrMixed {
        pre_head: CapturedHeadState,
        pre_index: CapturedIndexSnapshot,
        post_head: CapturedHeadState,
        post_index_sha256: String,
    },
    /// Reset Hard（恢复 HEAD、Index、树间差异文件及被清空的未暂存 tracked 改动，严格过滤 160000 gitlink）
    ResetHard {
        pre_head: CapturedHeadState,
        pre_index: CapturedIndexSnapshot,
        post_head: CapturedHeadState,
        post_index_sha256: String,
        /// Reset Hard 后需要从 `pre_index` 重新检出到工作区的非 gitlink 路径
        restore_from_pre_index_paths: Vec<Vec<u8>>,
        /// 仅存在于 `post_index` 而不存在于 `pre_index`、撤销时应从工作区移除的非 gitlink 路径
        remove_only_in_post_index_paths: Vec<Vec<u8>>,
        /// Reset Hard 写前工作区相对 `pre_index` 存在的未暂存修改或删除（精确字节与元数据备份）
        dirty_worktree_files: Vec<CapturedFileUndoItem>,
        /// 所有受 Reset Hard 影响路径的写后工作区指纹（用于检出外部二次修改）
        post_affected_fingerprints: Vec<WorktreePathFingerprintEntry>,
    },
    /// 切换分支 / 检出目标引用（含 Unborn 切出记录与受影响/脏路径内容指纹，P0-01 / P1-13）
    CheckoutBranch {
        pre_head: CapturedHeadState,
        pre_index: CapturedIndexSnapshot,
        post_head: CapturedHeadState,
        post_index_sha256: String,
        affected_paths: Vec<CheckoutAffectedPath>,
        post_dirty_fingerprints: Vec<WorktreePathFingerprintEntry>,
        post_worktree_status_sha256: String,
    },
    /// 删除本地分支（含完整 `branch.<name>.*` 本地配置节与真实写后配置快照，P1-05）
    DeleteBranch {
        branch_name: String,
        full_ref: String,
        deleted_oid: String,
        pre_config_entries: Vec<CapturedBranchConfigEntry>,
        post_config_entries: Vec<CapturedBranchConfigEntry>,
    },
    /// 删除 Stash 条目（含精确原索引位置、写前/写后完整有序条目与 files 后端原始 reflog 字节，R2-01 / R2-02）
    DropStash {
        stash_oid: String,
        stash_message: String,
        dropped_index: usize,
        pre_stash_entries: Vec<CapturedStashEntry>,
        post_stash_entries: Vec<CapturedStashEntry>,
        is_files_backend: bool,
        pre_logs_bytes: Option<Vec<u8>>,
        post_logs_bytes: Option<Vec<u8>>,
    },
    /// 文件 Discard / Hunk Discard / 预留 Line Discard（工作区受影响路径字节与元数据级恢复）
    WorktreeFiles {
        post_head: CapturedHeadState,
        post_index_sha256: String,
        files: Vec<CapturedFileUndoItem>,
    },
}

impl UndoPayload {
    /// 精确统计该载荷在堆和栈上占用的实际字节数，用于可靠的有界内存预算控制（P1-11）
    pub(crate) fn exact_bytes(&self) -> usize {
        let base = std::mem::size_of::<Self>();
        match self {
            Self::CommitOrAmend {
                pre_head,
                pre_index,
                post_head,
                post_index_sha256,
                hook_drifted_head,
                hook_drifted_index: _,
                merge_resolution,
            } => base
                .saturating_add(pre_head.exact_bytes())
                .saturating_add(pre_index.exact_bytes())
                .saturating_add(post_head.exact_bytes())
                .saturating_add(post_index_sha256.len())
                .saturating_add(
                    hook_drifted_head
                        .as_ref()
                        .map_or(0, CapturedHeadState::exact_bytes),
                )
                .saturating_add(
                    merge_resolution
                        .as_ref()
                        .map_or(0, MergeResolutionContext::exact_bytes),
                ),
            Self::Merge {
                source_ref,
                pre_head,
                pre_index,
                post_head,
                post_index_sha256,
                affected_paths,
            } => {
                let paths_bytes = affected_paths
                    .iter()
                    .fold(0usize, |acc, p| acc.saturating_add(p.exact_bytes()));
                base.saturating_add(source_ref.len())
                    .saturating_add(pre_head.exact_bytes())
                    .saturating_add(pre_index.exact_bytes())
                    .saturating_add(post_head.exact_bytes())
                    .saturating_add(post_index_sha256.len())
                    .saturating_add(paths_bytes)
            }
            Self::ResetSoftOrMixed {
                pre_head,
                pre_index,
                post_head,
                post_index_sha256,
            } => base
                .saturating_add(pre_head.exact_bytes())
                .saturating_add(pre_index.exact_bytes())
                .saturating_add(post_head.exact_bytes())
                .saturating_add(post_index_sha256.len()),
            Self::ResetHard {
                pre_head,
                pre_index,
                post_head,
                post_index_sha256,
                restore_from_pre_index_paths,
                remove_only_in_post_index_paths,
                dirty_worktree_files,
                post_affected_fingerprints,
            } => {
                let dirty_bytes = dirty_worktree_files
                    .iter()
                    .fold(0usize, |acc, f| acc.saturating_add(f.exact_bytes()));
                let paths_bytes = restore_from_pre_index_paths
                    .iter()
                    .chain(remove_only_in_post_index_paths.iter())
                    .fold(0usize, |acc, p| {
                        acc.saturating_add(p.len())
                            .saturating_add(std::mem::size_of::<Vec<u8>>())
                    });
                let fp_bytes = post_affected_fingerprints
                    .iter()
                    .fold(0usize, |acc, e| acc.saturating_add(e.exact_bytes()));
                base.saturating_add(pre_head.exact_bytes())
                    .saturating_add(pre_index.exact_bytes())
                    .saturating_add(post_head.exact_bytes())
                    .saturating_add(post_index_sha256.len())
                    .saturating_add(dirty_bytes)
                    .saturating_add(paths_bytes)
                    .saturating_add(fp_bytes)
            }
            Self::CheckoutBranch {
                pre_head,
                pre_index,
                post_head,
                post_index_sha256,
                affected_paths,
                post_dirty_fingerprints,
                post_worktree_status_sha256,
            } => {
                let affected_bytes = affected_paths
                    .iter()
                    .fold(0usize, |acc, p| acc.saturating_add(p.exact_bytes()));
                let dirty_fp_bytes = post_dirty_fingerprints
                    .iter()
                    .fold(0usize, |acc, e| acc.saturating_add(e.exact_bytes()));
                base.saturating_add(pre_head.exact_bytes())
                    .saturating_add(pre_index.exact_bytes())
                    .saturating_add(post_head.exact_bytes())
                    .saturating_add(post_index_sha256.len())
                    .saturating_add(affected_bytes)
                    .saturating_add(dirty_fp_bytes)
                    .saturating_add(post_worktree_status_sha256.len())
            }
            Self::DeleteBranch {
                branch_name,
                full_ref,
                deleted_oid,
                pre_config_entries,
                post_config_entries,
            } => {
                let cfg_bytes = pre_config_entries
                    .iter()
                    .chain(post_config_entries.iter())
                    .fold(0usize, |acc, c| acc.saturating_add(c.exact_bytes()));
                base.saturating_add(branch_name.len())
                    .saturating_add(full_ref.len())
                    .saturating_add(deleted_oid.len())
                    .saturating_add(cfg_bytes)
            }
            Self::DropStash {
                stash_oid,
                stash_message,
                pre_stash_entries,
                post_stash_entries,
                pre_logs_bytes,
                post_logs_bytes,
                ..
            } => {
                let pre_bytes = pre_stash_entries
                    .iter()
                    .fold(0usize, |acc, e| acc.saturating_add(e.exact_bytes()));
                let post_bytes = post_stash_entries
                    .iter()
                    .fold(0usize, |acc, e| acc.saturating_add(e.exact_bytes()));
                base.saturating_add(stash_oid.len())
                    .saturating_add(stash_message.len())
                    .saturating_add(pre_bytes)
                    .saturating_add(post_bytes)
                    .saturating_add(pre_logs_bytes.as_ref().map_or(0, Vec::len))
                    .saturating_add(post_logs_bytes.as_ref().map_or(0, Vec::len))
            }
            Self::WorktreeFiles {
                post_head,
                post_index_sha256,
                files,
            } => {
                let files_bytes = files
                    .iter()
                    .fold(0usize, |acc, f| acc.saturating_add(f.exact_bytes()));
                base.saturating_add(post_head.exact_bytes())
                    .saturating_add(post_index_sha256.len())
                    .saturating_add(files_bytes)
            }
        }
    }

    /// 汇总受影响的工作区展示路径清单
    pub(crate) fn affected_paths(&self) -> Vec<String> {
        match self {
            Self::Merge { affected_paths, .. } => affected_paths
                .iter()
                .map(|p| p.display_path.clone())
                .collect(),
            Self::ResetHard {
                post_affected_fingerprints,
                ..
            } => post_affected_fingerprints
                .iter()
                .map(|e| e.display_path.clone())
                .collect(),
            Self::CheckoutBranch { affected_paths, .. } => affected_paths
                .iter()
                .map(|p| p.display_path.clone())
                .collect(),
            Self::WorktreeFiles { files, .. } => {
                files.iter().map(|f| f.display_path.clone()).collect()
            }
            _ => Vec::new(),
        }
    }

    /// 汇总受影响的本地引用名称清单
    pub(crate) fn affected_refs(&self) -> Vec<String> {
        match self {
            Self::CommitOrAmend { pre_head, .. }
            | Self::Merge { pre_head, .. }
            | Self::ResetSoftOrMixed { pre_head, .. }
            | Self::ResetHard { pre_head, .. } => match pre_head {
                CapturedHeadState::Branch { branch_ref, .. }
                | CapturedHeadState::Unborn { branch_ref } => {
                    vec!["HEAD".to_string(), branch_ref.clone()]
                }
                CapturedHeadState::Detached { .. } => vec!["HEAD".to_string()],
            },
            Self::CheckoutBranch {
                pre_head,
                post_head,
                ..
            } => {
                let mut refs = vec!["HEAD".to_string()];
                for h in [pre_head, post_head] {
                    if let CapturedHeadState::Branch { branch_ref, .. }
                    | CapturedHeadState::Unborn { branch_ref } = h
                    {
                        if !refs.contains(branch_ref) {
                            refs.push(branch_ref.clone());
                        }
                    }
                }
                refs
            }
            Self::DeleteBranch { full_ref, .. } => vec![full_ref.clone()],
            Self::DropStash { .. } => vec!["refs/stash".to_string()],
            Self::WorktreeFiles { .. } => Vec::new(),
        }
    }
}

/// 进程内存撤销栈中的单条完整记录（同时绑定规范路径与物理目录节点身份，P1-01）
#[derive(Debug, Clone)]
pub(crate) struct UndoRecord {
    pub(crate) entry_id: String,
    pub(crate) repo_id: String,
    pub(crate) canonical_git_dir: PathBuf,
    pub(crate) canonical_worktree_root: PathBuf,
    pub(crate) physical_identity: RepoPhysicalIdentity,
    pub(crate) action_kind: UndoActionKind,
    pub(crate) summary: String,
    pub(crate) created_at_ms: u64,
    pub(crate) payload: UndoPayload,
    pub(crate) approx_bytes: usize,
}

impl UndoRecord {
    /// 计算整条撤销记录的精确实际内存占用字节数（P1-11）
    pub(crate) fn compute_exact_bytes(
        entry_id: &str,
        repo_id: &str,
        canonical_git_dir: &std::path::Path,
        canonical_worktree_root: &std::path::Path,
        summary: &str,
        payload: &UndoPayload,
    ) -> usize {
        std::mem::size_of::<Self>()
            .saturating_add(entry_id.len())
            .saturating_add(repo_id.len())
            .saturating_add(canonical_git_dir.as_os_str().as_encoded_bytes().len())
            .saturating_add(canonical_worktree_root.as_os_str().as_encoded_bytes().len())
            .saturating_add(summary.len())
            .saturating_add(payload.exact_bytes())
    }

    /// 构造对外公开摘要（剥离原始文件内容字节）
    pub(crate) fn to_summary(&self) -> UndoEntrySummary {
        UndoEntrySummary {
            entry_id: self.entry_id.clone(),
            repo_id: self.repo_id.clone(),
            action_kind: self.action_kind,
            summary: self.summary.clone(),
            created_at_ms: self.created_at_ms,
            affected_paths: self.payload.affected_paths(),
            affected_refs: self.payload.affected_refs(),
        }
    }
}

/// 实时观测评估结果（供 `repo_preview_undo` 与 `repo_execute_undo` 共用同一真值判定逻辑）
#[derive(Debug, Clone)]
pub(crate) struct UndoEvaluationResult {
    pub(crate) scope_items: Vec<UndoPreviewScopeItem>,
    pub(crate) external_changes: Vec<UndoExternalChangeItem>,
    pub(crate) revalidation_token: String,
    /// 硬阻断原因（例如进行中合并/冲突、分支被其他工作树占用、目录占用冲突、Stash 顺序被外部改写或目标已存在）
    pub(crate) blocking_reason: Option<String>,
    pub(crate) live_head: CapturedHeadState,
    pub(crate) live_index_sha256: String,
    /// 本轮最终重验观测到的完整实时 Index 快照（供 Checkout 撤销推导预期切后 Index，严禁误信切后重读，R3-01）
    pub(crate) live_index: CapturedIndexSnapshot,
    /// 实际待恢复目标分支引用的实时探测结果（供执行期带 CAS 旧 OID 的 `update-ref` 使用，P0-04）
    pub(crate) live_target_ref_state: Option<ExactRefState>,
    /// 本轮评估确认的各受影响工作区路径实时指纹（供多文件逐项重验使用，P0-11）
    pub(crate) live_worktree_fingerprints: HashMap<Vec<u8>, CapturedWorktreeEntryFingerprint>,
    /// 本轮评估中目标路径相对写后预期是否真实发生工作区外部变更（供精确报告 `overwroteExternalChanges`，P1-14）
    pub(crate) external_worktree_targets_changed: Vec<Vec<u8>>,
    /// DeleteBranch 本地配置节相对写后预期是否发生外部变更
    pub(crate) live_branch_config_changed: bool,
    /// DeleteBranch 实时读取到的本地配置节条目（供精确计算 `overwroteExternalChanges`，R2-17）
    pub(crate) live_branch_config_entries: Vec<CapturedBranchConfigEntry>,
}

/// 截取短提交 OID 用于人类可读展示
pub(crate) fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(8)]
}

/// 将 32 字节摘要编码为 64 位小写十六进制字符串
pub(crate) fn encode_hex_32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
