//! 状态探测共享类型与常量。

use crate::ipc::AllowedActions;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::ipc::RepoOperationKind;
use crate::platform::GitRawPath;
use std::path::PathBuf;
use std::time::Duration;

/// 符号引用最大解析深度，防止环形引用导致无限循环
pub(super) const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 只读 Git 状态探测子进程超时上限（10 秒）
pub(super) const GIT_READONLY_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 状态快照前后指纹不一致时的最大重试次数
pub(super) const MAX_STATE_PROBE_RETRIES: usize = 3;

/// 仓库的工作区根目录、Git 元数据目录与公共对象目录解析结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoGitPaths {
    /// 工作区根目录路径
    pub worktree_root: PathBuf,
    /// 当前工作区关联的 `.git` 元数据目录（linked worktree 时指向 `.../worktrees/<name>`）
    pub git_dir: PathBuf,
    /// 共享对象与全局引用所在公共目录（普通仓库与 `git_dir` 相同，linked worktree 时指向主 `.git` 目录）
    pub common_dir: PathBuf,
    /// 当前目录是否为 linked worktree
    pub is_linked_worktree: bool,
}

/// 仓库只读状态探测快照
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoStateProbe {
    /// 解析后的仓库路径集合
    pub paths: RepoGitPaths,
    /// HEAD 引用状态（正常分支 / 未出生空仓库 / 游离头指针）
    pub head_kind: HeadKind,
    /// 当前所在本地分支名（指向 `refs/heads/*` 时提取分支名）
    pub head_branch: Option<String>,
    /// 当前 HEAD 解析得到的提交 OID（40 位 SHA-1 或 64 位 SHA-256 十六进制字符串）
    pub head_oid: Option<String>,
    /// 当前正在进行的仓库级操作类型
    pub operation_kind: RepoOperationKind,
    /// 多步操作当前所处步骤（1-based）
    pub operation_step: Option<u32>,
    /// 多步操作总步骤数
    pub operation_total: Option<u32>,
    /// 处于未合并冲突状态的相对路径列表（去重并按字典序排列，供展示用）
    pub conflicted_paths: Vec<String>,
    /// 处于未合并冲突状态的无损原始字节路径列表（去重并按原始字节字典序排列）
    pub conflict_raw_paths: Vec<GitRawPath>,
    /// 未解决冲突文件路径数量
    pub conflict_count: u32,
    /// 暂存区是否存在非冲突的有效变更
    pub has_staged_changes: bool,
    /// 工作区是否存在非冲突的未暂存变更（含未跟踪文件）
    pub has_unstaged_changes: bool,
    /// 根据状态机与变更摘要计算出的允许动作集合
    pub allowed_actions: AllowedActions,
}

impl RepoStateProbe {
    /// 返回当前 HEAD 指向的完整本地分支引用名（严格形如 `refs/heads/<name>`）。
    ///
    /// 用于将 `head_branch` 安全传递给 Git 同步/写命令，防止 `+main` 等合法特殊分支短名
    /// 在 Git CLI 中被误解释为带强制更新前缀的 refspec。
    pub fn head_full_branch_ref(&self) -> Option<String> {
        let branch = self.head_branch.as_deref()?;
        full_local_branch_ref(branch).ok()
    }
}

/// 将本地分支短名规范化为完整 `refs/heads/<name>` 引用并执行严格词法校验，
/// 防止 `+main` 等合法分支短名直接进入 Git CLI 被解释为强制 refspec，或混入 `:` 映射语法。
pub fn full_local_branch_ref(branch_name: &str) -> Result<String, AppError> {
    crate::ipc::validate_plain_branch_name("branchName", branch_name, true)?;
    Ok(format!("refs/heads/{branch_name}"))
}

/// 进行中仓库操作（Merge / Rebase / CherryPick / Revert）的推进或退出动作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationExitAction {
    /// 解决冲突后继续完成当前操作
    Continue,
    /// 跳过当前冲突提交并继续（仅 Rebase / CherryPick / Revert 支持）
    Skip,
    /// 中止当前操作并恢复至操作前状态
    Abort,
}

/// 仓库状态机可执行的高层动作
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateAction {
    /// 创建提交
    Commit,
    /// 暂存工作区变更或标记冲突已解决
    Stage,
    /// 取消暂存已暂存变更
    Unstage,
    /// 基于当前 HEAD 创建分支
    CreateBranchAtHead,
    /// 推进或中止进行中的仓库操作
    Operation(OperationExitAction),
}

/// `git status --porcelain=v1 -z -uall` 的纯只读解析结果摘要
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct PorcelainStatusSummary {
    pub conflicted_paths: Vec<String>,
    pub conflict_raw_paths: Vec<GitRawPath>,
    pub has_staged_changes: bool,
    pub has_unstaged_changes: bool,
}
