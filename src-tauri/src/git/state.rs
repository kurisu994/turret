//! 只读 Git 仓库路径解析、状态机探测与允许操作校验模块

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::env_fix::EnvFixState;
use crate::ipc::{AllowedActions, AppError, HeadKind, RepoOperationKind};
use crate::platform::{self, AuthMode, GitRawPath, PathResolutionMode, PipeEofMonitor};

/// 符号引用最大解析深度，防止环形引用导致无限循环
const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 只读 Git 状态探测子进程超时上限（10 秒）
const GIT_READONLY_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 状态快照前后指纹不一致时的最大重试次数
const MAX_STATE_PROBE_RETRIES: usize = 3;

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

/// 解析仓库工作区 `.git` 目录或 linked worktree `.git` 文件，定位 `git_dir` 与 `common_dir`
pub fn resolve_git_paths(repo_path: &Path) -> Result<RepoGitPaths, AppError> {
    if !repo_path.exists() {
        return Err(AppError::invalid_input(format!(
            "Repository path does not exist: {}",
            repo_path.display()
        )));
    }
    if !repo_path.is_dir() {
        return Err(AppError::invalid_input(format!(
            "Repository path is not a directory: {}",
            repo_path.display()
        )));
    }

    let worktree_root = repo_path.to_path_buf();
    let dot_git = worktree_root.join(".git");
    if !dot_git.exists() {
        return Err(AppError::invalid_input(format!(
            "Missing .git directory or gitdir file in: {}",
            worktree_root.display()
        )));
    }

    if dot_git.is_dir() {
        let git_dir = clean_lexical_path(&dot_git);
        let common_dir = resolve_optional_commondir(&git_dir)?;
        return Ok(RepoGitPaths {
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree: false,
        });
    }

    if dot_git.is_file() {
        let raw_content = fs::read(&dot_git).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read .git pointer file {}: {err}",
                dot_git.display()
            ))
        })?;
        let gitdir_target = parse_gitdir_pointer_bytes(&raw_content).ok_or_else(|| {
            AppError::invalid_input(format!(
                "Invalid .git pointer file format in {}",
                dot_git.display()
            ))
        })?;

        let raw_git_dir = platform::path_buf_from_raw_bytes(gitdir_target).map_err(|err| {
            AppError::invalid_input(format!(
                "Invalid .git pointer path in {}: {err}",
                dot_git.display()
            ))
        })?;
        let resolved_git_dir = if raw_git_dir.is_absolute() {
            clean_lexical_path(&raw_git_dir)
        } else {
            clean_lexical_path(&worktree_root.join(&raw_git_dir))
        };

        if !resolved_git_dir.is_dir() {
            return Err(AppError::invalid_input(format!(
                "Resolved gitdir is not a directory: {}",
                resolved_git_dir.display()
            )));
        }

        let common_dir = resolve_optional_commondir(&resolved_git_dir)?;
        // 仅当存在独立 common_dir 且 git_dir/gitdir 反向指针文件存在时才判定为 linked worktree，
        // 从而正确区分 `--separate-git-dir` 与子模块
        let is_linked_worktree =
            resolved_git_dir != common_dir && resolved_git_dir.join("gitdir").is_file();
        return Ok(RepoGitPaths {
            worktree_root,
            git_dir: resolved_git_dir,
            common_dir,
            is_linked_worktree,
        });
    }

    Err(AppError::invalid_input(format!(
        "Unsupported .git entry type at: {}",
        dot_git.display()
    )))
}

/// 关键仓库状态文件元信息指纹（存在性、类型、字节长度与修改时间）
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStatFingerprint {
    exists: bool,
    is_file: bool,
    is_dir: bool,
    is_symlink: bool,
    len: Option<u64>,
    modified: Option<SystemTime>,
}

/// 探测前后用于一致性复核的仓库关键状态指纹
#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoStateFingerprint {
    dot_git_stat: FileStatFingerprint,
    dot_git_bytes: Option<Vec<u8>>,
    commondir_stat: FileStatFingerprint,
    commondir_bytes: Option<Vec<u8>>,
    head_bytes: Option<Vec<u8>>,
    loose_ref_bytes: Vec<Option<Vec<u8>>>,
    index_stat: FileStatFingerprint,
    packed_refs_common_stat: FileStatFingerprint,
    packed_refs_local_stat: FileStatFingerprint,
    reftable_local_tables_stat: FileStatFingerprint,
    reftable_common_tables_stat: FileStatFingerprint,
    merge_head_stat: FileStatFingerprint,
    cherry_pick_head_stat: FileStatFingerprint,
    revert_head_stat: FileStatFingerprint,
    sequencer_todo_stat: FileStatFingerprint,
    sequencer_head_stat: FileStatFingerprint,
    rebase_merge_dir_stat: FileStatFingerprint,
    rebase_merge_msgnum_stat: FileStatFingerprint,
    rebase_merge_end_stat: FileStatFingerprint,
    rebase_apply_dir_stat: FileStatFingerprint,
    rebase_apply_applying_stat: FileStatFingerprint,
    rebase_apply_rebasing_stat: FileStatFingerprint,
    rebase_apply_next_stat: FileStatFingerprint,
    rebase_apply_last_stat: FileStatFingerprint,
}

fn sample_file_stat(path: &Path) -> Result<FileStatFingerprint, AppError> {
    match fs::metadata(path) {
        Ok(meta) => Ok(FileStatFingerprint {
            exists: true,
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            is_symlink: false,
            len: Some(meta.len()),
            modified: meta.modified().ok(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(FileStatFingerprint {
            exists: false,
            is_file: false,
            is_dir: false,
            is_symlink: false,
            len: None,
            modified: None,
        }),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to stat repository metadata {}: {err}",
            path.display()
        ))),
    }
}

fn sample_symlink_stat(path: &Path) -> Result<FileStatFingerprint, AppError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(FileStatFingerprint {
            exists: true,
            is_file: meta.is_file(),
            is_dir: meta.is_dir(),
            is_symlink: meta.file_type().is_symlink(),
            len: Some(meta.len()),
            modified: meta.modified().ok(),
        }),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(FileStatFingerprint {
            exists: false,
            is_file: false,
            is_dir: false,
            is_symlink: false,
            len: None,
            modified: None,
        }),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to symlink_stat repository metadata {}: {err}",
            path.display()
        ))),
    }
}

fn read_optional_raw_bytes(path: &Path) -> Result<Option<Vec<u8>>, AppError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to read repository file {}: {err}",
            path.display()
        ))),
    }
}

fn sample_repo_state_fingerprint(paths: &RepoGitPaths) -> Result<RepoStateFingerprint, AppError> {
    let dot_git_path = paths.worktree_root.join(".git");
    let dot_git_stat = sample_symlink_stat(&dot_git_path)?;
    let dot_git_bytes = if dot_git_stat.is_file {
        read_optional_raw_bytes(&dot_git_path)?
    } else {
        None
    };

    let commondir_path = paths.git_dir.join("commondir");
    let commondir_stat = sample_file_stat(&commondir_path)?;
    let commondir_bytes = if commondir_stat.is_file {
        read_optional_raw_bytes(&commondir_path)?
    } else {
        None
    };

    let head_bytes = read_optional_raw_bytes(&paths.git_dir.join("HEAD"))?;
    let mut loose_ref_bytes = Vec::new();
    if let Some(ref raw_head) = head_bytes {
        let mut current = parse_symbolic_ref_target_bytes(trim_ascii_bytes(raw_head))
            .and_then(|target| std::str::from_utf8(target).ok())
            .map(ToString::to_string);
        for _ in 0..MAX_SYMBOLIC_REF_DEPTH {
            let Some(ref target) = current else {
                break;
            };
            if !is_safe_ref_name(target) {
                break;
            }
            let local = read_loose_ref_bytes_at(&paths.git_dir, target)?;
            let common = if paths.common_dir != paths.git_dir {
                read_loose_ref_bytes_at(&paths.common_dir, target)?
            } else {
                None
            };
            let active = local.as_ref().or(common.as_ref()).cloned();
            loose_ref_bytes.push(local);
            loose_ref_bytes.push(common);
            current = active
                .as_deref()
                .and_then(|bytes| parse_symbolic_ref_target_bytes(trim_ascii_bytes(bytes)))
                .and_then(|next| std::str::from_utf8(next).ok())
                .map(ToString::to_string);
        }
    }

    let rebase_merge_dir = paths.git_dir.join("rebase-merge");
    let rebase_apply_dir = paths.git_dir.join("rebase-apply");
    let sequencer_dir = paths.git_dir.join("sequencer");

    Ok(RepoStateFingerprint {
        dot_git_stat,
        dot_git_bytes,
        commondir_stat,
        commondir_bytes,
        head_bytes,
        loose_ref_bytes,
        index_stat: sample_file_stat(&paths.git_dir.join("index"))?,
        packed_refs_common_stat: sample_file_stat(&paths.common_dir.join("packed-refs"))?,
        packed_refs_local_stat: sample_file_stat(&paths.git_dir.join("packed-refs"))?,
        reftable_local_tables_stat: sample_file_stat(
            &paths.git_dir.join("reftable").join("tables.list"),
        )?,
        reftable_common_tables_stat: sample_file_stat(
            &paths.common_dir.join("reftable").join("tables.list"),
        )?,
        merge_head_stat: sample_file_stat(&paths.git_dir.join("MERGE_HEAD"))?,
        cherry_pick_head_stat: sample_file_stat(&paths.git_dir.join("CHERRY_PICK_HEAD"))?,
        revert_head_stat: sample_file_stat(&paths.git_dir.join("REVERT_HEAD"))?,
        sequencer_todo_stat: sample_file_stat(&sequencer_dir.join("todo"))?,
        sequencer_head_stat: sample_file_stat(&sequencer_dir.join("head"))?,
        rebase_merge_dir_stat: sample_file_stat(&rebase_merge_dir)?,
        rebase_merge_msgnum_stat: sample_file_stat(&rebase_merge_dir.join("msgnum"))?,
        rebase_merge_end_stat: sample_file_stat(&rebase_merge_dir.join("end"))?,
        rebase_apply_dir_stat: sample_file_stat(&rebase_apply_dir)?,
        rebase_apply_applying_stat: sample_file_stat(&rebase_apply_dir.join("applying"))?,
        rebase_apply_rebasing_stat: sample_file_stat(&rebase_apply_dir.join("rebasing"))?,
        rebase_apply_next_stat: sample_file_stat(&rebase_apply_dir.join("next"))?,
        rebase_apply_last_stat: sample_file_stat(&rebase_apply_dir.join("last"))?,
    })
}

fn canonicalize_repo_identity(
    paths: &RepoGitPaths,
) -> Result<(PathBuf, PathBuf, PathBuf), AppError> {
    let worktree = fs::canonicalize(&paths.worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree root {}: {err}",
            paths.worktree_root.display()
        ))
    })?;
    let git_dir = fs::canonicalize(&paths.git_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize git_dir {}: {err}",
            paths.git_dir.display()
        ))
    })?;
    let common_dir = fs::canonicalize(&paths.common_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize common_dir {}: {err}",
            paths.common_dir.display()
        ))
    })?;
    Ok((worktree, git_dir, common_dir))
}

/// 纯只读探测本地 Git 仓库的 HEAD、进行中操作、冲突文件、暂存/工作区状态及允许动作（复用全局共享 EnvFixState）
pub fn probe_repo_state(repo_path: &Path) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_env(repo_path, EnvFixState::shared())
}

/// 使用指定 `EnvFixState` 纯只读探测本地 Git 仓库状态，并在前后状态指纹不一致时自动丢弃重试
pub fn probe_repo_state_with_env(
    repo_path: &Path,
    env_state: &EnvFixState,
) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_env_and_overrides(repo_path, env_state, &[])
}

/// 使用指定 `EnvFixState` 与受控隔离环境变量覆盖纯只读探测本地 Git 仓库状态（绝不泄露读取宿主配置）
pub fn probe_repo_state_with_env_and_overrides(
    repo_path: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<RepoStateProbe, AppError> {
    probe_repo_state_with_hook_and_overrides(
        repo_path,
        env_state,
        extra_envs,
        |_attempt, _paths| {},
    )
}

#[cfg(test)]
fn probe_repo_state_with_hook<F>(
    repo_path: &Path,
    env_state: &EnvFixState,
    after_probe_hook: F,
) -> Result<RepoStateProbe, AppError>
where
    F: FnMut(usize, &RepoGitPaths),
{
    probe_repo_state_with_hook_and_overrides(repo_path, env_state, &[], after_probe_hook)
}

fn probe_repo_state_with_hook_and_overrides<F>(
    repo_path: &Path,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    mut after_probe_hook: F,
) -> Result<RepoStateProbe, AppError>
where
    F: FnMut(usize, &RepoGitPaths),
{
    for attempt in 0..=MAX_STATE_PROBE_RETRIES {
        let paths = resolve_git_paths(repo_path)?;
        let before_identity = canonicalize_repo_identity(&paths)?;
        let before_fp = sample_repo_state_fingerprint(&paths)?;

        let head_res = probe_head_state_with_env_and_overrides(&paths, env_state, extra_envs);
        let op_res = probe_operation_state(&paths.git_dir);
        let status_res = match (&head_res, &op_res) {
            (Ok(_), Ok(_)) => Some(run_readonly_porcelain_status(&paths, env_state, extra_envs)),
            _ => None,
        };

        after_probe_hook(attempt, &paths);

        let after_paths = resolve_git_paths(repo_path)?;
        let after_identity = canonicalize_repo_identity(&after_paths)?;
        if after_paths != paths || after_identity != before_identity {
            if attempt < MAX_STATE_PROBE_RETRIES {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return Err(AppError::stale_state(
                format!(
                    "Repository identity drifted while probing {} after {} retries",
                    repo_path.display(),
                    MAX_STATE_PROBE_RETRIES
                ),
                None,
                None,
                None,
            ));
        }

        let after_fp = sample_repo_state_fingerprint(&after_paths)?;
        if before_fp != after_fp {
            if attempt < MAX_STATE_PROBE_RETRIES {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            return Err(AppError::stale_state(
                format!(
                    "Repository state changed concurrently while probing {} after {} retries",
                    repo_path.display(),
                    MAX_STATE_PROBE_RETRIES
                ),
                None,
                None,
                None,
            ));
        }

        let (head_kind, head_branch, head_oid) = head_res?;
        let (operation_kind, operation_step, operation_total) = op_res?;
        let status = status_res.expect("status probed when head and operation succeed")?;

        let conflict_count = u32::try_from(status.conflict_raw_paths.len()).unwrap_or(u32::MAX);
        let allowed_actions = compute_allowed_actions(
            head_oid.as_deref(),
            operation_kind,
            conflict_count,
            status.has_staged_changes,
            status.has_unstaged_changes,
        );

        return Ok(RepoStateProbe {
            paths: after_paths,
            head_kind,
            head_branch,
            head_oid,
            operation_kind,
            operation_step,
            operation_total,
            conflicted_paths: status.conflicted_paths,
            conflict_raw_paths: status.conflict_raw_paths,
            conflict_count,
            has_staged_changes: status.has_staged_changes,
            has_unstaged_changes: status.has_unstaged_changes,
            allowed_actions,
        });
    }

    Err(AppError::stale_state(
        format!(
            "Repository state remained unstable while probing {}",
            repo_path.display()
        ),
        None,
        None,
        None,
    ))
}

/// 根据仓库状态矩阵与工作区变更摘要计算各操作按钮的精确启用权限
pub fn compute_allowed_actions(
    head_oid: Option<&str>,
    operation_kind: RepoOperationKind,
    conflict_count: u32,
    has_staged_changes: bool,
    has_unstaged_changes: bool,
) -> AllowedActions {
    let in_operation = operation_kind != RepoOperationKind::None;

    AllowedActions {
        has_staged_changes,
        can_commit: conflict_count == 0
            && (has_staged_changes || operation_kind == RepoOperationKind::Merging),
        can_stage: has_unstaged_changes || conflict_count > 0,
        can_unstage: has_staged_changes,
        can_continue_operation: in_operation && conflict_count == 0,
        can_skip_operation: matches!(
            operation_kind,
            RepoOperationKind::Rebasing
                | RepoOperationKind::CherryPicking
                | RepoOperationKind::Reverting
        ),
        can_abort_operation: in_operation,
        can_create_branch_at_head: head_oid.is_some(),
    }
}

/// 校验当前探测快照是否允许执行指定的仓库状态动作，非法或冲突阻塞时返回结构化错误
pub fn validate_state_action(probe: &RepoStateProbe, action: StateAction) -> Result<(), AppError> {
    match action {
        StateAction::Commit => {
            if probe.conflict_count > 0 {
                return Err(AppError::repo_conflict(
                    "Cannot commit while unresolved conflicts exist in the working copy",
                    None,
                    None,
                    None,
                ));
            }
            if !probe.allowed_actions.can_commit {
                return Err(AppError::invalid_input(
                    "Cannot commit without staged changes unless concluding a clean merge",
                ));
            }
            Ok(())
        }
        StateAction::Stage => {
            if !probe.allowed_actions.can_stage {
                return Err(AppError::invalid_input(
                    "No unstaged or conflicted files are available to stage",
                ));
            }
            Ok(())
        }
        StateAction::Unstage => {
            if !probe.allowed_actions.can_unstage {
                return Err(AppError::invalid_input(
                    "No staged changes are available to unstage",
                ));
            }
            Ok(())
        }
        StateAction::CreateBranchAtHead => {
            if !probe.allowed_actions.can_create_branch_at_head {
                return Err(AppError::invalid_input(
                    "Cannot create a branch at an unborn HEAD with no commits",
                ));
            }
            Ok(())
        }
        StateAction::Operation(exit_action) => {
            if probe.operation_kind == RepoOperationKind::None {
                return Err(AppError::invalid_input(
                    "No repository operation (merge/rebase/cherry-pick/revert) is active",
                ));
            }
            match exit_action {
                OperationExitAction::Abort => Ok(()),
                OperationExitAction::Continue => {
                    if probe.conflict_count > 0 {
                        return Err(AppError::repo_conflict(
                            "Cannot continue operation while unresolved conflicts remain",
                            None,
                            None,
                            None,
                        ));
                    }
                    Ok(())
                }
                OperationExitAction::Skip => {
                    if !probe.allowed_actions.can_skip_operation {
                        return Err(AppError::invalid_input(
                            "Current repository operation does not support skipping; resolve conflicts or abort",
                        ));
                    }
                    Ok(())
                }
            }
        }
    }
}

/// 词法规范化路径（消除 `.` 与可消解的 `..`，避免引入平台特定前缀）
fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.iter().collect()
    }
}

/// 剥离可选的 UTF-8 BOM（`\xEF\xBB\xBF`）
fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// 仅剥离末尾的 `\r` 与 `\n`（绝不剥离目录名中合法的尾随空格或制表符，严格对齐 Git `setup.c`）
fn strip_trailing_crlf(mut bytes: &[u8]) -> &[u8] {
    while let Some(&last) = bytes.last() {
        if last == b'\n' || last == b'\r' {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

/// 按原始字节解析 `.git` 指针文件中的 `gitdir: <path>` 目标路径：
/// 严格对齐 Git `setup.c` 语义，仅剥离首行末尾的 `\r`/`\n`，绝不剥离目录名中合法的尾随空格，
/// 完整保留 `gitdir: ` 之后的真实路径字节（支持可选 UTF-8 BOM 与大小写不敏感前缀）。
fn parse_gitdir_pointer_bytes(raw_content: &[u8]) -> Option<&[u8]> {
    let stripped_bom = strip_utf8_bom(raw_content);
    let line = strip_trailing_crlf(stripped_bom);
    let prefix = line.get(..8)?;
    if !prefix.eq_ignore_ascii_case(b"gitdir: ") {
        return None;
    }
    let target = &line[8..];
    if target.is_empty() || target.contains(&0) {
        return None;
    }
    Some(target)
}

/// 读取可选的 `git_dir/commondir` 文件（按原始字节）并解析为公共目录，缺失或为空时回退至 `git_dir`
fn resolve_optional_commondir(git_dir: &Path) -> Result<PathBuf, AppError> {
    let commondir_file = git_dir.join("commondir");
    if !commondir_file.is_file() {
        return Ok(git_dir.to_path_buf());
    }

    let raw = fs::read(&commondir_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read commondir file {}: {err}",
            commondir_file.display()
        ))
    })?;
    let without_bom = strip_utf8_bom(&raw);
    let crlf_trimmed = strip_trailing_crlf(without_bom);
    if crlf_trimmed.is_empty() {
        return Ok(git_dir.to_path_buf());
    }

    let resolve_candidate = |raw_bytes: &[u8]| -> Result<PathBuf, AppError> {
        let raw_path = platform::path_buf_from_raw_bytes(raw_bytes).map_err(|err| {
            AppError::invalid_input(format!(
                "Invalid commondir path in {}: {err}",
                commondir_file.display()
            ))
        })?;
        Ok(if raw_path.is_absolute() {
            clean_lexical_path(&raw_path)
        } else {
            clean_lexical_path(&git_dir.join(&raw_path))
        })
    };

    // 优先按仅剥离 `\r`/`\n` 的原始字节解析，完整保留目录名中的尾随空格；
    // 若该精确目录不存在且首尾含兼容空白，再回退修剪首尾 ASCII 空白。
    let exact_resolved = resolve_candidate(crlf_trimmed)?;
    if exact_resolved.is_dir() {
        return Ok(exact_resolved);
    }

    let ascii_trimmed = trim_ascii_bytes(crlf_trimmed);
    if ascii_trimmed.is_empty() {
        return Ok(git_dir.to_path_buf());
    }
    if ascii_trimmed != crlf_trimmed {
        let fallback_resolved = resolve_candidate(ascii_trimmed)?;
        if fallback_resolved.is_dir() {
            return Ok(fallback_resolved);
        }
    }

    Err(AppError::invalid_input(format!(
        "Resolved commondir is not a directory: {}",
        exact_resolved.display()
    )))
}

/// 仅修剪首尾 ASCII 空白字节，绝不误伤分支名中的 Unicode 空白（如全角空格 `U+3000`）
fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

/// 校验十六进制 OID 字节序列（仅接受 40 位 SHA-1 或 64 位 SHA-256）
fn is_valid_oid_bytes(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

/// 校验引用相对路径安全性，避免绝对路径或父目录越界
fn is_safe_ref_name(target: &str) -> bool {
    if target.is_empty()
        || target.starts_with('/')
        || target.starts_with('\\')
        || target.contains('\0')
        || target.contains('\\')
    {
        return false;
    }
    target
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// 解析 `ref: <target>` 前缀字节（仅修剪 ASCII 空白，保留 Unicode 空格）
fn parse_symbolic_ref_target_bytes(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii_bytes(raw);
    let is_ref_prefix = trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ref:"));
    if !is_ref_prefix {
        return None;
    }
    let target = trim_ascii_bytes(&trimmed[4..]);
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

fn is_invalid_ref_placeholder(target: &[u8]) -> bool {
    target == b"refs/heads/.invalid" || target.ends_with(b"/.invalid")
}

fn config_uses_non_files_ref_storage(dir: &Path) -> bool {
    let config_path = dir.join("config");
    let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&config_path) else {
        return false;
    };
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close_idx) = line.iter().position(|&b| b == b']') {
                let section = trim_ascii_bytes(&line[1..close_idx]);
                in_extensions = section.eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq_idx) = line.iter().position(|&b| b == b'=') {
            let key = trim_ascii_bytes(&line[..eq_idx]);
            if key.eq_ignore_ascii_case(b"refstorage") {
                let raw_val = &line[eq_idx + 1..];
                let without_comment = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                let val = trim_ascii_bytes(without_comment);
                if !val.is_empty() && !val.eq_ignore_ascii_case(b"files") {
                    return true;
                }
            }
        }
    }
    false
}

fn has_non_files_ref_backend(paths: &RepoGitPaths) -> bool {
    paths.git_dir.join("reftable").is_dir()
        || paths.common_dir.join("reftable").is_dir()
        || config_uses_non_files_ref_storage(&paths.common_dir)
        || (paths.git_dir != paths.common_dir && config_uses_non_files_ref_storage(&paths.git_dir))
}

/// 探测 `git_dir/HEAD` 与对应松散/打包引用，并在 `reftable`/`.invalid` 等非 files 后端时回退只读 Git CLI
#[cfg_attr(not(test), allow(dead_code))]
fn probe_head_state(
    paths: &RepoGitPaths,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    probe_head_state_with_env(paths, EnvFixState::shared())
}

fn probe_head_state_with_env(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    probe_head_state_with_env_and_overrides(paths, env_state, &[])
}

fn probe_head_state_with_env_and_overrides(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    for special_candidate in [
        paths.common_dir.join("config"),
        paths.git_dir.join("config"),
        paths.git_dir.join("config.worktree"),
    ] {
        if let Err(msg) = crate::platform::reject_special_non_regular_entry(&special_candidate) {
            return Err(AppError::io_error(msg));
        }
    }
    if has_non_files_ref_backend(paths) {
        return probe_head_via_git_cli(paths, env_state, extra_envs, false);
    }

    let head_path = paths.git_dir.join("HEAD");
    let raw_head = fs::read(&head_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read HEAD file {}: {err}",
            head_path.display()
        ))
    })?;
    let trimmed_head = trim_ascii_bytes(&raw_head);
    if trimmed_head.is_empty() {
        return Err(AppError::invalid_input(format!(
            "HEAD file is empty: {}",
            head_path.display()
        )));
    }

    if let Some(target_bytes) = parse_symbolic_ref_target_bytes(trimmed_head) {
        if is_invalid_ref_placeholder(target_bytes) {
            return probe_head_via_git_cli(paths, env_state, extra_envs, true);
        }
        let target = match std::str::from_utf8(target_bytes) {
            Ok(s) => s,
            Err(_) => return probe_head_via_git_cli(paths, env_state, extra_envs, false),
        };
        let head_branch = target
            .strip_prefix("refs/heads/")
            .filter(|branch| !branch.is_empty())
            .map(ToString::to_string);
        let resolved_oid = resolve_ref_target(paths, target)?;
        let head_kind = if resolved_oid.is_some() {
            HeadKind::Normal
        } else {
            HeadKind::Unborn
        };
        return Ok((head_kind, head_branch, resolved_oid));
    }

    if is_valid_oid_bytes(trimmed_head) {
        let oid = std::str::from_utf8(trimmed_head)
            .expect("ASCII hex OID is valid UTF-8")
            .to_ascii_lowercase();
        return Ok((HeadKind::Detached, None, Some(oid)));
    }

    Err(AppError::invalid_input(format!(
        "Unrecognized HEAD contents in {}",
        head_path.display()
    )))
}

/// 当引用存储为 `reftable`、`refs/heads/.invalid` 或非 files 后端时，使用带隔离与超时的只读 Git CLI 解析 HEAD
fn probe_head_via_git_cli(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    invalid_placeholder_without_backend: bool,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let worktree_root = &paths.worktree_root;
    let sym_cmd = build_isolated_readonly_git_command(
        paths,
        env_state,
        extra_envs,
        &["--no-optional-locks", "symbolic-ref", "-q", "HEAD"],
    );
    let sym_out = run_std_command_with_timeout(
        sym_cmd,
        GIT_READONLY_PROBE_TIMEOUT,
        &format!("git symbolic-ref in {}", worktree_root.display()),
    )?;

    let (is_symbolic, head_branch) = if sym_out.status.success() {
        let raw_target = trim_ascii_bytes(&sym_out.stdout);
        if is_invalid_ref_placeholder(raw_target) {
            return Err(AppError::invalid_input(format!(
                "HEAD points to invalid ref placeholder without an active ref backend in {}",
                worktree_root.display()
            )));
        }
        let target_str = String::from_utf8_lossy(raw_target);
        let branch = target_str
            .strip_prefix("refs/heads/")
            .filter(|b| !b.is_empty())
            .map(ToString::to_string);
        (true, branch)
    } else if sym_out.status.code() == Some(1) {
        (false, None)
    } else if invalid_placeholder_without_backend {
        return Err(AppError::invalid_input(format!(
            "HEAD points to invalid ref placeholder without an active ref backend in {}",
            worktree_root.display()
        )));
    } else {
        let stderr = String::from_utf8_lossy(&sym_out.stderr).into_owned();
        return Err(AppError::git_error(
            format!("git symbolic-ref failed in {}", worktree_root.display()),
            sym_out.status.code(),
            Some(stderr),
            None,
            None,
            None,
        ));
    };

    let rev_cmd = build_isolated_readonly_git_command(
        paths,
        env_state,
        extra_envs,
        &["--no-optional-locks", "rev-parse", "--verify", "-q", "HEAD"],
    );
    let rev_out = run_std_command_with_timeout(
        rev_cmd,
        GIT_READONLY_PROBE_TIMEOUT,
        &format!("git rev-parse in {}", worktree_root.display()),
    )?;

    let head_oid = if rev_out.status.success() {
        let raw_oid = trim_ascii_bytes(&rev_out.stdout);
        if !is_valid_oid_bytes(raw_oid) {
            return Err(AppError::invalid_input(format!(
                "git rev-parse returned malformed OID in {}",
                worktree_root.display()
            )));
        }
        let oid = std::str::from_utf8(raw_oid)
            .expect("ASCII hex OID is valid UTF-8")
            .to_ascii_lowercase();
        Some(oid)
    } else if rev_out.status.code() == Some(1) {
        None
    } else if invalid_placeholder_without_backend {
        return Err(AppError::invalid_input(format!(
            "HEAD points to invalid ref placeholder without an active ref backend in {}",
            worktree_root.display()
        )));
    } else {
        let stderr = String::from_utf8_lossy(&rev_out.stderr).into_owned();
        return Err(AppError::git_error(
            format!("git rev-parse failed in {}", worktree_root.display()),
            rev_out.status.code(),
            Some(stderr),
            None,
            None,
            None,
        ));
    };

    match (is_symbolic, head_oid) {
        (true, Some(oid)) => Ok((HeadKind::Normal, head_branch, Some(oid))),
        (true, None) => Ok((HeadKind::Unborn, head_branch, None)),
        (false, Some(oid)) => Ok((HeadKind::Detached, None, Some(oid))),
        (false, None) => Err(AppError::invalid_input(format!(
            "HEAD is neither a valid commit nor a symbolic ref in {}",
            worktree_root.display()
        ))),
    }
}

/// 沿松散引用（先 `git_dir` 后 `common_dir`，支持最多 8 层符号引用）与 `packed-refs` 解析 OID
fn resolve_ref_target(
    paths: &RepoGitPaths,
    initial_target: &str,
) -> Result<Option<String>, AppError> {
    let mut current = initial_target.to_string();

    for _depth in 0..MAX_SYMBOLIC_REF_DEPTH {
        if !is_safe_ref_name(&current) {
            return Err(AppError::invalid_input(format!(
                "Unsafe or malformed git ref target: {current}"
            )));
        }

        if let Some(loose_bytes) = read_loose_ref_bytes(paths, &current)? {
            let trimmed = trim_ascii_bytes(&loose_bytes);
            if let Some(next_target_bytes) = parse_symbolic_ref_target_bytes(trimmed) {
                let next_target = std::str::from_utf8(next_target_bytes).map_err(|_| {
                    AppError::invalid_input(format!("Non-UTF-8 symbolic ref target in '{current}'"))
                })?;
                current = next_target.to_string();
                continue;
            }
            if is_valid_oid_bytes(trimmed) {
                let oid = std::str::from_utf8(trimmed)
                    .expect("ASCII hex OID is valid UTF-8")
                    .to_ascii_lowercase();
                return Ok(Some(oid));
            }
            return Err(AppError::invalid_input(format!(
                "Malformed OID in loose ref '{current}'"
            )));
        }

        if let Some(packed_oid) = lookup_packed_ref(paths, &current)? {
            return Ok(Some(packed_oid));
        }

        return Ok(None);
    }

    Err(AppError::invalid_input(format!(
        "Symbolic ref chain exceeded maximum depth of {MAX_SYMBOLIC_REF_DEPTH}"
    )))
}

fn read_loose_ref_bytes_at(base_dir: &Path, ref_name: &str) -> Result<Option<Vec<u8>>, AppError> {
    let mut candidate = base_dir.to_path_buf();
    for segment in ref_name.split('/') {
        candidate.push(segment);
    }
    if candidate.is_file() {
        let bytes = fs::read(&candidate).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read loose ref {}: {err}",
                candidate.display()
            ))
        })?;
        return Ok(Some(bytes));
    }
    Ok(None)
}

fn read_loose_ref_bytes(paths: &RepoGitPaths, ref_name: &str) -> Result<Option<Vec<u8>>, AppError> {
    if let Some(bytes) = read_loose_ref_bytes_at(&paths.git_dir, ref_name)? {
        return Ok(Some(bytes));
    }

    if paths.common_dir != paths.git_dir {
        if let Some(bytes) = read_loose_ref_bytes_at(&paths.common_dir, ref_name)? {
            return Ok(Some(bytes));
        }
    }

    Ok(None)
}

fn lookup_packed_ref(paths: &RepoGitPaths, ref_name: &str) -> Result<Option<String>, AppError> {
    let ref_bytes = ref_name.as_bytes();
    let common_packed = paths.common_dir.join("packed-refs");
    if common_packed.is_file() {
        let content = fs::read(&common_packed).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read packed-refs {}: {err}",
                common_packed.display()
            ))
        })?;
        if let Some(oid) = find_in_packed_refs_bytes(&content, ref_bytes) {
            return Ok(Some(oid));
        }
    }

    if paths.git_dir != paths.common_dir {
        let local_packed = paths.git_dir.join("packed-refs");
        if local_packed.is_file() {
            let content = fs::read(&local_packed).map_err(|err| {
                AppError::io_error(format!(
                    "Failed to read local packed-refs {}: {err}",
                    local_packed.display()
                ))
            })?;
            if let Some(oid) = find_in_packed_refs_bytes(&content, ref_bytes) {
                return Ok(Some(oid));
            }
        }
    }

    Ok(None)
}

/// 按原始字节逐行扫描 `packed-refs`（仅按 OID 后的单个 `0x20` 切分，支持 Unicode 空格分支名并安全跳过非法 UTF-8 无关行）
pub(crate) fn find_in_packed_refs_bytes(content: &[u8], ref_name: &[u8]) -> Option<String> {
    for raw_line in content.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() || line.iter().all(|b| matches!(b, b' ' | b'\t')) {
            continue;
        }
        if line.starts_with(b"#") || line.starts_with(b"^") {
            continue;
        }
        let Some(space_idx) = line.iter().position(|&b| b == b' ') else {
            continue;
        };
        let oid_bytes = &line[..space_idx];
        let name_bytes = &line[space_idx + 1..];
        if name_bytes == ref_name && is_valid_oid_bytes(oid_bytes) {
            let oid = std::str::from_utf8(oid_bytes).ok()?.to_ascii_lowercase();
            return Some(oid);
        }
    }
    None
}

/// 严格按 `Rebasing > Merging > CherryPicking > Reverting > None` 优先级探测正在进行的操作，
/// 并明确拒绝 `git am`（`rebase-apply/applying`）以免误判为变基
fn probe_operation_state(
    git_dir: &Path,
) -> Result<(RepoOperationKind, Option<u32>, Option<u32>), AppError> {
    let rebase_merge = git_dir.join("rebase-merge");
    if rebase_merge.is_dir() {
        let step = read_u32_file(&rebase_merge.join("msgnum"));
        let total = read_u32_file(&rebase_merge.join("end"));
        return Ok((RepoOperationKind::Rebasing, step, total));
    }

    let rebase_apply = git_dir.join("rebase-apply");
    if rebase_apply.is_dir() {
        if rebase_apply.join("applying").is_file() {
            return Err(AppError::invalid_input(
                "Unsupported git am operation in progress (rebase-apply/applying); please continue, skip, or abort using native git am",
            ));
        }
        if rebase_apply.join("rebasing").is_file() {
            let step = read_u32_file(&rebase_apply.join("next"));
            let total = read_u32_file(&rebase_apply.join("last"));
            return Ok((RepoOperationKind::Rebasing, step, total));
        }
        return Err(AppError::invalid_input(
            "Unsupported or incomplete rebase-apply operation in progress (missing rebase-apply/rebasing)",
        ));
    }

    if git_dir.join("MERGE_HEAD").is_file() {
        return Ok((RepoOperationKind::Merging, None, None));
    }

    if git_dir.join("CHERRY_PICK_HEAD").is_file() {
        return Ok((RepoOperationKind::CherryPicking, None, None));
    }

    if git_dir.join("REVERT_HEAD").is_file() {
        return Ok((RepoOperationKind::Reverting, None, None));
    }

    // 处理用户手工 commit 解决当前冲突、但 sequencer/todo 仍有剩余条目尚未 `--continue` 的组合态
    if let Some(op_kind) = probe_sequencer_todo_operation(git_dir) {
        return Ok((op_kind, None, None));
    }

    Ok((RepoOperationKind::None, None, None))
}

fn read_u32_file(path: &Path) -> Option<u32> {
    let content = fs::read_to_string(path).ok()?;
    content.trim().parse::<u32>().ok()
}

/// 扫描 `git_dir/sequencer/todo` 非空非注释有效指令行，按首条有效指令动词区分 CherryPicking / Reverting
fn probe_sequencer_todo_operation(git_dir: &Path) -> Option<RepoOperationKind> {
    let todo_path = git_dir.join("sequencer").join("todo");
    let bytes = fs::read(&todo_path).ok()?;

    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let verb_end = line
            .iter()
            .position(|b| b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let verb = &line[..verb_end];
        if verb == b"pick" || verb == b"p" {
            return Some(RepoOperationKind::CherryPicking);
        }
        if verb == b"revert" {
            return Some(RepoOperationKind::Reverting);
        }
    }

    None
}

/// 为 Git CLI 环境变量准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
fn path_for_git_env(path: &Path) -> std::ffi::OsString {
    if platform::current_platform() == platform::PlatformTarget::Windows {
        if let Some(text) = path.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                return std::ffi::OsString::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = text.strip_prefix(r"\\?\") {
                let bytes = rest.as_bytes();
                if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    return std::ffi::OsString::from(rest);
                }
            }
        }
    }
    path.as_os_str().to_os_string()
}

fn is_state_probe_protected_env_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "GIT_DIR"
            | "GIT_WORK_TREE"
            | "GIT_COMMON_DIR"
            | "GIT_INDEX_FILE"
            | "GIT_OBJECT_DIRECTORY"
            | "GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | "GIT_OPTIONAL_LOCKS"
            | "GIT_TERMINAL_PROMPT"
            | "GCM_INTERACTIVE"
            | "GIT_ASKPASS"
            | "SSH_ASKPASS"
            | "SSH_ASKPASS_REQUIRE"
    )
}

fn build_isolated_readonly_git_command(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    args: &[&str],
) -> std::process::Command {
    let policy_spec = platform::build_git_command_spec(
        platform::current_platform(),
        None,
        args,
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let git_program = env_state.resolve_git_program_os(None);
    let mut cmd = std::process::Command::new(&git_program);
    cmd.args(args);
    cmd.current_dir(&paths.worktree_root);
    platform::strip_inherited_git_env(&mut cmd);
    platform::apply_platform_process_flags(&mut cmd, &policy_spec.policy);
    platform::prepare_process_group(&mut cmd);
    for (k, v) in extra_envs {
        if !is_state_probe_protected_env_key(k) {
            cmd.env(k, v);
        }
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_DIR", path_for_git_env(&paths.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&paths.worktree_root));
    if paths.common_dir != paths.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&paths.common_dir));
    }
    cmd.env("PATH", env_state.merged_path_env());
    cmd
}

#[derive(Default)]
struct StreamCollector {
    buf: Vec<u8>,
    done: bool,
    err: Option<String>,
}

#[derive(Clone, Copy)]
enum PipeStreamKind {
    Stdout,
    Stderr,
}

impl PipeStreamKind {
    fn mark_eof(self, monitor: &PipeEofMonitor) {
        match self {
            Self::Stdout => monitor.mark_stdout_eof(),
            Self::Stderr => monitor.mark_stderr_eof(),
        }
    }

    fn mark_failed(self, monitor: &PipeEofMonitor) {
        match self {
            Self::Stdout => monitor.mark_stdout_failed(),
            Self::Stderr => monitor.mark_stderr_failed(),
        }
    }
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
    pipe_monitor: PipeEofMonitor,
    stream_kind: PipeStreamKind,
) -> Arc<(Mutex<StreamCollector>, Condvar)> {
    let shared = Arc::new((Mutex::new(StreamCollector::default()), Condvar::new()));
    let thread_shared = Arc::clone(&shared);
    let thread_pipe_monitor = pipe_monitor.clone();
    let thread_name = match stream_kind {
        PipeStreamKind::Stdout => "turret-git-stdout",
        PipeStreamKind::Stderr => "turret-git-stderr",
    };
    let spawn_res = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            struct DoneGuard {
                shared: Arc<(Mutex<StreamCollector>, Condvar)>,
                pipe_monitor: PipeEofMonitor,
                stream_kind: PipeStreamKind,
                saw_eof: bool,
            }
            impl Drop for DoneGuard {
                fn drop(&mut self) {
                    if !self.saw_eof {
                        self.stream_kind.mark_failed(&self.pipe_monitor);
                    }
                    let (lock, cvar) = &*self.shared;
                    let mut guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !guard.done {
                        if !self.saw_eof && guard.err.is_none() {
                            guard.err = Some("pipe reader exited before observing EOF".to_string());
                        }
                        guard.done = true;
                        cvar.notify_all();
                    }
                }
            }

            let mut done_guard = DoneGuard {
                shared: Arc::clone(&thread_shared),
                pipe_monitor: thread_pipe_monitor,
                stream_kind,
                saw_eof: false,
            };
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => {
                        done_guard.saw_eof = true;
                        done_guard.stream_kind.mark_eof(&done_guard.pipe_monitor);
                        break;
                    }
                    Ok(n) => {
                        let (lock, _) = &*thread_shared;
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.buf.extend_from_slice(&chunk[..n]);
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => {
                        done_guard.stream_kind.mark_failed(&done_guard.pipe_monitor);
                        let (lock, _) = &*thread_shared;
                        let mut guard = lock
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.err = Some(err.to_string());
                        break;
                    }
                }
            }
        });

    if let Err(err) = spawn_res {
        stream_kind.mark_failed(&pipe_monitor);
        let (lock, cvar) = &*shared;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.err = Some(format!("failed to spawn pipe reader thread: {err}"));
        guard.done = true;
        cvar.notify_all();
    }
    shared
}

/// 在统一截止时间前等待流收集器完成或截止到达，严禁无期限阻塞于 `join()`
fn wait_stream_until_deadline(
    collector: &Arc<(Mutex<StreamCollector>, Condvar)>,
    deadline: Instant,
) -> (bool, Vec<u8>, Option<String>) {
    let (lock, cvar) = &**collector;
    let mut guard = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    while !guard.done {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let (next_guard, wait_res) = cvar
            .wait_timeout(guard, remaining)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
        if wait_res.timed_out() && !guard.done {
            break;
        }
    }
    (guard.done, guard.buf.clone(), guard.err.clone())
}

fn reap_with_try_wait(
    mut try_wait_fn: impl FnMut() -> std::io::Result<Option<std::process::ExitStatus>>,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    if exit_status.is_some() {
        return;
    }
    let deadline = Instant::now() + max_wait;
    let mut poll_sleep = Duration::from_millis(1);
    loop {
        match try_wait_fn() {
            Ok(Some(status)) => {
                *exit_status = Some(status);
                return;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    return;
                }
                std::thread::sleep(poll_sleep.min(deadline.saturating_duration_since(now)));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(15));
            }
            Err(_) => return,
        }
    }
}

fn reap_supervised_child_bounded(
    child: &mut platform::SupervisedStdChild,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    reap_with_try_wait(|| child.try_wait(), exit_status, max_wait);
}

#[cfg(test)]
fn reap_child_bounded(
    child: &mut std::process::Child,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    reap_with_try_wait(|| child.try_wait(), exit_status, max_wait);
}

#[cfg(test)]
#[derive(Debug, Default)]
struct ProcessTreeTerminationReport {
    exit_status: Option<std::process::ExitStatus>,
    term_error: Option<String>,
    force_kill_error: Option<String>,
}

#[cfg(test)]
fn terminate_process_tree_on_timeout_with<F>(
    child: &mut std::process::Child,
    child_pid: u32,
    mut terminate_step: F,
) -> ProcessTreeTerminationReport
where
    F: FnMut(u32, bool) -> std::io::Result<()>,
{
    let mut report = ProcessTreeTerminationReport::default();

    if let Err(term_err) = terminate_step(child_pid, false) {
        report.term_error = Some(term_err.to_string());
    }

    let grace_deadline = Instant::now() + Duration::from_millis(200);
    while Instant::now() < grace_deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                report.exit_status = Some(status);
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break,
        }
    }

    // 兜底对整组发送 SIGKILL 以清理抗拒 SIGTERM 的孙进程，防止管道读线程永久挂起
    if let Err(kill_err) = terminate_step(child_pid, true) {
        report.force_kill_error = Some(kill_err.to_string());
        let _ = child.kill();
    }

    if report.exit_status.is_none() {
        reap_child_bounded(child, &mut report.exit_status, Duration::from_secs(1));
        if report.exit_status.is_none() {
            let _ = child.kill();
            reap_child_bounded(child, &mut report.exit_status, Duration::from_millis(200));
        }
    }

    report
}

#[cfg(test)]
fn build_timeout_termination_error(
    context: &str,
    timeout: Duration,
    stderr: &[u8],
    report: ProcessTreeTerminationReport,
) -> AppError {
    let stderr_text = String::from_utf8_lossy(stderr).into_owned();
    let trimmed_stderr = stderr_text.trim();
    let stderr_opt = (!trimmed_stderr.is_empty()).then_some(stderr_text.clone());

    if let Some(kill_err) = report.force_kill_error {
        let mut msg = format!(
            "{context} timed out after {}ms and process-tree force kill failed: {kill_err}",
            timeout.as_millis()
        );
        if let Some(term_err) = report.term_error {
            msg.push_str(&format!(" (graceful SIGTERM error: {term_err})"));
        }
        if !trimmed_stderr.is_empty() {
            msg.push_str(&format!("; stderr: {trimmed_stderr}"));
        }
        return AppError::io_error(msg);
    }

    let mut msg = format!("{context} timed out after {}ms", timeout.as_millis());
    if let Some(term_err) = report.term_error {
        msg.push_str(&format!(" (graceful termination warning: {term_err})"));
    }
    AppError::git_error(
        msg,
        report.exit_status.and_then(|s| s.code()),
        stderr_opt,
        None,
        None,
        None,
    )
}

fn build_unified_timeout_error(
    context: &str,
    timeout: Duration,
    stderr: &[u8],
    exit_status: Option<std::process::ExitStatus>,
    outcome: platform::TerminationOutcome,
) -> AppError {
    let stderr_text = String::from_utf8_lossy(stderr).into_owned();
    let trimmed_stderr = stderr_text.trim();
    let stderr_opt = (!trimmed_stderr.is_empty()).then_some(stderr_text.clone());

    match outcome {
        platform::TerminationOutcome::ConfirmedExited => AppError::git_error(
            format!("{context} timed out after {}ms", timeout.as_millis()),
            exit_status.and_then(|s| s.code()),
            stderr_opt,
            None,
            None,
            None,
        ),
        platform::TerminationOutcome::TerminationFailed(detail)
        | platform::TerminationOutcome::ExitUnconfirmed(detail) => {
            let mut msg = format!(
                "{context} timed out after {}ms and process-tree termination was incomplete: {detail}",
                timeout.as_millis()
            );
            if !trimmed_stderr.is_empty() {
                msg.push_str(&format!("; stderr: {trimmed_stderr}"));
            }
            AppError::io_error(msg)
        }
    }
}

/// 在同步或 Tokio 上下文中安全执行只读子进程：统一 `overall_deadline` 贯穿根进程等待、双流排空、整树终止与有界回收
fn run_std_command_with_timeout(
    cmd: std::process::Command,
    timeout: Duration,
    context: &str,
) -> Result<std::process::Output, AppError> {
    let overall_deadline = Instant::now() + timeout;
    let (mut child, mut tree) = platform::spawn_supervised_std(cmd)
        .map_err(|err| AppError::io_error(format!("Failed to execute {context}: {err}")))?;

    let stdout_file = child.take_stdout();
    let stderr_file = child.take_stderr();
    let pipe_monitor = PipeEofMonitor::new(stdout_file.is_some(), stderr_file.is_some());
    let stdout_collector = stdout_file
        .map(|file| spawn_pipe_reader(file, pipe_monitor.clone(), PipeStreamKind::Stdout));
    let stderr_collector = stderr_file
        .map(|file| spawn_pipe_reader(file, pipe_monitor.clone(), PipeStreamKind::Stderr));
    tree.set_pipe_eof_monitor(pipe_monitor);

    let mut poll_sleep = Duration::from_millis(1);
    let mut timed_out = false;
    let mut exit_status: Option<std::process::ExitStatus> = None;

    loop {
        let pre_reap_bound = platform::ProcessTreeHandle::sample_pre_reap_bound();
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap_bound);
                break;
            }
            Ok(None) => {
                let now = Instant::now();
                if now >= overall_deadline {
                    timed_out = true;
                    break;
                }
                let remaining = overall_deadline.saturating_duration_since(now);
                std::thread::sleep(poll_sleep.min(remaining));
                poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
            }
            Err(err) => {
                if exit_status.is_none() {
                    let retry_pre_reap = platform::ProcessTreeHandle::sample_pre_reap_bound();
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                        tree.record_root_exited_early_with_bound(retry_pre_reap);
                    }
                }
                let root_exited_early = exit_status.is_some();
                let outcome = tree.terminate_tree_sync(
                    root_exited_early,
                    Duration::from_millis(200),
                    Duration::from_millis(500),
                    || {
                        if exit_status.is_none() {
                            if let Ok(Some(status)) = child.try_wait() {
                                exit_status = Some(status);
                            }
                        }
                    },
                );
                if exit_status.is_none() {
                    let _ = child.kill();
                }
                reap_supervised_child_bounded(
                    &mut child,
                    &mut exit_status,
                    Duration::from_millis(200),
                );
                let stderr_bytes = stderr_collector
                    .as_ref()
                    .map(|c| {
                        wait_stream_until_deadline(c, Instant::now() + Duration::from_millis(100)).1
                    })
                    .unwrap_or_default();
                let mut msg = format!("Failed waiting for {context}: {err}");
                if !outcome.is_confirmed_exited() {
                    msg.push_str(&format!("; process-tree cleanup: {outcome:?}"));
                }
                let stderr_trimmed = String::from_utf8_lossy(&stderr_bytes);
                if !stderr_trimmed.trim().is_empty() {
                    msg.push_str(&format!("; stderr: {}", stderr_trimmed.trim()));
                }
                return Err(AppError::io_error(msg));
            }
        }
    }

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut stdout_read_err: Option<String> = None;
    let mut stderr_read_err: Option<String> = None;

    if !timed_out {
        if let Some(ref c) = stdout_collector {
            let (done, bytes, read_err) = wait_stream_until_deadline(c, overall_deadline);
            stdout = bytes;
            stdout_read_err = read_err;
            if !done {
                timed_out = true;
            }
        }
        if let Some(ref c) = stderr_collector {
            let (done, bytes, read_err) = wait_stream_until_deadline(c, overall_deadline);
            stderr = bytes;
            stderr_read_err = read_err;
            if !done {
                timed_out = true;
            }
        }
    }

    if timed_out {
        if exit_status.is_none() {
            let pre_reap_bound = platform::ProcessTreeHandle::sample_pre_reap_bound();
            if let Ok(Some(status)) = child.try_wait() {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap_bound);
            }
        }
        let root_exited_early = exit_status.is_some();
        let mut outcome = tree.terminate_tree_sync(
            root_exited_early,
            Duration::from_millis(200),
            Duration::from_millis(500),
            || {
                if exit_status.is_none() {
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                    }
                }
            },
        );
        if exit_status.is_none() {
            let _ = child.kill();
        }
        reap_supervised_child_bounded(&mut child, &mut exit_status, Duration::from_millis(200));

        let drain_budget = if outcome.is_confirmed_exited() {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(30)
        };
        if let Some(ref c) = stderr_collector {
            let (_, bytes, read_err) = wait_stream_until_deadline(c, Instant::now() + drain_budget);
            stderr = bytes;
            if stderr_read_err.is_none() {
                stderr_read_err = read_err;
            }
        }
        if stdout_read_err.is_none() {
            stdout_read_err = stdout_collector
                .as_ref()
                .and_then(|c| wait_stream_until_deadline(c, Instant::now()).2);
        }

        let pipe_failed = tree.pipe_eof_monitor().has_read_failure();
        if pipe_failed || stdout_read_err.is_some() || stderr_read_err.is_some() {
            let mut details = Vec::new();
            if let Some(err) = stdout_read_err {
                details.push(format!("stdout: {err}"));
            }
            if let Some(err) = stderr_read_err {
                details.push(format!("stderr: {err}"));
            }
            if details.is_empty() {
                details.push("pipe read failure prevented verifying pipe EOF".to_string());
            }
            let read_detail = details.join("; ");
            outcome = match outcome {
                platform::TerminationOutcome::ConfirmedExited => {
                    platform::TerminationOutcome::ExitUnconfirmed(format!(
                        "pipe read failure prevented verifying pipe EOF ({read_detail})"
                    ))
                }
                platform::TerminationOutcome::ExitUnconfirmed(detail) => {
                    platform::TerminationOutcome::ExitUnconfirmed(format!(
                        "{detail}; pipe read error: {read_detail}"
                    ))
                }
                platform::TerminationOutcome::TerminationFailed(detail) => {
                    platform::TerminationOutcome::TerminationFailed(format!(
                        "{detail}; pipe read error: {read_detail}"
                    ))
                }
            };
        }

        return Err(build_unified_timeout_error(
            context,
            timeout,
            &stderr,
            exit_status,
            outcome,
        ));
    }

    if stdout_read_err.is_some()
        || stderr_read_err.is_some()
        || tree.pipe_eof_monitor().has_read_failure()
    {
        if exit_status.is_none() {
            let pre_reap_bound = platform::ProcessTreeHandle::sample_pre_reap_bound();
            if let Ok(Some(status)) = child.try_wait() {
                exit_status = Some(status);
                tree.record_root_exited_early_with_bound(pre_reap_bound);
            }
        }
        let root_exited_early = exit_status.is_some();
        let cleanup_outcome = tree.terminate_tree_sync(
            root_exited_early,
            Duration::from_millis(200),
            Duration::from_millis(500),
            || {
                if exit_status.is_none() {
                    if let Ok(Some(status)) = child.try_wait() {
                        exit_status = Some(status);
                    }
                }
            },
        );
        if exit_status.is_none() {
            let _ = child.kill();
        }
        reap_supervised_child_bounded(&mut child, &mut exit_status, Duration::from_millis(200));

        let mut msg = match (stdout_read_err, stderr_read_err) {
            (Some(out_err), Some(err_err)) => {
                format!("Failed reading {context} stdout ({out_err}) and stderr ({err_err})")
            }
            (Some(out_err), None) => format!("Failed reading {context} stdout: {out_err}"),
            (None, Some(err_err)) => format!("Failed reading {context} stderr: {err_err}"),
            (None, None) => {
                format!("Failed reading {context} output pipe before observing EOF")
            }
        };
        if !cleanup_outcome.is_confirmed_exited() {
            msg.push_str(&format!("; process-tree cleanup: {cleanup_outcome:?}"));
        }
        return Err(AppError::io_error(msg));
    }

    let status = exit_status.ok_or_else(|| {
        AppError::internal_error(format!("{context} finished without exit status"))
    })?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

/// 执行无锁只读 `git status --porcelain=v1 -z -uall` 获取工作区与暂存区摘要
fn run_readonly_porcelain_status(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<PorcelainStatusSummary, AppError> {
    let worktree_root = &paths.worktree_root;
    let cmd = build_isolated_readonly_git_command(
        paths,
        env_state,
        extra_envs,
        &[
            "--no-optional-locks",
            "-c",
            "core.quotePath=false",
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
        ],
    );
    let output = run_std_command_with_timeout(
        cmd,
        GIT_READONLY_PROBE_TIMEOUT,
        &format!("git status in {}", worktree_root.display()),
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(AppError::git_error(
            format!("git status failed in {}", worktree_root.display()),
            output.status.code(),
            Some(stderr),
            None,
            None,
            None,
        ));
    }

    parse_porcelain_z(&output.stdout)
}

/// 解析 `git status --porcelain=v1 -z` 原始字节流（保留原始字节排序与去重，正确消费 `R`/`C` 双 NUL 原路径）
pub(crate) fn parse_porcelain_z(stdout: &[u8]) -> Result<PorcelainStatusSummary, AppError> {
    let mut summary = PorcelainStatusSummary::default();
    let mut raw_conflicted_paths: Vec<Vec<u8>> = Vec::new();
    let mut records = stdout.split(|&byte| byte == 0);

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(AppError::git_error(
                "Malformed git status --porcelain=v1 -z record",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let x = record[0] as char;
        let y = record[1] as char;
        let raw_path = &record[3..];

        // `R`（重命名）与 `C`（复制）在 `-z` 模式下会在当前路径后紧跟一个 `\0` 分隔的原路径记录
        if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
            let _orig_path = records.next();
        }

        let is_unmerged = x == 'U' || y == 'U' || (x == 'A' && y == 'A') || (x == 'D' && y == 'D');
        if is_unmerged {
            raw_conflicted_paths.push(raw_path.to_vec());
        } else {
            if x != ' ' && x != '?' && x != '!' {
                summary.has_staged_changes = true;
            }
            if y != ' ' && y != '!' {
                summary.has_unstaged_changes = true;
            }
        }
    }

    raw_conflicted_paths.sort();
    raw_conflicted_paths.dedup();
    summary.conflict_raw_paths = raw_conflicted_paths
        .iter()
        .map(|bytes| GitRawPath::from_bytes(bytes))
        .collect();
    summary.conflicted_paths = raw_conflicted_paths
        .into_iter()
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .collect();
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use super::*;
    use crate::ipc::AppErrorCode;

    const MAX_SYMLINK_DEPTH: usize = 32;

    struct ParsedGitInvocation<'a> {
        effective_cwd: PathBuf,
        explicit_git_dir: Option<OsString>,
        explicit_work_tree: Option<OsString>,
        subcommand: Option<&'a [u8]>,
        init_target_dir: Option<PathBuf>,
        init_separate_git_dir: Option<PathBuf>,
    }

    /// 将长选项参数拆分为 `(不含 `--` 的选项名, 可选 `=val` 切片)`；非长选项或裸 `--` 返回 `None`
    fn split_long_option(arg: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
        let rest = arg.strip_prefix(b"--")?;
        if rest.is_empty() {
            return None;
        }
        match rest.iter().position(|&b| b == b'=') {
            Some(pos) => Some((&rest[..pos], Some(&rest[pos + 1..]))),
            None => Some((rest, None)),
        }
    }

    /// 判断长选项名 `opt_name` 是否为 `full_name` 且至少包含最短唯一前缀 `min_prefix` 的合法缩写
    fn matches_long_opt_prefix(opt_name: &[u8], full_name: &[u8], min_prefix: &[u8]) -> bool {
        opt_name.len() >= min_prefix.len()
            && opt_name.len() <= full_name.len()
            && full_name.starts_with(opt_name)
    }

    fn resolve_and_verify_path_within_root(
        canonical_root: &Path,
        base_dir: &Path,
        target: &Path,
        reject_leaf_symlink: bool,
    ) -> Result<PathBuf, String> {
        if target.as_os_str().is_empty() {
            return Err("empty path is not allowed".to_string());
        }
        let canonical_base = fs::canonicalize(base_dir).map_err(|err| {
            format!(
                "failed to canonicalize base directory {}: {err}",
                base_dir.display()
            )
        })?;
        if !canonical_base.starts_with(canonical_root) {
            return Err(format!(
                "base directory {} escaped root {}",
                canonical_base.display(),
                canonical_root.display()
            ));
        }
        resolve_components_with_depth(
            canonical_root,
            &canonical_base,
            target,
            reject_leaf_symlink,
            !target.is_absolute(),
            true,
            MAX_SYMLINK_DEPTH,
        )
    }

    fn resolve_components_with_depth(
        canonical_root: &Path,
        base_dir: &Path,
        target: &Path,
        reject_leaf_symlink: bool,
        enforce_root_immediately: bool,
        enforce_final_root: bool,
        depth_left: usize,
    ) -> Result<PathBuf, String> {
        if depth_left == 0 {
            return Err(format!(
                "symlink resolution depth exceeded {MAX_SYMLINK_DEPTH} at {}",
                target.display()
            ));
        }
        let is_abs = target.is_absolute();
        let mut cur = if is_abs {
            PathBuf::new()
        } else {
            base_dir.to_path_buf()
        };
        let mut entered_root = if is_abs {
            false
        } else {
            enforce_root_immediately
        };

        let comps: Vec<Component<'_>> = target.components().collect();
        for (idx, comp) in comps.iter().enumerate() {
            let is_leaf = comps[idx + 1..]
                .iter()
                .all(|next| matches!(next, Component::CurDir));
            match comp {
                Component::Prefix(p) => {
                    if !is_abs {
                        return Err(format!(
                            "unexpected path prefix in relative path {}",
                            target.display()
                        ));
                    }
                    cur.push(p.as_os_str());
                }
                Component::RootDir => {
                    if !is_abs {
                        return Err(format!(
                            "unexpected root dir in relative path {}",
                            target.display()
                        ));
                    }
                    cur.push(comp.as_os_str());
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if !cur.pop() {
                        return Err(format!(
                            "path {} escaped filesystem root via '..'",
                            target.display()
                        ));
                    }
                    if entered_root && !cur.starts_with(canonical_root) {
                        return Err(format!(
                            "path {} escaped root {} via '..'",
                            target.display(),
                            canonical_root.display()
                        ));
                    }
                }
                Component::Normal(seg) => {
                    cur.push(seg);
                    match fs::symlink_metadata(&cur) {
                        Ok(meta) if meta.file_type().is_symlink() => {
                            if reject_leaf_symlink && is_leaf {
                                return Err(format!(
                                    "symlink leaf {} is not allowed",
                                    cur.display()
                                ));
                            }
                            let link_target = fs::read_link(&cur).map_err(|err| {
                                format!("failed to read symlink {}: {err}", cur.display())
                            })?;
                            let link_parent = cur.parent().ok_or_else(|| {
                                format!("symlink {} has no parent directory", cur.display())
                            })?;
                            cur = resolve_components_with_depth(
                                canonical_root,
                                link_parent,
                                &link_target,
                                false,
                                entered_root,
                                entered_root,
                                depth_left - 1,
                            )?;
                            if entered_root && !cur.starts_with(canonical_root) {
                                return Err(format!(
                                    "symlink target {} escaped root {}",
                                    cur.display(),
                                    canonical_root.display()
                                ));
                            }
                        }
                        Ok(_) => {
                            let canon = fs::canonicalize(&cur).map_err(|err| {
                                format!("failed to canonicalize {}: {err}", cur.display())
                            })?;
                            if entered_root && !canon.starts_with(canonical_root) {
                                return Err(format!(
                                    "resolved path {} escaped root {}",
                                    canon.display(),
                                    canonical_root.display()
                                ));
                            }
                            cur = canon;
                        }
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            if entered_root && !cur.starts_with(canonical_root) {
                                return Err(format!(
                                    "path {} escaped root {}",
                                    cur.display(),
                                    canonical_root.display()
                                ));
                            }
                        }
                        Err(err) => {
                            return Err(format!("failed to inspect path {}: {err}", cur.display()));
                        }
                    }
                    if !entered_root && cur.starts_with(canonical_root) {
                        entered_root = true;
                    }
                }
            }
        }

        if enforce_final_root && !cur.starts_with(canonical_root) {
            return Err(format!(
                "resolved path {} escaped root {}",
                cur.display(),
                canonical_root.display()
            ));
        }
        Ok(cur)
    }

    fn validate_flag_path_within_root(
        canonical_root: &Path,
        effective_cwd: &Path,
        raw_path_bytes: &[u8],
        flag_name: &str,
        reject_leaf_symlink: bool,
    ) -> Result<PathBuf, String> {
        let raw_path = platform::path_buf_from_raw_bytes(raw_path_bytes)
            .map_err(|err| format!("invalid path bytes in git flag {flag_name}: {err}"))?;
        resolve_and_verify_path_within_root(
            canonical_root,
            effective_cwd,
            &raw_path,
            reject_leaf_symlink,
        )
        .map_err(|err| format!("git flag {flag_name} rejected: {err}"))
    }

    fn os_string_from_raw_bytes(bytes: &[u8]) -> Result<OsString, String> {
        platform::path_buf_from_raw_bytes(bytes).map(PathBuf::into_os_string)
    }

    fn is_protected_git_config_key(key_lower: &str) -> bool {
        matches!(
            key_lower,
            "format.outputdirectory"
                | "core.worktree"
                | "core.gitdir"
                | "core.hookspath"
                | "init.templatedir"
                | "core.fsmonitor"
                | "core.sshcommand"
                | "core.excludesfile"
                | "core.attributesfile"
                | "include.path"
        ) || key_lower.starts_with("includeif.")
    }

    fn is_unconditionally_forbidden_git_config_key(key_lower: &str) -> bool {
        matches!(key_lower, "core.fsmonitor" | "core.sshcommand")
            || key_lower.starts_with("includeif.")
    }

    fn validate_config_path_value(
        canonical_root: &Path,
        effective_cwd: &Path,
        val_bytes: &[u8],
        key_lower: &str,
    ) -> Result<(), String> {
        if val_bytes.starts_with(b"~") || val_bytes.starts_with(b"%(") {
            return Err(format!(
                "git config {key_lower} home/prefix path interpolation is not allowed"
            ));
        }
        let reject_leaf_symlink = key_lower == "format.outputdirectory";
        validate_flag_path_within_root(
            canonical_root,
            effective_cwd,
            val_bytes,
            &format!("config {key_lower}"),
            reject_leaf_symlink,
        )?;
        Ok(())
    }

    fn validate_config_override(
        canonical_root: &Path,
        effective_cwd: &Path,
        raw_bytes: &[u8],
        is_env: bool,
    ) -> Result<(), String> {
        let (key_bytes, val_opt) = match raw_bytes.iter().position(|&b| b == b'=') {
            Some(pos) => (&raw_bytes[..pos], Some(&raw_bytes[pos + 1..])),
            None => (raw_bytes, None),
        };
        let key_str = std::str::from_utf8(key_bytes)
            .map_err(|_| "git config key is not valid UTF-8".to_string())?;
        let key_lower = key_str.trim().to_ascii_lowercase();
        if !is_protected_git_config_key(&key_lower) {
            return Ok(());
        }
        if is_env {
            return Err(format!(
                "git --config-env for protected config key {key_lower} is forbidden"
            ));
        }
        if is_unconditionally_forbidden_git_config_key(&key_lower) {
            return Err(format!(
                "git -c for forbidden config key {key_lower} is not allowed"
            ));
        }
        let Some(val_bytes) = val_opt else {
            return Err(format!(
                "protected git config key {key_lower} requires '=' value"
            ));
        };
        if !val_bytes.is_empty() {
            validate_config_path_value(canonical_root, effective_cwd, val_bytes, &key_lower)?;
        }
        Ok(())
    }

    fn validate_git_args_within_root<'a>(
        canonical_root: &Path,
        dir: &Path,
        args: &[&'a OsStr],
    ) -> Result<ParsedGitInvocation<'a>, String> {
        // 顶层无值布尔长选项白名单（仅允许无 `=` 值形式）
        const TOP_LEVEL_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"bare",
            b"paginate",
            b"no-pager",
            b"no-replace-objects",
            b"no-lazy-fetch",
            b"no-optional-locks",
            b"no-advice",
            b"literal-pathspecs",
            b"glob-pathspecs",
            b"noglob-pathspecs",
            b"icase-pathspecs",
            b"version",
            b"help",
            b"html-path",
            b"man-path",
            b"info-path",
        ];

        let mut effective_cwd = dir.to_path_buf();
        let mut explicit_git_dirs: Vec<OsString> = Vec::new();
        let mut explicit_work_trees: Vec<OsString> = Vec::new();
        let mut explicit_exec_paths: Vec<OsString> = Vec::new();
        let mut deferred_configs: Vec<(OsString, bool)> = Vec::new();
        let mut subcommand: Option<&'a [u8]> = None;
        let mut subcommand_args_start = args.len();

        let mut i = 0usize;
        while i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if bytes == b"--" {
                break;
            }
            if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                if matches_long_opt_prefix(opt_name, b"git-dir", b"gi") {
                    if let Some(val) = val_opt {
                        explicit_git_dirs.push(os_string_from_raw_bytes(val)?);
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git --git-dir flag requires path argument".to_string()
                        })?;
                        explicit_git_dirs.push((*next).to_os_string());
                        i += 2;
                    }
                    continue;
                }
                if matches_long_opt_prefix(opt_name, b"work-tree", b"wo") {
                    if let Some(val) = val_opt {
                        explicit_work_trees.push(os_string_from_raw_bytes(val)?);
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git --work-tree flag requires path argument".to_string()
                        })?;
                        explicit_work_trees.push((*next).to_os_string());
                        i += 2;
                    }
                    continue;
                }
                if matches_long_opt_prefix(opt_name, b"config-env", b"co") {
                    if let Some(val) = val_opt {
                        deferred_configs.push((os_string_from_raw_bytes(val)?, true));
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git --config-env flag requires name=var argument".to_string()
                        })?;
                        deferred_configs.push(((*next).to_os_string(), true));
                        i += 2;
                    }
                    continue;
                }
                if matches_long_opt_prefix(opt_name, b"exec-path", b"ex") {
                    if let Some(val) = val_opt.filter(|v| !v.is_empty()) {
                        explicit_exec_paths.push(os_string_from_raw_bytes(val)?);
                    }
                    i += 1;
                    continue;
                }
                if matches_long_opt_prefix(opt_name, b"list-cmds", b"list") {
                    if val_opt.is_none() {
                        return Err(format!(
                            "top-level git option {} requires '=' value",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    i += 1;
                    continue;
                }
                if matches_long_opt_prefix(opt_name, b"namespace", b"na")
                    || matches_long_opt_prefix(opt_name, b"super-prefix", b"su")
                    || matches_long_opt_prefix(opt_name, b"attr-source", b"at")
                {
                    if val_opt.is_some() {
                        i += 1;
                    } else {
                        if i + 1 >= args.len() {
                            return Err(format!(
                                "top-level git option {} requires a value argument",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        i += 2;
                    }
                    continue;
                }
                if TOP_LEVEL_BOOL_LONG_OPTS.contains(&opt_name) {
                    if val_opt.is_some() {
                        return Err(format!(
                            "top-level git flag {} does not accept a value",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    i += 1;
                    continue;
                }
                // 严格拒绝任何未识别顶层长选项（如 `--shallow-file`、`--unknown-flag`），绝不静默跳过
                return Err(format!(
                    "unsupported top-level git option {} is rejected in test repo",
                    String::from_utf8_lossy(bytes)
                ));
            }
            if let Some(cluster) = bytes.strip_prefix(b"-") {
                if cluster.is_empty() {
                    return Err(
                        "unsupported top-level git short option - is rejected in test repo"
                            .to_string(),
                    );
                }
                let mut consumed = 1usize;
                for (pos, &ch) in cluster.iter().enumerate() {
                    match ch {
                        b'p' | b'P' | b'v' | b'h' => {}
                        b'C' => {
                            let attached = &cluster[pos + 1..];
                            if !attached.is_empty() {
                                effective_cwd = validate_flag_path_within_root(
                                    canonical_root,
                                    &effective_cwd,
                                    attached,
                                    "-C<dir>",
                                    false,
                                )?;
                            } else {
                                let next = args.get(i + 1).ok_or_else(|| {
                                    "git -C flag requires path argument".to_string()
                                })?;
                                effective_cwd = validate_flag_path_within_root(
                                    canonical_root,
                                    &effective_cwd,
                                    next.as_encoded_bytes(),
                                    "-C",
                                    false,
                                )?;
                                consumed = 2;
                            }
                            break;
                        }
                        b'c' => {
                            let attached = &cluster[pos + 1..];
                            if !attached.is_empty() {
                                deferred_configs.push((os_string_from_raw_bytes(attached)?, false));
                            } else {
                                let next = args.get(i + 1).ok_or_else(|| {
                                    "git -c flag requires key=value argument".to_string()
                                })?;
                                deferred_configs.push(((*next).to_os_string(), false));
                                consumed = 2;
                            }
                            break;
                        }
                        _ => {
                            return Err(format!(
                                "unsupported top-level git short option {} is rejected in test repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                    }
                }
                i += consumed;
                continue;
            }
            subcommand = Some(bytes);
            subcommand_args_start = i + 1;
            break;
        }

        for gd in &explicit_git_dirs {
            validate_flag_path_within_root(
                canonical_root,
                &effective_cwd,
                gd.as_encoded_bytes(),
                "--git-dir",
                false,
            )?;
        }
        for wt in &explicit_work_trees {
            validate_flag_path_within_root(
                canonical_root,
                &effective_cwd,
                wt.as_encoded_bytes(),
                "--work-tree",
                false,
            )?;
        }
        for ep in &explicit_exec_paths {
            validate_flag_path_within_root(
                canonical_root,
                &effective_cwd,
                ep.as_encoded_bytes(),
                "--exec-path",
                false,
            )?;
        }
        for (kv, is_env) in &deferred_configs {
            validate_config_override(
                canonical_root,
                &effective_cwd,
                kv.as_encoded_bytes(),
                *is_env,
            )?;
        }

        let (init_target_dir, init_separate_git_dir) = if let Some(subcmd) = subcommand {
            validate_subcommand_args_within_root(
                canonical_root,
                &effective_cwd,
                subcmd,
                &args[subcommand_args_start..],
            )?
        } else {
            (None, None)
        };

        Ok(ParsedGitInvocation {
            effective_cwd,
            explicit_git_dir: explicit_git_dirs.pop(),
            explicit_work_tree: explicit_work_trees.pop(),
            subcommand,
            init_target_dir,
            init_separate_git_dir,
        })
    }

    fn validate_subcommand_args_within_root(
        canonical_root: &Path,
        effective_cwd: &Path,
        subcommand: &[u8],
        args: &[&OsStr],
    ) -> Result<(Option<PathBuf>, Option<PathBuf>), String> {
        match subcommand {
            // `init-db` 是 Git 历史兼容别名，必须与 `init` 执行完全等价的仓界与参数校验
            b"init" | b"init-db" => validate_init_args(canonical_root, effective_cwd, args),
            b"config" => {
                validate_config_args(canonical_root, effective_cwd, args)?;
                Ok((None, None))
            }
            b"clone" => {
                validate_clone_args(canonical_root, effective_cwd, args)?;
                Ok((None, None))
            }
            b"worktree" => {
                validate_worktree_args(canonical_root, effective_cwd, args)?;
                Ok((None, None))
            }
            b"archive" => {
                validate_archive_args(canonical_root, effective_cwd, args)?;
                Ok((None, None))
            }
            b"bundle" => {
                validate_bundle_args(canonical_root, effective_cwd, args)?;
                Ok((None, None))
            }
            b"format-patch" => {
                validate_format_patch_args(canonical_root, effective_cwd, args)?;
                Ok((None, None))
            }
            _ => Ok((None, None)),
        }
    }

    fn validate_init_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(Option<PathBuf>, Option<PathBuf>), String> {
        let mut i = 0usize;
        let mut init_target_dir: Option<PathBuf> = None;
        let mut init_separate_git_dir: Option<PathBuf> = None;
        let mut after_double_dash = false;
        while i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if !after_double_dash {
                if bytes == b"--" {
                    after_double_dash = true;
                    i += 1;
                    continue;
                }
                if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                    if matches_long_opt_prefix(opt_name, b"template", b"t") {
                        if let Some(val) = val_opt {
                            if !val.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    val,
                                    "init --template=",
                                    false,
                                )?;
                            }
                            i += 1;
                        } else {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git init --template requires a path argument".to_string()
                            })?;
                            let next_bytes = next.as_encoded_bytes();
                            if !next_bytes.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next_bytes,
                                    "init --template",
                                    false,
                                )?;
                            }
                            i += 2;
                        }
                        continue;
                    }
                    if matches_long_opt_prefix(opt_name, b"separate-git-dir", b"se") {
                        if let Some(val) = val_opt {
                            let resolved = validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                val,
                                "init --separate-git-dir=",
                                true,
                            )?;
                            init_separate_git_dir = Some(resolved);
                            i += 1;
                        } else {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git init --separate-git-dir requires a path argument".to_string()
                            })?;
                            let resolved = validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                next.as_encoded_bytes(),
                                "init --separate-git-dir",
                                true,
                            )?;
                            init_separate_git_dir = Some(resolved);
                            i += 2;
                        }
                        continue;
                    }
                    if matches_long_opt_prefix(opt_name, b"initial-branch", b"in")
                        || matches_long_opt_prefix(opt_name, b"ref-format", b"re")
                        || matches_long_opt_prefix(opt_name, b"object-format", b"ob")
                    {
                        if val_opt.is_some() {
                            i += 1;
                        } else {
                            if i + 1 >= args.len() {
                                return Err(format!(
                                    "git init option {} requires a value argument",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                            i += 2;
                        }
                        continue;
                    }
                    if matches_long_opt_prefix(opt_name, b"shared", b"sh")
                        || (val_opt.is_none()
                            && (matches_long_opt_prefix(opt_name, b"bare", b"ba")
                                || matches_long_opt_prefix(opt_name, b"quiet", b"qu")))
                    {
                        i += 1;
                        continue;
                    }
                    return Err(format!(
                        "unsupported git init option {} is rejected in test repo",
                        String::from_utf8_lossy(bytes)
                    ));
                }
                if let Some(cluster) = bytes.strip_prefix(b"-") {
                    if cluster.is_empty() {
                        return Err(
                            "unsupported git init short option - is rejected in test repo"
                                .to_string(),
                        );
                    }
                    let mut consumed = 1usize;
                    for (pos, &ch) in cluster.iter().enumerate() {
                        match ch {
                            b'q' => {}
                            b'b' => {
                                let attached = &cluster[pos + 1..];
                                if attached.is_empty() {
                                    if i + 1 >= args.len() {
                                        return Err("git init -b requires a branch name argument"
                                            .to_string());
                                    }
                                    consumed = 2;
                                }
                                break;
                            }
                            _ => {
                                return Err(format!(
                                    "unsupported git init short option {} is rejected in test repo",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                        }
                    }
                    i += consumed;
                    continue;
                }
            }
            let resolved = validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                bytes,
                "init [directory]",
                false,
            )?;
            if init_target_dir.is_none() {
                init_target_dir = Some(resolved);
            }
            i += 1;
        }
        Ok((init_target_dir, init_separate_git_dir))
    }

    fn validate_config_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(), String> {
        const SAFE_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"local",
            b"get",
            b"get-all",
            b"get-regexp",
            b"list",
            b"unset",
            b"unset-all",
            b"add",
            b"replace-all",
            b"rename-section",
            b"remove-section",
            b"bool",
            b"int",
            b"bool-or-int",
            b"bool-or-str",
            b"path",
            b"expiry-date",
            b"null",
            b"show-origin",
            b"show-scope",
            b"name-only",
            b"fixed-value",
            b"all",
            b"includes",
            b"no-includes",
        ];
        const SAFE_VALUE_LONG_OPTS: &[&[u8]] = &[b"type", b"default", b"value"];

        let mut i = 0usize;
        while i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if bytes == b"--" {
                break;
            }
            if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                if matches_long_opt_prefix(opt_name, b"global", b"gl") {
                    return Err("git config --global is forbidden in test repo".to_string());
                }
                if matches_long_opt_prefix(opt_name, b"system", b"sy") {
                    return Err("git config --system is forbidden in test repo".to_string());
                }
                if matches_long_opt_prefix(opt_name, b"worktree", b"wo") {
                    return Err("git config --worktree is forbidden in test repo".to_string());
                }
                if matches_long_opt_prefix(opt_name, b"blob", b"bl") {
                    return Err("git config --blob is forbidden in test repo".to_string());
                }
                if matches_long_opt_prefix(opt_name, b"file", b"fi") {
                    if let Some(val) = val_opt {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            val,
                            "config --file=",
                            true,
                        )?;
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git config -f/--file requires a path argument".to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "config --file",
                            true,
                        )?;
                        i += 2;
                    }
                    continue;
                }
                if val_opt.is_none() && SAFE_BOOL_LONG_OPTS.contains(&opt_name) {
                    i += 1;
                    continue;
                }
                if SAFE_VALUE_LONG_OPTS.contains(&opt_name) {
                    if val_opt.is_some() {
                        i += 1;
                    } else {
                        if i + 1 >= args.len() {
                            return Err(format!(
                                "git config option {} requires a value argument",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        i += 2;
                    }
                    continue;
                }
                return Err(format!(
                    "unsupported or abbreviated git config option {} is rejected in test repo",
                    String::from_utf8_lossy(bytes)
                ));
            }
            if let Some(cluster) = bytes
                .strip_prefix(b"-")
                .filter(|rest| rest.first().is_some_and(|b| !b.is_ascii_digit()))
            {
                let mut consumed = 1usize;
                for (pos, &ch) in cluster.iter().enumerate() {
                    match ch {
                        b'z' | b'l' => {}
                        b'f' => {
                            let attached = &cluster[pos + 1..];
                            if !attached.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    attached,
                                    "config -f<file>",
                                    true,
                                )?;
                            } else {
                                let next = args.get(i + 1).ok_or_else(|| {
                                    "git config -f/--file requires a path argument".to_string()
                                })?;
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next.as_encoded_bytes(),
                                    "config -f",
                                    true,
                                )?;
                                consumed = 2;
                            }
                            break;
                        }
                        b't' => {
                            let attached = &cluster[pos + 1..];
                            if attached.is_empty() {
                                if i + 1 >= args.len() {
                                    return Err(
                                        "git config -t requires a type argument".to_string()
                                    );
                                }
                                consumed = 2;
                            }
                            break;
                        }
                        _ => {
                            return Err(format!(
                                "unsupported git config short option {} is rejected in test repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                    }
                }
                i += consumed;
                continue;
            }
            i += 1;
        }
        Ok(())
    }

    fn is_remote_git_url_bytes(bytes: &[u8]) -> bool {
        if bytes.windows(3).any(|w| w == b"://") {
            return true;
        }
        if let Some(colon_pos) = bytes.iter().position(|&b| b == b':') {
            let before_colon = &bytes[..colon_pos];
            let has_sep = before_colon.iter().any(|&b| b == b'/' || b == b'\\');
            let is_win_drive = before_colon.len() == 1 && before_colon[0].is_ascii_alphabetic();
            if !has_sep && !is_win_drive && !before_colon.is_empty() {
                return true;
            }
        }
        false
    }

    fn derive_clone_target_dir_bytes(repo_spec: &[u8]) -> Option<Vec<u8>> {
        let mut trimmed = repo_spec;
        while let Some(&last) = trimmed.last() {
            if last == b'/' || last == b'\\' {
                trimmed = &trimmed[..trimmed.len() - 1];
            } else {
                break;
            }
        }
        if trimmed.is_empty() {
            return None;
        }
        let last_sep = trimmed
            .iter()
            .rposition(|&b| b == b'/' || b == b'\\' || b == b':');
        let base = match last_sep {
            Some(pos) => &trimmed[pos + 1..],
            None => trimmed,
        };
        let stripped = match base.strip_suffix(b".git") {
            Some(prefix) if !prefix.is_empty() => prefix,
            _ => base,
        };
        if stripped.is_empty() {
            None
        } else {
            Some(stripped.to_vec())
        }
    }

    fn validate_clone_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(), String> {
        const CLONE_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"local",
            b"no-local",
            b"no-hardlinks",
            b"shared",
            b"quiet",
            b"verbose",
            b"progress",
            b"no-checkout",
            b"bare",
            b"mirror",
            b"single-branch",
            b"no-single-branch",
            b"no-tags",
            b"dissociate",
            b"sparse",
            b"reject-shallow",
            b"no-reject-shallow",
            b"remote-submodules",
            b"no-remote-submodules",
            b"shallow-submodules",
            b"no-shallow-submodules",
            b"also-filter-submodules",
            b"ipv4",
            b"ipv6",
        ];
        const CLONE_VALUE_LONG_OPTS: &[&[u8]] = &[
            b"branch",
            b"origin",
            b"depth",
            b"shallow-since",
            b"shallow-exclude",
            b"filter",
            b"jobs",
            b"upload-pack",
            b"server-option",
            b"bundle-uri",
            b"ref-format",
            b"object-format",
            b"revision",
        ];

        let mut i = 0usize;
        let mut positionals: Vec<&[u8]> = Vec::new();
        let mut after_double_dash = false;
        while i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if !after_double_dash {
                if bytes == b"--" {
                    after_double_dash = true;
                    i += 1;
                    continue;
                }
                if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                    if matches_long_opt_prefix(opt_name, b"template", b"te") {
                        if let Some(val) = val_opt {
                            if !val.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    val,
                                    "clone --template=",
                                    false,
                                )?;
                            }
                            i += 1;
                        } else {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone --template requires a path argument".to_string()
                            })?;
                            let next_bytes = next.as_encoded_bytes();
                            if !next_bytes.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next_bytes,
                                    "clone --template",
                                    false,
                                )?;
                            }
                            i += 2;
                        }
                        continue;
                    }
                    if matches_long_opt_prefix(opt_name, b"separate-git-dir", b"sep") {
                        if let Some(val) = val_opt {
                            validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                val,
                                "clone --separate-git-dir=",
                                true,
                            )?;
                            i += 1;
                        } else {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone --separate-git-dir requires a path argument".to_string()
                            })?;
                            validate_flag_path_within_root(
                                canonical_root,
                                effective_cwd,
                                next.as_encoded_bytes(),
                                "clone --separate-git-dir",
                                true,
                            )?;
                            i += 2;
                        }
                        continue;
                    }
                    if matches_long_opt_prefix(opt_name, b"reference-if-able", b"ref") {
                        if let Some(val) = val_opt {
                            if !is_remote_git_url_bytes(val) {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    val,
                                    "clone --reference=",
                                    false,
                                )?;
                            }
                            i += 1;
                        } else {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone --reference requires a path argument".to_string()
                            })?;
                            let next_bytes = next.as_encoded_bytes();
                            if !is_remote_git_url_bytes(next_bytes) {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next_bytes,
                                    "clone --reference",
                                    false,
                                )?;
                            }
                            i += 2;
                        }
                        continue;
                    }
                    if matches_long_opt_prefix(opt_name, b"config", b"co") {
                        if let Some(val) = val_opt {
                            validate_config_override(canonical_root, effective_cwd, val, false)?;
                            i += 1;
                        } else {
                            let next = args.get(i + 1).ok_or_else(|| {
                                "git clone -c/--config requires key=value".to_string()
                            })?;
                            validate_config_override(
                                canonical_root,
                                effective_cwd,
                                next.as_encoded_bytes(),
                                false,
                            )?;
                            i += 2;
                        }
                        continue;
                    }
                    if opt_name == b"recurse-submodules" {
                        i += 1;
                        continue;
                    }
                    if CLONE_VALUE_LONG_OPTS.contains(&opt_name) {
                        if val_opt.is_some() {
                            i += 1;
                        } else {
                            if i + 1 >= args.len() {
                                return Err(format!(
                                    "git clone option {} requires a value argument",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                            i += 2;
                        }
                        continue;
                    }
                    if CLONE_BOOL_LONG_OPTS.contains(&opt_name) {
                        if val_opt.is_some() {
                            return Err(format!(
                                "git clone flag {} does not accept a value",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        i += 1;
                        continue;
                    }
                    return Err(format!(
                        "unsupported git clone option {} is rejected in test repo",
                        String::from_utf8_lossy(bytes)
                    ));
                }
                if let Some(cluster) = bytes.strip_prefix(b"-") {
                    if cluster.is_empty() {
                        return Err(
                            "unsupported git clone short option - is rejected in test repo"
                                .to_string(),
                        );
                    }
                    let mut consumed = 1usize;
                    for (pos, &ch) in cluster.iter().enumerate() {
                        match ch {
                            b'l' | b's' | b'q' | b'v' | b'n' | b'4' | b'6' => {}
                            b'c' => {
                                let attached = &cluster[pos + 1..];
                                if !attached.is_empty() {
                                    validate_config_override(
                                        canonical_root,
                                        effective_cwd,
                                        attached,
                                        false,
                                    )?;
                                } else {
                                    let next = args.get(i + 1).ok_or_else(|| {
                                        "git clone -c/--config requires key=value".to_string()
                                    })?;
                                    validate_config_override(
                                        canonical_root,
                                        effective_cwd,
                                        next.as_encoded_bytes(),
                                        false,
                                    )?;
                                    consumed = 2;
                                }
                                break;
                            }
                            b'b' | b'o' | b'j' | b'u' => {
                                let attached = &cluster[pos + 1..];
                                if attached.is_empty() {
                                    if i + 1 >= args.len() {
                                        return Err(format!(
                                            "git clone option -{} requires a value argument",
                                            ch as char
                                        ));
                                    }
                                    consumed = 2;
                                }
                                break;
                            }
                            _ => {
                                return Err(format!(
                                    "unsupported git clone short option {} is rejected in test repo",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                        }
                    }
                    i += consumed;
                    continue;
                }
            }
            positionals.push(bytes);
            i += 1;
        }

        if let Some(&target_dir) = positionals.get(1) {
            validate_flag_path_within_root(
                canonical_root,
                effective_cwd,
                target_dir,
                "clone <directory>",
                true,
            )?;
        } else if let Some(&repo_spec) = positionals.first() {
            if let Some(default_dir) = derive_clone_target_dir_bytes(repo_spec) {
                validate_flag_path_within_root(
                    canonical_root,
                    effective_cwd,
                    &default_dir,
                    "clone <derived-directory>",
                    true,
                )?;
            }
        }
        Ok(())
    }

    fn validate_worktree_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(), String> {
        const WORKTREE_ADD_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"force",
            b"detach",
            b"checkout",
            b"no-checkout",
            b"guess-remote",
            b"no-guess-remote",
            b"track",
            b"no-track",
            b"lock",
            b"quiet",
            b"orphan",
            b"relative-paths",
            b"no-relative-paths",
        ];

        let mut i = 0usize;
        let mut action: Option<&[u8]> = None;
        if i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if bytes != b"--" {
                if bytes.starts_with(b"-") {
                    return Err(format!(
                        "unsupported git worktree option {} before subcommand is rejected in test repo",
                        String::from_utf8_lossy(bytes)
                    ));
                }
                action = Some(bytes);
                i += 1;
            }
        }
        let Some(action) = action else {
            return Ok(());
        };
        let rest = &args[i..];
        if action == b"add" {
            let mut j = 0usize;
            let mut after_double_dash = false;
            while j < rest.len() {
                let bytes = rest[j].as_encoded_bytes();
                if !after_double_dash {
                    if bytes == b"--" {
                        after_double_dash = true;
                        j += 1;
                        continue;
                    }
                    if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                        if opt_name == b"reason" {
                            if val_opt.is_some() {
                                j += 1;
                            } else {
                                if j + 1 >= rest.len() {
                                    return Err(
                                        "git worktree add --reason requires a value argument"
                                            .to_string(),
                                    );
                                }
                                j += 2;
                            }
                            continue;
                        }
                        if WORKTREE_ADD_BOOL_LONG_OPTS.contains(&opt_name) {
                            if val_opt.is_some() {
                                return Err(format!(
                                    "git worktree add flag {} does not accept a value",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                            j += 1;
                            continue;
                        }
                        return Err(format!(
                            "unsupported git worktree add option {} is rejected in test repo",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    if let Some(cluster) = bytes.strip_prefix(b"-") {
                        if cluster.is_empty() {
                            return Err(
                                "unsupported git worktree add short option - is rejected in test repo"
                                    .to_string(),
                            );
                        }
                        let mut consumed = 1usize;
                        for (pos, &ch) in cluster.iter().enumerate() {
                            match ch {
                                // `-f`/`-d`/`-q` 为无值开关，不可跳过后续 `<path>` 参数
                                b'f' | b'd' | b'q' => {}
                                // `-b`/`-B` 必带分支名参数（支持粘连 `-bname` 或组合 `-fb name` 消费下一参数）
                                b'b' | b'B' => {
                                    let attached = &cluster[pos + 1..];
                                    if attached.is_empty() {
                                        if j + 1 >= rest.len() {
                                            return Err(format!(
                                                "git worktree add -{} requires a branch name argument",
                                                ch as char
                                            ));
                                        }
                                        consumed = 2;
                                    }
                                    break;
                                }
                                _ => {
                                    return Err(format!(
                                        "unsupported git worktree add short option {} is rejected in test repo",
                                        String::from_utf8_lossy(bytes)
                                    ));
                                }
                            }
                        }
                        j += consumed;
                        continue;
                    }
                }
                validate_flag_path_within_root(
                    canonical_root,
                    effective_cwd,
                    bytes,
                    "worktree add <path>",
                    true,
                )?;
                break;
            }
        } else if action == b"move" {
            let mut j = 0usize;
            let mut after_double_dash = false;
            let mut positionals: Vec<&[u8]> = Vec::new();
            while j < rest.len() {
                let bytes = rest[j].as_encoded_bytes();
                if !after_double_dash {
                    if bytes == b"--" {
                        after_double_dash = true;
                        j += 1;
                        continue;
                    }
                    if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                        if opt_name == b"reason" {
                            if val_opt.is_some() {
                                j += 1;
                            } else {
                                if j + 1 >= rest.len() {
                                    return Err(
                                        "git worktree move --reason requires a value argument"
                                            .to_string(),
                                    );
                                }
                                j += 2;
                            }
                            continue;
                        }
                        if opt_name == b"force" {
                            if val_opt.is_some() {
                                return Err(
                                    "git worktree move --force does not accept a value".to_string()
                                );
                            }
                            j += 1;
                            continue;
                        }
                        return Err(format!(
                            "unsupported git worktree move option {} is rejected in test repo",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    if let Some(cluster) = bytes.strip_prefix(b"-") {
                        if cluster.is_empty() || !cluster.iter().all(|&b| b == b'f') {
                            return Err(format!(
                                "unsupported git worktree move short option {} is rejected in test repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        j += 1;
                        continue;
                    }
                }
                positionals.push(bytes);
                j += 1;
            }
            if let Some(&wt) = positionals.first() {
                validate_flag_path_within_root(
                    canonical_root,
                    effective_cwd,
                    wt,
                    "worktree move <worktree>",
                    false,
                )?;
            }
            if let Some(&new_path) = positionals.get(1) {
                validate_flag_path_within_root(
                    canonical_root,
                    effective_cwd,
                    new_path,
                    "worktree move <new-path>",
                    true,
                )?;
            }
        }
        Ok(())
    }

    fn validate_archive_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(), String> {
        const ARCHIVE_BOOL_LONG_OPTS: &[&[u8]] = &[b"list", b"verbose", b"worktree-attributes"];

        let mut i = 0usize;
        while i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if bytes == b"--" {
                break;
            }
            if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                if matches_long_opt_prefix(opt_name, b"output", b"o") {
                    if let Some(val) = val_opt {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            val,
                            "archive --output=",
                            true,
                        )?;
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git archive -o/--output requires a path argument".to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "archive --output",
                            true,
                        )?;
                        i += 2;
                    }
                    continue;
                }
                if matches_long_opt_prefix(opt_name, b"format", b"fo")
                    || matches_long_opt_prefix(opt_name, b"prefix", b"pr")
                    || matches_long_opt_prefix(opt_name, b"remote", b"re")
                    || matches_long_opt_prefix(opt_name, b"exec", b"ex")
                    || matches_long_opt_prefix(opt_name, b"add-file", b"add-f")
                    || matches_long_opt_prefix(opt_name, b"add-virtual-file", b"add-v")
                    || matches_long_opt_prefix(opt_name, b"mtime", b"mt")
                {
                    if val_opt.is_some() {
                        i += 1;
                    } else {
                        if i + 1 >= args.len() {
                            return Err(format!(
                                "git archive option {} requires a value argument",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        i += 2;
                    }
                    continue;
                }
                if ARCHIVE_BOOL_LONG_OPTS.contains(&opt_name) {
                    if val_opt.is_some() {
                        return Err(format!(
                            "git archive flag {} does not accept a value",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    i += 1;
                    continue;
                }
                return Err(format!(
                    "unsupported git archive option {} is rejected in test repo",
                    String::from_utf8_lossy(bytes)
                ));
            }
            if let Some(cluster) = bytes.strip_prefix(b"-") {
                if cluster.is_empty() {
                    return Err(
                        "unsupported git archive short option - is rejected in test repo"
                            .to_string(),
                    );
                }
                let mut consumed = 1usize;
                for (pos, &ch) in cluster.iter().enumerate() {
                    match ch {
                        b'v' | b'l' | b'0'..=b'9' => {}
                        b'o' => {
                            let attached = &cluster[pos + 1..];
                            if !attached.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    attached,
                                    "archive -o<file>",
                                    true,
                                )?;
                            } else {
                                let next = args.get(i + 1).ok_or_else(|| {
                                    "git archive -o/--output requires a path argument".to_string()
                                })?;
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next.as_encoded_bytes(),
                                    "archive -o",
                                    true,
                                )?;
                                consumed = 2;
                            }
                            break;
                        }
                        _ => {
                            return Err(format!(
                                "unsupported git archive short option {} is rejected in test repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                    }
                }
                i += consumed;
                continue;
            }
            i += 1;
        }
        Ok(())
    }

    fn validate_bundle_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(), String> {
        const BUNDLE_CREATE_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"progress",
            b"no-progress",
            b"all-progress",
            b"all-progress-implied",
            b"quiet",
        ];

        let mut i = 0usize;
        let mut action: Option<&[u8]> = None;
        if i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if bytes != b"--" {
                if bytes.starts_with(b"-") {
                    return Err(format!(
                        "unsupported git bundle option {} before subcommand is rejected in test repo",
                        String::from_utf8_lossy(bytes)
                    ));
                }
                action = Some(bytes);
                i += 1;
            }
        }
        if action == Some(b"create") {
            let mut j = i;
            let mut after_double_dash = false;
            while j < args.len() {
                let bytes = args[j].as_encoded_bytes();
                if !after_double_dash {
                    if bytes == b"--" {
                        after_double_dash = true;
                        j += 1;
                        continue;
                    }
                    if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                        if opt_name == b"version" {
                            if val_opt.is_some() {
                                j += 1;
                            } else {
                                if j + 1 >= args.len() {
                                    return Err(
                                        "git bundle create --version requires a value argument"
                                            .to_string(),
                                    );
                                }
                                j += 2;
                            }
                            continue;
                        }
                        if BUNDLE_CREATE_BOOL_LONG_OPTS.contains(&opt_name) {
                            if val_opt.is_some() {
                                return Err(format!(
                                    "git bundle create flag {} does not accept a value",
                                    String::from_utf8_lossy(bytes)
                                ));
                            }
                            j += 1;
                            continue;
                        }
                        return Err(format!(
                            "unsupported git bundle create option {} is rejected in test repo",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    if let Some(cluster) = bytes.strip_prefix(b"-") {
                        if cluster.is_empty() || !cluster.iter().all(|&b| b == b'q') {
                            return Err(format!(
                                "unsupported git bundle create short option {} is rejected in test repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        j += 1;
                        continue;
                    }
                }
                validate_flag_path_within_root(
                    canonical_root,
                    effective_cwd,
                    bytes,
                    "bundle create <file>",
                    true,
                )?;
                break;
            }
        }
        Ok(())
    }

    fn validate_format_patch_args(
        canonical_root: &Path,
        effective_cwd: &Path,
        args: &[&OsStr],
    ) -> Result<(), String> {
        const FORMAT_PATCH_BOOL_LONG_OPTS: &[&[u8]] = &[
            b"stdout",
            b"numbered",
            b"no-numbered",
            b"keep-subject",
            b"signoff",
            b"no-signoff",
            b"quiet",
            b"no-stat",
            b"stat",
            b"cover-letter",
            b"no-cover-letter",
            b"numbered-files",
            b"inline",
            b"attach",
            b"thread",
            b"no-thread",
            b"zero-commit",
            b"no-binary",
            b"binary",
            b"full-index",
            b"no-renames",
            b"renames",
            b"ignore-if-in-upstream",
            b"rfc",
            b"no-base",
            b"no-signature",
            b"progress",
            b"no-progress",
        ];
        const FORMAT_PATCH_EXACT_VALUE_LONG_OPTS: &[&[u8]] = &[
            b"to",
            b"cc",
            b"signature",
            b"suffix",
            b"from",
            b"interdiff",
            b"range-diff",
            b"creation-factor",
            b"notes",
            b"output-indicator-new",
            b"output-indicator-old",
            b"output-indicator-context",
        ];

        let mut i = 0usize;
        while i < args.len() {
            let bytes = args[i].as_encoded_bytes();
            if bytes == b"--" {
                break;
            }
            if let Some((opt_name, val_opt)) = split_long_option(bytes) {
                if matches_long_opt_prefix(opt_name, b"output-directory", b"o") {
                    if let Some(val) = val_opt {
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            val,
                            "format-patch --output-directory=",
                            true,
                        )?;
                        i += 1;
                    } else {
                        let next = args.get(i + 1).ok_or_else(|| {
                            "git format-patch -o/--output-directory requires a path argument"
                                .to_string()
                        })?;
                        validate_flag_path_within_root(
                            canonical_root,
                            effective_cwd,
                            next.as_encoded_bytes(),
                            "format-patch --output-directory",
                            true,
                        )?;
                        i += 2;
                    }
                    continue;
                }
                if FORMAT_PATCH_EXACT_VALUE_LONG_OPTS.contains(&opt_name)
                    || matches_long_opt_prefix(opt_name, b"subject-prefix", b"subj")
                    || matches_long_opt_prefix(opt_name, b"in-reply-to", b"in-")
                    || matches_long_opt_prefix(opt_name, b"base", b"ba")
                    || matches_long_opt_prefix(opt_name, b"reroll-count", b"rer")
                    || matches_long_opt_prefix(opt_name, b"signature-file", b"signature-")
                    || matches_long_opt_prefix(opt_name, b"add-header", b"add")
                    || matches_long_opt_prefix(opt_name, b"start-number", b"start")
                    || matches_long_opt_prefix(opt_name, b"filename-max-length", b"filen")
                {
                    if val_opt.is_some() {
                        i += 1;
                    } else {
                        if i + 1 >= args.len() {
                            return Err(format!(
                                "git format-patch option {} requires a value argument",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                        i += 2;
                    }
                    continue;
                }
                if FORMAT_PATCH_BOOL_LONG_OPTS.contains(&opt_name) {
                    if val_opt.is_some() {
                        return Err(format!(
                            "git format-patch flag {} does not accept a value",
                            String::from_utf8_lossy(bytes)
                        ));
                    }
                    i += 1;
                    continue;
                }
                return Err(format!(
                    "unsupported git format-patch option {} is rejected in test repo",
                    String::from_utf8_lossy(bytes)
                ));
            }
            if let Some(cluster) = bytes.strip_prefix(b"-") {
                if cluster.is_empty() {
                    return Err(
                        "unsupported git format-patch short option - is rejected in test repo"
                            .to_string(),
                    );
                }
                // 允许 `-1` / `-10` 等提交数量简写
                if cluster.iter().all(u8::is_ascii_digit) {
                    i += 1;
                    continue;
                }
                let mut consumed = 1usize;
                for (pos, &ch) in cluster.iter().enumerate() {
                    match ch {
                        b'k' | b's' | b'q' | b'n' | b'N' | b'p' | b'u' | b'w' | b'b' | b'M'
                        | b'C' | b'B' | b'D' | b'R' => {}
                        b'o' => {
                            let attached = &cluster[pos + 1..];
                            if !attached.is_empty() {
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    attached,
                                    "format-patch -o<dir>",
                                    true,
                                )?;
                            } else {
                                let next = args.get(i + 1).ok_or_else(|| {
                                    "git format-patch -o/--output-directory requires a path argument"
                                        .to_string()
                                })?;
                                validate_flag_path_within_root(
                                    canonical_root,
                                    effective_cwd,
                                    next.as_encoded_bytes(),
                                    "format-patch -o",
                                    true,
                                )?;
                                consumed = 2;
                            }
                            break;
                        }
                        b'v' => {
                            let attached = &cluster[pos + 1..];
                            if attached.is_empty() {
                                if i + 1 >= args.len() {
                                    return Err(
                                        "git format-patch -v requires a reroll count argument"
                                            .to_string(),
                                    );
                                }
                                consumed = 2;
                            }
                            break;
                        }
                        _ => {
                            return Err(format!(
                                "unsupported git format-patch short option {} is rejected in test repo",
                                String::from_utf8_lossy(bytes)
                            ));
                        }
                    }
                }
                i += consumed;
                continue;
            }
            i += 1;
        }
        Ok(())
    }

    fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
        let bytes = path.as_os_str().as_encoded_bytes();
        if let Some(unc_rest) = bytes.strip_prefix(b"\\\\?\\UNC\\") {
            let mut restored = Vec::with_capacity(2 + unc_rest.len());
            restored.extend_from_slice(b"\\\\");
            restored.extend_from_slice(unc_rest);
            if let Ok(p) = platform::path_buf_from_raw_bytes(&restored) {
                return p;
            }
        } else if let Some(p) = bytes
            .strip_prefix(b"\\\\?\\")
            .and_then(|stripped| platform::path_buf_from_raw_bytes(stripped).ok())
        {
            return p;
        }
        path.to_path_buf()
    }

    fn build_ceiling_directories_env(base_dir: &Path, canonical_root: &Path) -> Option<OsString> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        for parent in [base_dir.parent(), canonical_root.parent()]
            .into_iter()
            .flatten()
        {
            let normalized = strip_windows_verbatim_prefix(parent);
            if !dirs.contains(&normalized) {
                dirs.push(normalized);
            }
            if !dirs.iter().any(|d| d == parent) {
                dirs.push(parent.to_path_buf());
            }
        }
        if dirs.is_empty() {
            return None;
        }
        std::env::join_paths(dirs).ok()
    }

    fn verify_rev_parse_path_within_root(
        canonical_root: &Path,
        effective_cwd: &Path,
        label: &str,
        raw_bytes: &[u8],
    ) -> Result<(), String> {
        let raw_path = platform::path_buf_from_raw_bytes(raw_bytes)
            .map_err(|err| format!("decode raw path bytes from git rev-parse {label}: {err}"))?;
        let resolved = if raw_path.is_relative() {
            effective_cwd.join(&raw_path)
        } else {
            raw_path
        };
        let canonical = fs::canonicalize(&resolved).map_err(|err| {
            format!(
                "failed to canonicalize {label} {}: {err}",
                resolved.display()
            )
        })?;
        if !canonical.starts_with(canonical_root) {
            return Err(format!(
                "{label} {} escaped test base_dir {}",
                canonical.display(),
                canonical_root.display()
            ));
        }
        Ok(())
    }

    struct TestRepoDir {
        base_dir: platform::ExclusiveTempDir,
        path: PathBuf,
        empty_gitconfig: PathBuf,
    }

    impl TestRepoDir {
        fn new(prefix: &str) -> Self {
            let base_dir =
                platform::ExclusiveTempDir::new_or_panic(&format!("turret_10a2_{prefix}"));
            let repo_dir = base_dir.path().join("repo");
            fs::create_dir(&repo_dir).expect("create temp test repo directory");
            let empty_gitconfig = base_dir.path().join("empty.gitconfig");
            fs::write(&empty_gitconfig, "").expect("create isolated gitconfig");
            Self {
                base_dir,
                path: repo_dir,
                empty_gitconfig,
            }
        }

        fn base_dir(&self) -> &Path {
            self.base_dir.path()
        }

        fn verify_rev_parse_within_root(
            &self,
            canonical_root: &Path,
            effective_cwd: &Path,
            explicit_git_dir: Option<&OsStr>,
            explicit_work_tree: Option<&OsStr>,
        ) -> Result<(), String> {
            self.verify_rev_parse_within_root_with_ceiling(
                canonical_root,
                effective_cwd,
                explicit_git_dir,
                explicit_work_tree,
                None,
            )
        }

        fn verify_rev_parse_within_root_with_ceiling(
            &self,
            canonical_root: &Path,
            effective_cwd: &Path,
            explicit_git_dir: Option<&OsStr>,
            explicit_work_tree: Option<&OsStr>,
            ceiling_dirs: Option<&OsStr>,
        ) -> Result<(), String> {
            let mut base_flags: Vec<OsString> = vec![OsString::from("--no-optional-locks")];
            if let Some(gd) = explicit_git_dir {
                let mut flag = OsString::from("--git-dir=");
                flag.push(gd);
                base_flags.push(flag);
            }
            if let Some(wt) = explicit_work_tree {
                let mut flag = OsString::from("--work-tree=");
                flag.push(wt);
                base_flags.push(flag);
            }

            let mut query_args = base_flags.clone();
            query_args.push(OsString::from("rev-parse"));
            query_args.push(OsString::from("--git-dir"));
            query_args.push(OsString::from("--git-common-dir"));
            query_args.push(OsString::from("--is-inside-work-tree"));
            query_args.push(OsString::from("--is-bare-repository"));
            let query_refs: Vec<&OsStr> = query_args.iter().map(OsString::as_os_str).collect();

            let out = try_run_test_git_with_ceiling(
                effective_cwd,
                &self.empty_gitconfig,
                &query_refs,
                ceiling_dirs,
            )?;
            if !out.status.success() {
                return Err(format!(
                    "git rev-parse failed in {}: {}",
                    effective_cwd.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }

            let lines: Vec<&[u8]> = out
                .stdout
                .split(|&b| b == b'\n')
                .map(|line| trim_ascii_bytes(line.strip_suffix(b"\r").unwrap_or(line)))
                .filter(|line| !line.is_empty())
                .collect();
            if lines.len() != 4 {
                return Err(format!(
                    "unexpected rev-parse output line count {} in {}",
                    lines.len(),
                    effective_cwd.display()
                ));
            }

            for (label, raw_bytes) in [("--git-dir", lines[0]), ("--git-common-dir", lines[1])] {
                verify_rev_parse_path_within_root(canonical_root, effective_cwd, label, raw_bytes)?;
            }

            let inside_work_tree = match lines[2] {
                b"true" => true,
                b"false" => false,
                other => {
                    return Err(format!(
                        "unexpected --is-inside-work-tree value '{}' in {}",
                        String::from_utf8_lossy(other),
                        effective_cwd.display()
                    ));
                }
            };
            let is_bare = match lines[3] {
                b"true" => true,
                b"false" => false,
                other => {
                    return Err(format!(
                        "unexpected --is-bare-repository value '{}' in {}",
                        String::from_utf8_lossy(other),
                        effective_cwd.display()
                    ));
                }
            };

            if !inside_work_tree {
                if !is_bare {
                    return Err(format!(
                        "non-bare repository command outside work tree in {} is rejected (--is-inside-work-tree=false, --is-bare-repository=false)",
                        effective_cwd.display()
                    ));
                }
                return Ok(());
            }

            let mut top_args = base_flags;
            top_args.push(OsString::from("rev-parse"));
            top_args.push(OsString::from("--show-toplevel"));
            let top_refs: Vec<&OsStr> = top_args.iter().map(OsString::as_os_str).collect();
            let top_out = try_run_test_git_with_ceiling(
                effective_cwd,
                &self.empty_gitconfig,
                &top_refs,
                ceiling_dirs,
            )?;
            if !top_out.status.success() {
                return Err(format!(
                    "git rev-parse --show-toplevel failed in {}: {}",
                    effective_cwd.display(),
                    String::from_utf8_lossy(&top_out.stderr).trim()
                ));
            }
            let trimmed = trim_ascii_bytes(&top_out.stdout);
            verify_rev_parse_path_within_root(
                canonical_root,
                effective_cwd,
                "--show-toplevel",
                trimmed,
            )?;

            Ok(())
        }

        /// 校验 `git init` 目标目录：若目标及其至夹具根方向已存在 `.git`、裸仓标记、显式 `--git-dir`
        /// 或在夹具边界内 `rev-parse` 探测到已有仓库，强制核验三项仓界，阻止重新初始化外部仓库
        fn verify_init_target_within_root(
            &self,
            canonical_root: &Path,
            parsed: &ParsedGitInvocation<'_>,
        ) -> Result<(), String> {
            let target_dir = parsed
                .init_target_dir
                .as_deref()
                .unwrap_or(&parsed.effective_cwd);
            let mut must_verify_existing = false;

            let mut walk = Some(target_dir);
            while let Some(dir) = walk {
                if !dir.starts_with(canonical_root) {
                    break;
                }
                let dot_git = dir.join(".git");
                if fs::symlink_metadata(&dot_git).is_ok() {
                    resolve_and_verify_path_within_root(
                        canonical_root,
                        dir,
                        Path::new(".git"),
                        false,
                    )
                    .map_err(|err| format!("existing .git under init target rejected: {err}"))?;
                    must_verify_existing = true;
                }
                if dir == canonical_root {
                    break;
                }
                walk = dir.parent();
            }

            if fs::symlink_metadata(target_dir.join("HEAD")).is_ok() {
                must_verify_existing = true;
            }

            if let Some(ref gd) = parsed.explicit_git_dir {
                let resolved_gd = resolve_and_verify_path_within_root(
                    canonical_root,
                    &parsed.effective_cwd,
                    Path::new(gd),
                    false,
                )?;
                if fs::symlink_metadata(&resolved_gd).is_ok_and(|meta| {
                    !meta.is_dir() || fs::symlink_metadata(resolved_gd.join("HEAD")).is_ok()
                }) {
                    must_verify_existing = true;
                }
            }

            let mut probe_cwd: &Path = &parsed.effective_cwd;
            let mut cursor = Some(target_dir);
            while let Some(dir) = cursor {
                if !dir.starts_with(canonical_root) {
                    break;
                }
                if dir.is_dir() {
                    probe_cwd = dir;
                    break;
                }
                if dir == canonical_root {
                    break;
                }
                cursor = dir.parent();
            }

            let ceiling = build_ceiling_directories_env(self.base_dir(), canonical_root);

            if let Some(sep_dir) = parsed.init_separate_git_dir.as_deref().filter(|sep_dir| {
                fs::symlink_metadata(sep_dir).is_ok_and(|meta| {
                    !meta.is_dir()
                        || fs::symlink_metadata(sep_dir.join("HEAD")).is_ok()
                        || fs::symlink_metadata(sep_dir.join("commondir")).is_ok()
                })
            }) {
                let sep_clean = strip_windows_verbatim_prefix(sep_dir);
                self.verify_rev_parse_within_root_with_ceiling(
                    canonical_root,
                    probe_cwd,
                    Some(sep_clean.as_os_str()),
                    parsed.explicit_work_tree.as_deref(),
                    ceiling.as_deref(),
                )?;
            }

            if must_verify_existing {
                return self.verify_rev_parse_within_root_with_ceiling(
                    canonical_root,
                    probe_cwd,
                    parsed.explicit_git_dir.as_deref(),
                    parsed.explicit_work_tree.as_deref(),
                    ceiling.as_deref(),
                );
            }

            let mut probe_args: Vec<OsString> = vec![OsString::from("--no-optional-locks")];
            if let Some(ref gd) = parsed.explicit_git_dir {
                let mut flag = OsString::from("--git-dir=");
                flag.push(gd);
                probe_args.push(flag);
            }
            if let Some(ref wt) = parsed.explicit_work_tree {
                let mut flag = OsString::from("--work-tree=");
                flag.push(wt);
                probe_args.push(flag);
            }
            probe_args.push(OsString::from("rev-parse"));
            probe_args.push(OsString::from("--git-dir"));
            let probe_refs: Vec<&OsStr> = probe_args.iter().map(OsString::as_os_str).collect();
            let probe_out = try_run_test_git_with_ceiling(
                probe_cwd,
                &self.empty_gitconfig,
                &probe_refs,
                ceiling.as_deref(),
            )?;
            if probe_out.status.success() {
                self.verify_rev_parse_within_root_with_ceiling(
                    canonical_root,
                    probe_cwd,
                    parsed.explicit_git_dir.as_deref(),
                    parsed.explicit_work_tree.as_deref(),
                    ceiling.as_deref(),
                )?;
            }
            Ok(())
        }

        fn try_git(&self, args: &[&str]) -> Result<std::process::Output, String> {
            let os_args: Vec<&OsStr> = args.iter().map(|s| OsStr::new(*s)).collect();
            let canonical_root = fs::canonicalize(self.base_dir()).map_err(|err| {
                format!(
                    "canonicalize test base_dir {}: {err}",
                    self.base_dir().display()
                )
            })?;
            let canonical_cwd = fs::canonicalize(&self.path).map_err(|err| {
                format!("canonicalize test repo cwd {}: {err}", self.path.display())
            })?;
            if !canonical_cwd.starts_with(&canonical_root) {
                return Err(format!(
                    "Test cwd {} escaped base_dir {}",
                    canonical_cwd.display(),
                    canonical_root.display()
                ));
            }

            let parsed = validate_git_args_within_root(&canonical_root, &canonical_cwd, &os_args)?;
            if matches!(parsed.subcommand, Some(b"init" | b"init-db")) {
                self.verify_init_target_within_root(&canonical_root, &parsed)?;
            } else if parsed.subcommand != Some(b"clone") {
                self.verify_rev_parse_within_root(
                    &canonical_root,
                    &parsed.effective_cwd,
                    parsed.explicit_git_dir.as_deref(),
                    parsed.explicit_work_tree.as_deref(),
                )?;
            }

            try_run_test_git(&self.path, &self.empty_gitconfig, &os_args)
        }

        fn git(&self, args: &[&str]) -> std::process::Output {
            self.try_git(args).unwrap_or_else(|err| panic!("{err}"))
        }

        fn git_ok(&self, args: &[&str]) {
            let out = self.git(args);
            assert!(
                out.status.success(),
                "git {:?} failed: stdout={}, stderr={}",
                args,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn try_write_file(&self, rel: &str, content: &str) -> Result<(), String> {
            if rel.is_empty() {
                return Err("write_file path cannot be empty".to_string());
            }
            let rel_path = Path::new(rel);
            if rel_path.is_absolute() {
                return Err(format!("write_file requires relative path, got {rel}"));
            }

            let mut segments: Vec<&OsStr> = Vec::new();
            for comp in rel_path.components() {
                match comp {
                    Component::CurDir => {}
                    Component::Normal(seg) => segments.push(seg),
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err(format!(
                            "write_file refuses invalid path component in {rel}"
                        ));
                    }
                }
            }
            if segments.is_empty() {
                return Err(format!("write_file requires a file path, got {rel}"));
            }

            let canonical_base = fs::canonicalize(self.base_dir()).map_err(|err| {
                format!(
                    "canonicalize test base_dir {}: {err}",
                    self.base_dir().display()
                )
            })?;
            let canonical_repo = fs::canonicalize(&self.path)
                .map_err(|err| format!("canonicalize test repo {}: {err}", self.path.display()))?;
            if !canonical_repo.starts_with(&canonical_base) {
                return Err(format!(
                    "test repo {} escaped base_dir {}",
                    canonical_repo.display(),
                    canonical_base.display()
                ));
            }

            let mut cur = canonical_repo.clone();
            for &seg in &segments[..segments.len() - 1] {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(format!(
                                "write_file refuses symlink directory {}",
                                cur.display()
                            ));
                        }
                        if !meta.is_dir() {
                            return Err(format!(
                                "write_file expected directory at {}",
                                cur.display()
                            ));
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {
                        fs::create_dir(&cur).map_err(|create_err| {
                            format!("create directory {}: {create_err}", cur.display())
                        })?;
                    }
                    Err(err) => {
                        return Err(format!("inspect directory {}: {err}", cur.display()));
                    }
                }
            }

            let canonical_parent = fs::canonicalize(&cur)
                .map_err(|err| format!("canonicalize test file parent {}: {err}", cur.display()))?;
            if !canonical_parent.starts_with(&canonical_repo) {
                return Err(format!(
                    "write_file parent {} escaped repo {}",
                    canonical_parent.display(),
                    canonical_repo.display()
                ));
            }

            let target = cur.join(segments[segments.len() - 1]);
            match fs::symlink_metadata(&target) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(format!(
                            "write_file refuses leaf symlink {}",
                            target.display()
                        ));
                    }
                    if !meta.is_file() {
                        return Err(format!(
                            "write_file target {} is not a regular file",
                            target.display()
                        ));
                    }
                    let canonical_target = fs::canonicalize(&target).map_err(|err| {
                        format!("canonicalize test target {}: {err}", target.display())
                    })?;
                    if !canonical_target.starts_with(&canonical_repo) {
                        return Err(format!(
                            "write_file target {} escaped repo {}",
                            canonical_target.display(),
                            canonical_repo.display()
                        ));
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!("inspect target {}: {err}", target.display()));
                }
            }

            fs::write(&target, content)
                .map_err(|err| format!("write test file {}: {err}", target.display()))
        }

        fn write_file(&self, rel: &str, content: &str) {
            self.try_write_file(rel, content)
                .unwrap_or_else(|err| panic!("{err}"));
        }
    }

    fn try_run_test_git(
        cwd: &Path,
        empty_gitconfig: &Path,
        args: &[&OsStr],
    ) -> Result<std::process::Output, String> {
        try_run_test_git_with_ceiling(cwd, empty_gitconfig, args, None)
    }

    fn try_run_test_git_with_ceiling(
        cwd: &Path,
        empty_gitconfig: &Path,
        args: &[&OsStr],
        ceiling_dirs: Option<&OsStr>,
    ) -> Result<std::process::Output, String> {
        let env_state = EnvFixState::shared();
        let git_program = env_state.resolve_git_program_os(None);
        let policy_spec = platform::build_git_command_spec(
            platform::current_platform(),
            None,
            &[],
            None,
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let mut cmd = std::process::Command::new(&git_program);
        cmd.args(args);
        cmd.current_dir(cwd);
        platform::strip_inherited_git_env(&mut cmd);
        platform::apply_platform_process_flags(&mut cmd, &policy_spec.policy);
        cmd.env("PATH", env_state.merged_path_env());
        if let Some(ceiling) = ceiling_dirs {
            cmd.env("GIT_CEILING_DIRECTORIES", ceiling);
        }
        cmd.env("GIT_DEFAULT_HASH", "sha1");
        cmd.env("GIT_CONFIG_GLOBAL", empty_gitconfig);
        cmd.env("GIT_CONFIG_SYSTEM", empty_gitconfig);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.env("GIT_AUTHOR_NAME", "Turret Test");
        cmd.env("GIT_AUTHOR_EMAIL", "turret@example.com");
        cmd.env("GIT_COMMITTER_NAME", "Turret Test");
        cmd.env("GIT_COMMITTER_EMAIL", "turret@example.com");
        cmd.env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z");
        cmd.env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
        cmd.output()
            .map_err(|err| format!("spawn test git command in {}: {err}", cwd.display()))
    }

    fn init_real_repo(prefix: &str) -> TestRepoDir {
        let repo = TestRepoDir::new(prefix);
        repo.git_ok(&["init", "--template="]);
        repo.git_ok(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repo
    }

    #[test]
    fn resolve_git_paths_handles_standard_and_linked_worktree_cases() {
        let dir = TestRepoDir::new("paths");
        let missing = dir.base_dir().join("missing");
        let err = resolve_git_paths(&missing).expect_err("missing path should fail");
        assert_eq!(err.code, AppErrorCode::InvalidInput);

        // 标准 .git 目录
        let std_repo = dir.base_dir().join("std_repo");
        fs::create_dir_all(std_repo.join(".git")).expect("create standard .git dir");
        let resolved_std = resolve_git_paths(&std_repo).expect("resolve standard repo");
        assert_eq!(resolved_std.worktree_root, std_repo);
        assert_eq!(resolved_std.git_dir, std_repo.join(".git"));
        assert_eq!(resolved_std.common_dir, std_repo.join(".git"));
        assert!(!resolved_std.is_linked_worktree);

        // linked worktree（大小写混合 GitDir: + 相对路径 + commondir + gitdir 反向指针）
        let main_git = std_repo.join(".git");
        let wt_git = main_git.join("worktrees").join("wt1");
        fs::create_dir_all(&wt_git).expect("create worktree gitdir");
        fs::write(wt_git.join("commondir"), "../..\n").expect("write commondir");

        let wt_dir = dir.base_dir().join("wt_rel");
        fs::create_dir_all(&wt_dir).expect("create linked worktree root");
        let wt_git_file = wt_dir.join(".git");
        fs::write(
            wt_git.join("gitdir"),
            format!("{}\n", wt_git_file.display()),
        )
        .expect("write reverse gitdir pointer");
        fs::write(&wt_git_file, "GitDir: ../std_repo/.git/worktrees/wt1\r\n")
            .expect("write relative .git file");

        let resolved_wt_rel = resolve_git_paths(&wt_dir).expect("resolve relative worktree");
        assert!(resolved_wt_rel.is_linked_worktree);
        assert_eq!(resolved_wt_rel.git_dir, clean_lexical_path(&wt_git));
        assert_eq!(resolved_wt_rel.common_dir, clean_lexical_path(&main_git));

        // 绝对路径 linked worktree（具备 commondir + gitdir）应判定为 is_linked_worktree = true
        let wt_abs_git_dir = main_git.join("worktrees").join("wt_abs");
        fs::create_dir_all(&wt_abs_git_dir).expect("create abs worktree gitdir");
        fs::write(wt_abs_git_dir.join("commondir"), "../..\n").expect("write abs commondir");
        let wt_abs_real = dir.base_dir().join("wt_abs_real");
        fs::create_dir_all(&wt_abs_real).expect("create abs linked worktree root");
        let wt_abs_real_file = wt_abs_real.join(".git");
        fs::write(
            wt_abs_git_dir.join("gitdir"),
            format!("{}\n", wt_abs_real_file.display()),
        )
        .expect("write abs reverse gitdir pointer");
        fs::write(
            &wt_abs_real_file,
            format!("gitdir: {}\n", wt_abs_git_dir.display()),
        )
        .expect("write abs linked worktree .git file");
        let resolved_abs_wt = resolve_git_paths(&wt_abs_real).expect("resolve abs linked worktree");
        assert!(resolved_abs_wt.is_linked_worktree);
        assert_eq!(resolved_abs_wt.git_dir, clean_lexical_path(&wt_abs_git_dir));
        assert_eq!(resolved_abs_wt.common_dir, clean_lexical_path(&main_git));

        // `--separate-git-dir` 风格（.git 为文件但 git_dir == common_dir 且无 gitdir 反向指针）：必须判为 false
        let standalone_git = dir.base_dir().join("standalone_git");
        fs::create_dir_all(&standalone_git).expect("create standalone gitdir");
        let sep_wt = dir.base_dir().join("wt_separate_git_dir");
        fs::create_dir_all(&sep_wt).expect("create separate-git-dir worktree root");
        let sep_wt_git = sep_wt.join(".git");
        let abs_pointer = format!("gitdir: {}\n", standalone_git.display());
        fs::write(&sep_wt_git, abs_pointer).expect("write absolute .git file");

        let resolved_sep = resolve_git_paths(&sep_wt).expect("resolve separate-git-dir");
        assert!(!resolved_sep.is_linked_worktree);
        assert_eq!(resolved_sep.git_dir, clean_lexical_path(&standalone_git));
        assert_eq!(resolved_sep.common_dir, clean_lexical_path(&standalone_git));

        // 子模块风格（.git 指向主仓库 `.git/modules/sub1`，无 commondir 且无 gitdir 反向指针）：必须判为 false
        let submodule_git = main_git.join("modules").join("sub1");
        fs::create_dir_all(&submodule_git).expect("create submodule gitdir");
        let submodule_wt = dir.base_dir().join("sub1");
        fs::create_dir_all(&submodule_wt).expect("create submodule worktree");
        fs::write(
            submodule_wt.join(".git"),
            "gitdir: ../std_repo/.git/modules/sub1\n",
        )
        .expect("write submodule .git pointer");
        let resolved_sub = resolve_git_paths(&submodule_wt).expect("resolve submodule");
        assert!(!resolved_sub.is_linked_worktree);
        assert_eq!(resolved_sub.git_dir, clean_lexical_path(&submodule_git));
        assert_eq!(resolved_sub.common_dir, clean_lexical_path(&submodule_git));

        // 非法 .git 文件内容应拒收
        let bad_wt = dir.base_dir().join("bad_wt");
        fs::create_dir_all(&bad_wt).expect("create bad worktree root");
        fs::write(bad_wt.join(".git"), "not-a-gitdir\n").expect("write bad .git file");
        let bad_err = resolve_git_paths(&bad_wt).expect_err("invalid .git pointer should fail");
        assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn head_probing_supports_packed_refs_sha256_and_symbolic_ref_chain_limit() {
        let dir = TestRepoDir::new("refs");
        let git_dir = dir.path.join(".git");
        fs::create_dir_all(git_dir.join("refs/heads")).expect("create refs/heads");

        let sha1 = "0123456789abcdef0123456789abcdef01234567";
        let sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

        // 1. packed-refs + SHA-1 / SHA-256（含注释与 ^ peeled tag 行）
        let packed = format!(
            "# pack-refs with: peeled fully-peeled sorted\n\
             {sha1} refs/heads/release\n\
             ^{sha1}\n\
             {sha256} refs/heads/sha256-main\n"
        );
        fs::write(git_dir.join("packed-refs"), packed).expect("write packed-refs");

        let paths = resolve_git_paths(&dir.path).expect("resolve paths");

        fs::write(git_dir.join("HEAD"), "ref: refs/heads/release\n").expect("write HEAD");
        let (kind1, branch1, oid1) = probe_head_state(&paths).expect("probe packed sha1");
        assert_eq!(kind1, HeadKind::Normal);
        assert_eq!(branch1.as_deref(), Some("release"));
        assert_eq!(oid1.as_deref(), Some(sha1));

        fs::write(git_dir.join("HEAD"), "ref: refs/heads/sha256-main\n").expect("write HEAD");
        let (kind2, branch2, oid2) = probe_head_state(&paths).expect("probe packed sha256");
        assert_eq!(kind2, HeadKind::Normal);
        assert_eq!(branch2.as_deref(), Some("sha256-main"));
        assert_eq!(oid2.as_deref(), Some(sha256));

        // 2. Detached SHA-256
        fs::write(git_dir.join("HEAD"), format!("{sha256}\n")).expect("write detached sha256");
        let (kind3, branch3, oid3) = probe_head_state(&paths).expect("probe detached sha256");
        assert_eq!(kind3, HeadKind::Detached);
        assert_eq!(branch3, None);
        assert_eq!(oid3.as_deref(), Some(sha256));

        // 3. 多层符号引用链（深度 3 成功，深度 >= 8 拒收）
        let head_file = git_dir.join("HEAD");
        let alias1_file = git_dir.join("refs/heads/alias1");
        let alias2_file = git_dir.join("refs/heads/alias2");
        fs::write(&head_file, "ref: refs/heads/alias1\n").expect("write HEAD");
        fs::write(&alias1_file, "ref: refs/heads/alias2\n").expect("write alias1");
        fs::write(&alias2_file, "ref: refs/heads/release\n").expect("write alias2");
        let (kind4, branch4, oid4) = probe_head_state(&paths).expect("probe chained symref");
        assert_eq!(kind4, HeadKind::Normal);
        assert_eq!(branch4.as_deref(), Some("alias1"));
        assert_eq!(oid4.as_deref(), Some(sha1));

        // 构造环形符号引用验证深度保护
        fs::write(&alias2_file, "ref: refs/heads/alias1\n").expect("create symref loop");
        let loop_err = probe_head_state(&paths).expect_err("cyclic symref must fail");
        assert_eq!(loop_err.code, AppErrorCode::InvalidInput);

        // 4. packed-refs 含全角空格 U+3000 分支名与含非法 UTF-8 的无关引用行（不崩溃且精确匹配）
        let unicode_space_branch = "refs/heads/feat\u{3000}branch";
        let trailing_unicode_branch = "refs/heads/end\u{3000}";
        let mut raw_packed = Vec::new();
        raw_packed.extend_from_slice(b"# pack-refs with: peeled fully-peeled\n");
        raw_packed.extend_from_slice(format!("{sha1} refs/heads/bad-\n").as_bytes());
        // 写入含非法 UTF-8 字节的无关引用行
        raw_packed.extend_from_slice(sha1.as_bytes());
        raw_packed.extend_from_slice(b" refs/heads/invalid-\xff\xfe-ref\n");
        raw_packed.extend_from_slice(format!("{sha1} {unicode_space_branch}\n").as_bytes());
        raw_packed.extend_from_slice(format!("{sha256} {trailing_unicode_branch}\r\n").as_bytes());
        fs::write(git_dir.join("packed-refs"), &raw_packed).expect("write raw packed-refs");

        assert_eq!(
            find_in_packed_refs_bytes(&raw_packed, unicode_space_branch.as_bytes()).as_deref(),
            Some(sha1)
        );
        assert_eq!(
            find_in_packed_refs_bytes(&raw_packed, trailing_unicode_branch.as_bytes()).as_deref(),
            Some(sha256)
        );

        fs::write(&head_file, format!("ref: {unicode_space_branch}\n"))
            .expect("write unicode HEAD");
        let (kind_u, branch_u, oid_u) =
            probe_head_state(&paths).expect("probe packed ref with U+3000 and invalid utf8 peer");
        assert_eq!(kind_u, HeadKind::Normal);
        assert_eq!(branch_u.as_deref(), Some("feat\u{3000}branch"));
        assert_eq!(oid_u.as_deref(), Some(sha1));

        fs::write(&head_file, format!("ref: {trailing_unicode_branch}\n"))
            .expect("write trailing U+3000 HEAD");
        let (kind_tu, branch_tu, oid_tu) =
            probe_head_state(&paths).expect("probe trailing U+3000 branch");
        assert_eq!(kind_tu, HeadKind::Normal);
        assert_eq!(branch_tu.as_deref(), Some("end\u{3000}"));
        assert_eq!(oid_tu.as_deref(), Some(sha256));
    }

    #[test]
    fn head_probing_falls_back_on_reftable_and_invalid_placeholder_without_misreporting_unborn() {
        // 1. 构造 `.invalid` 占位而无真实 reftable 后端时，绝不能误报为 HeadKind::Unborn
        let broken_repo = init_real_repo("invalid_placeholder");
        broken_repo.write_file("a.txt", "v1\n");
        broken_repo.git_ok(&["add", "a.txt"]);
        broken_repo.git_ok(&["commit", "-m", "init"]);
        fs::write(
            broken_repo.path.join(".git").join("HEAD"),
            "ref: refs/heads/.invalid\n",
        )
        .expect("write .invalid HEAD");
        let err = probe_repo_state(&broken_repo.path)
            .expect_err(".invalid without backend must never misreport HeadKind::Unborn");
        assert_eq!(err.code, AppErrorCode::InvalidInput);

        // 2. 若宿主 Git 支持 `--ref-format=reftable`（Git >= 2.45），验证真实 reftable 仓库全链路探测
        let rt_repo = TestRepoDir::new("reftable_real");
        let init_out = rt_repo.git(&["init", "--template=", "--ref-format=reftable"]);
        if init_out.status.success() {
            rt_repo.git_ok(&["symbolic-ref", "HEAD", "refs/heads/main"]);
            let p_unborn = probe_repo_state(&rt_repo.path).expect("probe unborn reftable");
            assert_eq!(p_unborn.head_kind, HeadKind::Unborn);
            assert_eq!(p_unborn.head_branch.as_deref(), Some("main"));
            assert_eq!(p_unborn.head_oid, None);

            rt_repo.write_file("rt.txt", "hello reftable\n");
            rt_repo.git_ok(&["add", "rt.txt"]);
            rt_repo.git_ok(&["commit", "-m", "reftable commit"]);
            let rev_out = rt_repo.git(&["rev-parse", "HEAD"]);
            let expected_oid = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();

            let p_normal = probe_repo_state(&rt_repo.path).expect("probe committed reftable");
            assert_eq!(p_normal.head_kind, HeadKind::Normal);
            assert_eq!(p_normal.head_branch.as_deref(), Some("main"));
            assert_eq!(p_normal.head_oid.as_deref(), Some(expected_oid.as_str()));
        }
    }

    #[test]
    fn porcelain_z_parser_handles_renames_copies_conflicts_and_sorting() {
        let mut payload = Vec::new();
        // R 与 C 在 -z 模式下附带第二条原路径，后继路径不得错位
        payload.extend_from_slice(b"R  dir/new name.rs\0dir/old name.rs\0");
        payload.extend_from_slice(b"C  copy target.txt\0copy source.txt\0");
        payload.extend_from_slice(b"UU z_conflict.txt\0");
        payload.extend_from_slice(b"AA a_conflict.txt\0");
        payload.extend_from_slice(b"DD d_conflict.txt\0");
        payload.extend_from_slice(b"AU au_conflict.txt\0");
        payload.extend_from_slice(b"UA ua_conflict.txt\0");
        payload.extend_from_slice(b"DU du_conflict.txt\0");
        payload.extend_from_slice(b"UD ud_conflict.txt\0");
        payload.extend_from_slice(b"UU a_conflict.txt\0");
        payload.extend_from_slice(b"?? untracked \xE4\xB8\xAD\xE6\x96\x87.txt\0");

        let parsed = parse_porcelain_z(&payload).expect("parse porcelain -z");
        assert!(parsed.has_staged_changes);
        assert!(parsed.has_unstaged_changes);
        assert_eq!(
            parsed.conflicted_paths,
            vec![
                "a_conflict.txt",
                "au_conflict.txt",
                "d_conflict.txt",
                "du_conflict.txt",
                "ua_conflict.txt",
                "ud_conflict.txt",
                "z_conflict.txt",
            ]
        );

        // 仅冲突条目时，staged/unstaged 保持 false
        let only_conflict = b"UU conflict.txt\0";
        let conflict_summary = parse_porcelain_z(only_conflict).expect("parse conflict only");
        assert!(!conflict_summary.has_staged_changes);
        assert!(!conflict_summary.has_unstaged_changes);
        assert_eq!(conflict_summary.conflicted_paths, vec!["conflict.txt"]);

        // 格式错误记录报错
        let malformed = b"M\0";
        let err = parse_porcelain_z(malformed).expect_err("malformed record should error");
        assert_eq!(err.code, AppErrorCode::GitCliFailed);

        // 非 UTF-8 原始字节冲突路径无损去重与可逆往返：`a\xff` 与 `a\xfe` 不可合并为同一个条目，重复 `a\xff` 才去重
        let non_utf8_payload = b"UU a\xff\0UU a\xfe\0UU a\xff\0";
        let non_utf8_parsed =
            parse_porcelain_z(non_utf8_payload).expect("parse non-utf8 conflicts");
        assert_eq!(non_utf8_parsed.conflicted_paths.len(), 2);
        assert_eq!(
            non_utf8_parsed.conflicted_paths,
            vec!["a\u{FFFD}".to_string(), "a\u{FFFD}".to_string()]
        );
        assert_eq!(non_utf8_parsed.conflict_raw_paths.len(), 2);
        assert_ne!(
            non_utf8_parsed.conflict_raw_paths[0],
            non_utf8_parsed.conflict_raw_paths[1]
        );
        assert_eq!(
            non_utf8_parsed.conflict_raw_paths[0].to_bytes().unwrap(),
            b"a\xfe"
        );
        assert_eq!(
            non_utf8_parsed.conflict_raw_paths[1].to_bytes().unwrap(),
            b"a\xff"
        );
    }

    #[test]
    fn allowed_actions_matrix_and_validation_rejections_cover_all_states() {
        struct Case {
            name: &'static str,
            head_oid: Option<&'static str>,
            op: RepoOperationKind,
            conflicts: u32,
            staged: bool,
            unstaged: bool,
            expected: AllowedActions,
        }

        let oid = Some("0123456789abcdef0123456789abcdef01234567");
        let cases = [
            Case {
                name: "unborn_clean",
                head_oid: None,
                op: RepoOperationKind::None,
                conflicts: 0,
                staged: false,
                unstaged: false,
                expected: AllowedActions {
                    has_staged_changes: false,
                    can_commit: false,
                    can_stage: false,
                    can_unstage: false,
                    can_continue_operation: false,
                    can_skip_operation: false,
                    can_abort_operation: false,
                    can_create_branch_at_head: false,
                },
            },
            Case {
                name: "normal_staged_and_unstaged",
                head_oid: oid,
                op: RepoOperationKind::None,
                conflicts: 0,
                staged: true,
                unstaged: true,
                expected: AllowedActions {
                    has_staged_changes: true,
                    can_commit: true,
                    can_stage: true,
                    can_unstage: true,
                    can_continue_operation: false,
                    can_skip_operation: false,
                    can_abort_operation: false,
                    can_create_branch_at_head: true,
                },
            },
            Case {
                name: "detached_unstaged_only",
                head_oid: oid,
                op: RepoOperationKind::None,
                conflicts: 0,
                staged: false,
                unstaged: true,
                expected: AllowedActions {
                    has_staged_changes: false,
                    can_commit: false,
                    can_stage: true,
                    can_unstage: false,
                    can_continue_operation: false,
                    can_skip_operation: false,
                    can_abort_operation: false,
                    can_create_branch_at_head: true,
                },
            },
            Case {
                name: "merging_conflicted",
                head_oid: oid,
                op: RepoOperationKind::Merging,
                conflicts: 2,
                staged: false,
                unstaged: false,
                expected: AllowedActions {
                    has_staged_changes: false,
                    can_commit: false,
                    can_stage: true,
                    can_unstage: false,
                    can_continue_operation: false,
                    can_skip_operation: false,
                    can_abort_operation: true,
                    can_create_branch_at_head: true,
                },
            },
            Case {
                name: "merging_clean_without_extra_staged_allows_commit_never_skip",
                head_oid: oid,
                op: RepoOperationKind::Merging,
                conflicts: 0,
                staged: false,
                unstaged: false,
                expected: AllowedActions {
                    has_staged_changes: false,
                    can_commit: true,
                    can_stage: false,
                    can_unstage: false,
                    can_continue_operation: true,
                    can_skip_operation: false,
                    can_abort_operation: true,
                    can_create_branch_at_head: true,
                },
            },
            Case {
                name: "rebasing_conflicted_allows_skip_and_abort",
                head_oid: oid,
                op: RepoOperationKind::Rebasing,
                conflicts: 1,
                staged: true,
                unstaged: false,
                expected: AllowedActions {
                    has_staged_changes: true,
                    can_commit: false,
                    can_stage: true,
                    can_unstage: true,
                    can_continue_operation: false,
                    can_skip_operation: true,
                    can_abort_operation: true,
                    can_create_branch_at_head: true,
                },
            },
            Case {
                name: "cherry_picking_clean_allows_continue_skip_abort",
                head_oid: oid,
                op: RepoOperationKind::CherryPicking,
                conflicts: 0,
                staged: true,
                unstaged: false,
                expected: AllowedActions {
                    has_staged_changes: true,
                    can_commit: true,
                    can_stage: false,
                    can_unstage: true,
                    can_continue_operation: true,
                    can_skip_operation: true,
                    can_abort_operation: true,
                    can_create_branch_at_head: true,
                },
            },
            Case {
                name: "reverting_conflicted",
                head_oid: oid,
                op: RepoOperationKind::Reverting,
                conflicts: 1,
                staged: false,
                unstaged: true,
                expected: AllowedActions {
                    has_staged_changes: false,
                    can_commit: false,
                    can_stage: true,
                    can_unstage: false,
                    can_continue_operation: false,
                    can_skip_operation: true,
                    can_abort_operation: true,
                    can_create_branch_at_head: true,
                },
            },
        ];

        for case in &cases {
            let actual = compute_allowed_actions(
                case.head_oid,
                case.op,
                case.conflicts,
                case.staged,
                case.unstaged,
            );
            assert_eq!(actual, case.expected, "case {}", case.name);
        }

        // 校验 validate_state_action 非法与冲突拒收分支
        let make_probe = |head_kind: HeadKind,
                          head_oid: Option<&str>,
                          op: RepoOperationKind,
                          conflicts: u32,
                          staged: bool,
                          unstaged: bool| RepoStateProbe {
            paths: RepoGitPaths {
                worktree_root: PathBuf::from("/tmp/repo"),
                git_dir: PathBuf::from("/tmp/repo/.git"),
                common_dir: PathBuf::from("/tmp/repo/.git"),
                is_linked_worktree: false,
            },
            head_kind,
            head_branch: (head_kind != HeadKind::Detached).then(|| "main".to_string()),
            head_oid: head_oid.map(ToString::to_string),
            operation_kind: op,
            operation_step: None,
            operation_total: None,
            conflicted_paths: (0..conflicts).map(|i| format!("c{i}.txt")).collect(),
            conflict_raw_paths: (0..conflicts)
                .map(|i| GitRawPath::from_git_str(&format!("c{i}.txt")))
                .collect(),
            conflict_count: conflicts,
            has_staged_changes: staged,
            has_unstaged_changes: unstaged,
            allowed_actions: compute_allowed_actions(head_oid, op, conflicts, staged, unstaged),
        };

        let unborn = make_probe(
            HeadKind::Unborn,
            None,
            RepoOperationKind::None,
            0,
            false,
            false,
        );
        assert_eq!(
            validate_state_action(&unborn, StateAction::CreateBranchAtHead)
                .expect_err("unborn cannot create branch")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_state_action(&unborn, StateAction::Commit)
                .expect_err("clean unborn cannot commit")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_state_action(&unborn, StateAction::Stage)
                .expect_err("clean unborn cannot stage")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            validate_state_action(&unborn, StateAction::Unstage)
                .expect_err("clean unborn cannot unstage")
                .code,
            AppErrorCode::InvalidInput
        );
        for exit in [
            OperationExitAction::Continue,
            OperationExitAction::Skip,
            OperationExitAction::Abort,
        ] {
            assert_eq!(
                validate_state_action(&unborn, StateAction::Operation(exit))
                    .expect_err("none op rejects exit action")
                    .code,
                AppErrorCode::InvalidInput
            );
        }

        let merging_conflict = make_probe(
            HeadKind::Normal,
            oid,
            RepoOperationKind::Merging,
            1,
            false,
            false,
        );
        let err_commit =
            validate_state_action(&merging_conflict, StateAction::Commit).expect_err("conflict");
        assert_eq!(err_commit.code, AppErrorCode::RepoConflict);
        let err_cont = validate_state_action(
            &merging_conflict,
            StateAction::Operation(OperationExitAction::Continue),
        )
        .expect_err("conflict blocks continue");
        assert_eq!(err_cont.code, AppErrorCode::RepoConflict);
        let err_skip = validate_state_action(
            &merging_conflict,
            StateAction::Operation(OperationExitAction::Skip),
        )
        .expect_err("merging must reject skip");
        assert_eq!(err_skip.code, AppErrorCode::InvalidInput);
        let abort_res = validate_state_action(
            &merging_conflict,
            StateAction::Operation(OperationExitAction::Abort),
        );
        assert!(abort_res.is_ok());

        let merging_clean = make_probe(
            HeadKind::Normal,
            oid,
            RepoOperationKind::Merging,
            0,
            false,
            false,
        );
        assert!(validate_state_action(&merging_clean, StateAction::Commit).is_ok());
        let cont_clean = validate_state_action(
            &merging_clean,
            StateAction::Operation(OperationExitAction::Continue),
        );
        assert!(cont_clean.is_ok());
        let skip_clean = validate_state_action(
            &merging_clean,
            StateAction::Operation(OperationExitAction::Skip),
        )
        .expect_err("clean merge still rejects skip");
        assert_eq!(skip_clean.code, AppErrorCode::InvalidInput);

        for op in [
            RepoOperationKind::Rebasing,
            RepoOperationKind::CherryPicking,
            RepoOperationKind::Reverting,
        ] {
            let conflicted = make_probe(HeadKind::Normal, oid, op, 1, false, false);
            let skip_res = validate_state_action(
                &conflicted,
                StateAction::Operation(OperationExitAction::Skip),
            );
            assert!(skip_res.is_ok());
            let abort_res = validate_state_action(
                &conflicted,
                StateAction::Operation(OperationExitAction::Abort),
            );
            assert!(abort_res.is_ok());
            let cont_err = validate_state_action(
                &conflicted,
                StateAction::Operation(OperationExitAction::Continue),
            )
            .expect_err("conflict blocks continue");
            assert_eq!(cont_err.code, AppErrorCode::RepoConflict);

            let resolved = make_probe(HeadKind::Normal, oid, op, 0, true, false);
            let cont_ok = validate_state_action(
                &resolved,
                StateAction::Operation(OperationExitAction::Continue),
            );
            assert!(cont_ok.is_ok());
        }
    }

    #[test]
    fn probe_repo_state_covers_all_seven_real_git_states_and_linked_worktree() {
        // 1. Unborn 仓库
        let unborn_repo = init_real_repo("unborn");
        let p_unborn = probe_repo_state(&unborn_repo.path).expect("probe unborn");
        assert_eq!(p_unborn.head_kind, HeadKind::Unborn);
        assert_eq!(p_unborn.head_branch.as_deref(), Some("main"));
        assert_eq!(p_unborn.head_oid, None);
        assert_eq!(p_unborn.operation_kind, RepoOperationKind::None);
        assert!(!p_unborn.allowed_actions.can_create_branch_at_head);

        // 2. Normal 仓库 + 暂存/未暂存探测
        let normal_repo = init_real_repo("normal");
        normal_repo.write_file("README.md", "base\n");
        normal_repo.git_ok(&["add", "README.md"]);
        normal_repo.git_ok(&["commit", "-m", "init"]);
        normal_repo.write_file("staged.txt", "staged\n");
        normal_repo.git_ok(&["add", "staged.txt"]);
        normal_repo.write_file("untracked.txt", "untracked\n");

        let p_normal = probe_repo_state(&normal_repo.path).expect("probe normal");
        assert_eq!(p_normal.head_kind, HeadKind::Normal);
        assert_eq!(p_normal.head_branch.as_deref(), Some("main"));
        assert!(p_normal.head_oid.is_some());
        assert_eq!(p_normal.operation_kind, RepoOperationKind::None);
        assert!(p_normal.has_staged_changes);
        assert!(p_normal.has_unstaged_changes);
        assert!(p_normal.allowed_actions.can_commit);
        assert!(p_normal.allowed_actions.can_stage);
        assert!(p_normal.allowed_actions.can_unstage);
        assert!(p_normal.allowed_actions.can_create_branch_at_head);

        // 3. Detached HEAD
        normal_repo.git_ok(&["reset", "--hard", "HEAD"]);
        let _ = fs::remove_file(normal_repo.path.join("untracked.txt"));
        normal_repo.git_ok(&["checkout", "--detach", "HEAD"]);
        let p_detached = probe_repo_state(&normal_repo.path).expect("probe detached");
        assert_eq!(p_detached.head_kind, HeadKind::Detached);
        assert_eq!(p_detached.head_branch, None);
        assert_eq!(p_detached.head_oid, p_normal.head_oid);
        assert!(p_detached.allowed_actions.can_create_branch_at_head);

        // 4. Merging 冲突 + linked worktree
        let merge_repo = init_real_repo("merge");
        merge_repo.write_file("shared.txt", "line1\n");
        merge_repo.git_ok(&["add", "shared.txt"]);
        merge_repo.git_ok(&["commit", "-m", "base"]);
        merge_repo.git_ok(&["checkout", "-b", "feature"]);
        merge_repo.write_file("shared.txt", "feature\n");
        merge_repo.git_ok(&["add", "shared.txt"]);
        merge_repo.git_ok(&["commit", "-m", "feature change"]);
        merge_repo.git_ok(&["checkout", "main"]);
        merge_repo.write_file("shared.txt", "main\n");
        merge_repo.git_ok(&["add", "shared.txt"]);
        merge_repo.git_ok(&["commit", "-m", "main change"]);
        let merge_out = merge_repo.git(&["merge", "feature"]);
        assert!(!merge_out.status.success(), "expected merge conflict");

        let p_merge = probe_repo_state(&merge_repo.path).expect("probe merging");
        assert_eq!(p_merge.operation_kind, RepoOperationKind::Merging);
        assert_eq!(p_merge.conflicted_paths, vec!["shared.txt"]);
        assert_eq!(p_merge.conflict_count, 1);
        assert!(!p_merge.allowed_actions.can_skip_operation);
        assert!(!p_merge.allowed_actions.can_continue_operation);
        assert!(p_merge.allowed_actions.can_abort_operation);
        assert!(!p_merge.allowed_actions.can_commit);

        // 验证 linked worktree 解析
        merge_repo.git_ok(&["merge", "--abort"]);
        let wt_path = merge_repo.base_dir().join("linked_wt");
        let wt_str = wt_path.to_string_lossy().into_owned();
        merge_repo.git_ok(&["worktree", "add", &wt_str, "feature"]);
        let p_wt = probe_repo_state(&wt_path).expect("probe linked worktree");
        assert!(p_wt.paths.is_linked_worktree);
        assert_eq!(p_wt.head_kind, HeadKind::Normal);
        assert_eq!(p_wt.head_branch.as_deref(), Some("feature"));

        // 5. Rebasing 冲突（含 msgnum/end）
        let rebase_repo = init_real_repo("rebase");
        rebase_repo.write_file("conflict.txt", "base\n");
        rebase_repo.git_ok(&["add", "conflict.txt"]);
        rebase_repo.git_ok(&["commit", "-m", "base"]);
        rebase_repo.git_ok(&["checkout", "-b", "topic"]);
        rebase_repo.write_file("conflict.txt", "topic\n");
        rebase_repo.git_ok(&["add", "conflict.txt"]);
        rebase_repo.git_ok(&["commit", "-m", "topic"]);
        rebase_repo.git_ok(&["checkout", "main"]);
        rebase_repo.write_file("conflict.txt", "main\n");
        rebase_repo.git_ok(&["add", "conflict.txt"]);
        rebase_repo.git_ok(&["commit", "-m", "main"]);
        rebase_repo.git_ok(&["checkout", "topic"]);
        let rebase_out = rebase_repo.git(&["rebase", "main"]);
        assert!(!rebase_out.status.success(), "expected rebase conflict");

        let p_rebase = probe_repo_state(&rebase_repo.path).expect("probe rebasing");
        assert_eq!(p_rebase.operation_kind, RepoOperationKind::Rebasing);
        assert_eq!(p_rebase.operation_step, Some(1));
        assert_eq!(p_rebase.operation_total, Some(1));
        assert_eq!(p_rebase.conflicted_paths, vec!["conflict.txt"]);
        assert!(p_rebase.allowed_actions.can_skip_operation);
        assert!(p_rebase.allowed_actions.can_abort_operation);
        assert!(!p_rebase.allowed_actions.can_continue_operation);

        // 6. CherryPicking 冲突
        let cp_repo = init_real_repo("cherry_pick");
        cp_repo.write_file("f.txt", "base\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "-m", "base"]);
        cp_repo.git_ok(&["checkout", "-b", "side"]);
        cp_repo.write_file("f.txt", "side\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "-m", "side"]);
        let side_oid = String::from_utf8_lossy(&cp_repo.git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        cp_repo.git_ok(&["checkout", "main"]);
        cp_repo.write_file("f.txt", "main\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "-m", "main"]);
        let cp_out = cp_repo.git(&["cherry-pick", &side_oid]);
        assert!(!cp_out.status.success(), "expected cherry-pick conflict");

        let p_cp = probe_repo_state(&cp_repo.path).expect("probe cherry-picking");
        assert_eq!(p_cp.operation_kind, RepoOperationKind::CherryPicking);
        assert_eq!(p_cp.conflicted_paths, vec!["f.txt"]);
        assert!(p_cp.allowed_actions.can_skip_operation);
        assert!(p_cp.allowed_actions.can_abort_operation);

        // 7. Reverting 冲突
        let rev_repo = init_real_repo("revert");
        rev_repo.write_file("r.txt", "v1\n");
        rev_repo.git_ok(&["add", "r.txt"]);
        rev_repo.git_ok(&["commit", "-m", "v1"]);
        rev_repo.write_file("r.txt", "v2\n");
        rev_repo.git_ok(&["add", "r.txt"]);
        rev_repo.git_ok(&["commit", "-m", "v2"]);
        let v2_oid = String::from_utf8_lossy(&rev_repo.git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        rev_repo.write_file("r.txt", "v3\n");
        rev_repo.git_ok(&["add", "r.txt"]);
        rev_repo.git_ok(&["commit", "-m", "v3"]);
        let rev_out = rev_repo.git(&["revert", &v2_oid]);
        assert!(!rev_out.status.success(), "expected revert conflict");

        let p_rev = probe_repo_state(&rev_repo.path).expect("probe reverting");
        assert_eq!(p_rev.operation_kind, RepoOperationKind::Reverting);
        assert_eq!(p_rev.conflicted_paths, vec!["r.txt"]);
        assert!(p_rev.allowed_actions.can_skip_operation);
        assert!(p_rev.allowed_actions.can_abort_operation);

        // 验证 sequencer/todo 存在时对 CherryPicking / Reverting 必须返回 (None, None)（绝不 +1 或硬编码 step=1）
        let seq_dir = cp_repo.path.join(".git").join("sequencer");
        fs::create_dir_all(&seq_dir).expect("create sequencer dir");
        fs::write(
            seq_dir.join("todo"),
            "# comment line\n\npick 1111111111111111111111111111111111111111 next\n",
        )
        .expect("write sequencer todo");
        let p_cp_seq = probe_repo_state(&cp_repo.path).expect("probe cherry-pick with todo");
        assert_eq!(p_cp_seq.operation_kind, RepoOperationKind::CherryPicking);
        assert_eq!(p_cp_seq.operation_step, None);
        assert_eq!(p_cp_seq.operation_total, None);
    }

    #[test]
    fn probe_repo_state_detects_remaining_sequencer_todo_after_manual_commit() {
        // 1. 多提交 cherry-pick 在第一提交冲突 -> 手工 resolve + git commit（清除 CHERRY_PICK_HEAD）
        // 此时 sequencer/todo 仍保留剩余项，必须仍识别为 CherryPicking 且进度为 (None, None)
        let cp_repo = init_real_repo("cp_seq_combo");
        cp_repo.write_file("f.txt", "base\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "-m", "base"]);
        cp_repo.git_ok(&["checkout", "-b", "side"]);
        cp_repo.write_file("f.txt", "side1\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "-m", "side1"]);
        let c1 = String::from_utf8_lossy(&cp_repo.git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        cp_repo.write_file("other.txt", "side2\n");
        cp_repo.git_ok(&["add", "other.txt"]);
        cp_repo.git_ok(&["commit", "-m", "side2"]);
        let c2 = String::from_utf8_lossy(&cp_repo.git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();

        cp_repo.git_ok(&["checkout", "main"]);
        cp_repo.write_file("f.txt", "main\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "-m", "main"]);

        let cp_out = cp_repo.git(&["cherry-pick", &c1, &c2]);
        assert!(
            !cp_out.status.success(),
            "expected multi cherry-pick conflict"
        );
        let during_conflict = probe_repo_state(&cp_repo.path).expect("probe during conflict");
        assert_eq!(
            during_conflict.operation_kind,
            RepoOperationKind::CherryPicking
        );
        assert_eq!(during_conflict.operation_step, None);
        assert_eq!(during_conflict.operation_total, None);

        // 用户手工解决冲突并执行 `git commit`（而非 `git cherry-pick --continue`）
        cp_repo.write_file("f.txt", "resolved\n");
        cp_repo.git_ok(&["add", "f.txt"]);
        cp_repo.git_ok(&["commit", "--no-edit"]);
        assert!(
            !cp_repo.path.join(".git").join("CHERRY_PICK_HEAD").exists(),
            "manual git commit clears CHERRY_PICK_HEAD"
        );
        let todo_path = cp_repo.path.join(".git/sequencer/todo");
        assert!(
            todo_path.is_file(),
            "sequencer/todo remains for second commit"
        );

        let after_manual_commit =
            probe_repo_state(&cp_repo.path).expect("probe remaining sequencer state");
        assert_eq!(
            after_manual_commit.operation_kind,
            RepoOperationKind::CherryPicking
        );
        assert_eq!(after_manual_commit.operation_step, None);
        assert_eq!(after_manual_commit.operation_total, None);

        // 2. 验证简写 `p` 与 `revert` 指令识别（无 CHERRY_PICK_HEAD / REVERT_HEAD）
        let p_only = init_real_repo("seq_p_verb");
        let seq_p_dir = p_only.path.join(".git").join("sequencer");
        fs::create_dir_all(&seq_p_dir).expect("create seq_p_dir");
        fs::write(
            seq_p_dir.join("todo"),
            "# comment\np 1111111111111111111111111111111111111111 short pick\n",
        )
        .expect("write p todo");
        let probed_p = probe_repo_state(&p_only.path).expect("probe p verb");
        assert_eq!(probed_p.operation_kind, RepoOperationKind::CherryPicking);
        assert_eq!(probed_p.operation_step, None);
        assert_eq!(probed_p.operation_total, None);

        let rev_only = init_real_repo("seq_revert_verb");
        let seq_rev_dir = rev_only.path.join(".git").join("sequencer");
        fs::create_dir_all(&seq_rev_dir).expect("create seq_rev_dir");
        fs::write(
            seq_rev_dir.join("todo"),
            "revert 1111111111111111111111111111111111111111 revert commit\n",
        )
        .expect("write revert todo");
        let probed_rev = probe_repo_state(&rev_only.path).expect("probe revert verb");
        assert_eq!(probed_rev.operation_kind, RepoOperationKind::Reverting);
        assert_eq!(probed_rev.operation_step, None);
        assert_eq!(probed_rev.operation_total, None);
    }

    #[test]
    fn probe_repo_state_treats_comment_only_sequencer_todo_as_none() {
        let repo = init_real_repo("seq_comments_only");
        repo.write_file("base.txt", "base\n");
        repo.git_ok(&["add", "base.txt"]);
        repo.git_ok(&["commit", "-m", "init"]);

        let seq_dir = repo.path.join(".git").join("sequencer");
        fs::create_dir_all(&seq_dir).expect("create sequencer dir");
        fs::write(
            seq_dir.join("todo"),
            "# comment line\n   \n\t# indented comment\r\n\r\n",
        )
        .expect("write comment-only sequencer todo");
        assert!(!repo.path.join(".git").join("CHERRY_PICK_HEAD").exists());
        assert!(!repo.path.join(".git").join("REVERT_HEAD").exists());

        let probed = probe_repo_state(&repo.path).expect("probe comment-only sequencer todo");
        assert_eq!(probed.operation_kind, RepoOperationKind::None);
        assert_eq!(probed.operation_step, None);
        assert_eq!(probed.operation_total, None);
    }

    #[test]
    fn probe_repo_state_distinguishes_git_rebase_apply_from_git_am() {
        // 1. 真实 `git rebase --apply` 多提交冲突（生成 rebase-apply/rebasing 与 next/last）
        let rebase_apply_repo = init_real_repo("rebase_apply");
        rebase_apply_repo.write_file("a.txt", "base\n");
        rebase_apply_repo.write_file("b.txt", "base\n");
        rebase_apply_repo.git_ok(&["add", "a.txt", "b.txt"]);
        rebase_apply_repo.git_ok(&["commit", "-m", "base"]);

        rebase_apply_repo.git_ok(&["checkout", "-b", "topic"]);
        rebase_apply_repo.write_file("b.txt", "topic-b\n");
        rebase_apply_repo.git_ok(&["add", "b.txt"]);
        rebase_apply_repo.git_ok(&["commit", "-m", "topic 1"]);
        rebase_apply_repo.write_file("a.txt", "topic-a\n");
        rebase_apply_repo.git_ok(&["add", "a.txt"]);
        rebase_apply_repo.git_ok(&["commit", "-m", "topic 2"]);

        rebase_apply_repo.git_ok(&["checkout", "main"]);
        rebase_apply_repo.write_file("a.txt", "main-a\n");
        rebase_apply_repo.git_ok(&["add", "a.txt"]);
        rebase_apply_repo.git_ok(&["commit", "-m", "main"]);

        rebase_apply_repo.git_ok(&["checkout", "topic"]);
        let apply_out = rebase_apply_repo.git(&["rebase", "--apply", "main"]);
        assert!(
            !apply_out.status.success(),
            "expected git rebase --apply conflict"
        );
        let rebasing_marker = rebase_apply_repo.path.join(".git/rebase-apply/rebasing");
        assert!(rebasing_marker.is_file());

        let probed_apply =
            probe_repo_state(&rebase_apply_repo.path).expect("probe real git rebase --apply");
        assert_eq!(probed_apply.operation_kind, RepoOperationKind::Rebasing);
        assert_eq!(probed_apply.operation_step, Some(2));
        assert_eq!(probed_apply.operation_total, Some(2));
        assert_eq!(probed_apply.conflicted_paths, vec!["a.txt"]);

        // 2. 真实 `git am` 冲突（生成 rebase-apply/applying）：必须返回结构化 InvalidInput，绝不误判为 Rebasing
        let am_repo = init_real_repo("git_am");
        am_repo.write_file("m.txt", "base\n");
        am_repo.git_ok(&["add", "m.txt"]);
        am_repo.git_ok(&["commit", "-m", "base"]);
        am_repo.git_ok(&["checkout", "-b", "patch-branch"]);
        am_repo.write_file("m.txt", "patch-change\n");
        am_repo.git_ok(&["add", "m.txt"]);
        am_repo.git_ok(&["commit", "-m", "patch commit"]);
        let patch_out = am_repo.git(&["format-patch", "-1", "--stdout"]);
        assert!(patch_out.status.success(), "format-patch should succeed");
        let patch_file = am_repo.base_dir().join("0001.patch");
        fs::write(&patch_file, &patch_out.stdout).expect("write patch file");

        am_repo.git_ok(&["checkout", "main"]);
        am_repo.write_file("m.txt", "main-change\n");
        am_repo.git_ok(&["add", "m.txt"]);
        am_repo.git_ok(&["commit", "-m", "main conflict"]);
        let patch_arg = patch_file.to_string_lossy().into_owned();
        let am_out = am_repo.git(&["am", &patch_arg]);
        assert!(!am_out.status.success(), "expected git am conflict");
        let applying_marker = am_repo.path.join(".git/rebase-apply/applying");
        assert!(applying_marker.is_file());

        let am_err = probe_repo_state(&am_repo.path)
            .expect_err("git am must not be misidentified as Rebasing");
        assert_eq!(am_err.code, AppErrorCode::InvalidInput);
        assert!(am_err.message.contains("git am"));
        assert!(am_err.message.contains("rebase-apply/applying"));

        // 3. `rebase-apply` 既无 `applying` 也无 `rebasing` 时也必须拒绝误判
        let incomplete_repo = init_real_repo("rebase_apply_unknown");
        fs::create_dir_all(incomplete_repo.path.join(".git").join("rebase-apply"))
            .expect("create empty rebase-apply dir");
        let incomplete_err =
            probe_repo_state(&incomplete_repo.path).expect_err("incomplete rebase-apply must fail");
        assert_eq!(incomplete_err.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn probe_repo_state_retries_and_returns_stale_state_on_concurrent_mutation() {
        let repo = init_real_repo("stale_retry");
        repo.write_file("file.txt", "v1\n");
        repo.git_ok(&["add", "file.txt"]);
        repo.git_ok(&["commit", "-m", "init"]);

        let env_state = EnvFixState::shared();

        // 1. 仅首次探测发生并发变化：重试一次后应成功返回
        let recovered = probe_repo_state_with_hook(&repo.path, env_state, |attempt, paths| {
            if attempt == 0 {
                let merge_head = paths.git_dir.join("MERGE_HEAD");
                let oid_line = "0123456789abcdef0123456789abcdef01234567\n";
                fs::write(merge_head, oid_line).expect("inject MERGE_HEAD during attempt 0");
            }
        })
        .expect("retry should recover on second attempt");
        assert_eq!(recovered.operation_kind, RepoOperationKind::Merging);
        let _ = fs::remove_file(repo.path.join(".git").join("MERGE_HEAD"));

        // 2. 连续 4 次（初始 + 3 次重试）均被并发改写：必须返回 AppErrorCode::StaleState
        let mut attempts_seen = 0usize;
        let stale_err = probe_repo_state_with_hook(&repo.path, env_state, |attempt, paths| {
            attempts_seen += 1;
            let content = format!("0123456789abcdef0123456789abcdef0123456{attempt}\n");
            fs::write(paths.git_dir.join("CHERRY_PICK_HEAD"), content)
                .expect("mutate marker on every attempt");
        })
        .expect_err("persistent concurrent mutation must return StaleState");
        assert_eq!(attempts_seen, MAX_STATE_PROBE_RETRIES + 1);
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert!(stale_err.retryable);
    }

    #[test]
    fn readonly_cli_runner_enforces_bounded_timeout_in_sync_and_tokio_contexts() {
        let mut cmd = match platform::current_platform() {
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux => {
                let mut c = std::process::Command::new("sh");
                c.args(["-c", "sleep 30"]);
                c
            }
            platform::PlatformTarget::Windows => {
                let mut c = std::process::Command::new("cmd.exe");
                c.args(["/C", "ping -n 30 127.0.0.1 > nul"]);
                c
            }
        };
        platform::prepare_process_group(&mut cmd);

        let started = Instant::now();
        let err = run_std_command_with_timeout(cmd, Duration::from_millis(60), "sleep test")
            .expect_err("timeout should trigger");
        assert_eq!(err.code, AppErrorCode::GitCliFailed);
        assert!(err.message.contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(3));

        // 确认在 Tokio 运行时上下文内调用同样安全且不会 panic
        let repo = init_real_repo("tokio_safe");
        repo.write_file("x.txt", "hello\n");
        repo.git_ok(&["add", "x.txt"]);
        repo.git_ok(&["commit", "-m", "init"]);

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let probed = probe_repo_state(&repo.path).expect("probe inside tokio runtime");
            assert_eq!(probed.head_kind, HeadKind::Normal);
        });

        // 验证当 SIGTERM 与进程树 SIGKILL 均返回 Err 时，仍兜底 child.kill() 且向上游报告明确的 IoError 诊断（绝不静默吞错）
        let mut child_cmd = match platform::current_platform() {
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux => {
                let mut c = std::process::Command::new("sh");
                c.args(["-c", "sleep 30"]);
                c
            }
            platform::PlatformTarget::Windows => {
                let mut c = std::process::Command::new("cmd.exe");
                c.args(["/C", "ping -n 30 127.0.0.1 > nul"]);
                c
            }
        };
        child_cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let mut child = child_cmd.spawn().expect("spawn fallback kill test child");
        let pid = child.id();
        let mut calls = Vec::new();
        let report = terminate_process_tree_on_timeout_with(&mut child, pid, |_pid, force| {
            calls.push(force);
            if force {
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "simulated force-kill failure",
                ))
            } else {
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "simulated sigterm failure",
                ))
            }
        });
        assert_eq!(calls, vec![false, true]);
        assert!(report.term_error.is_some());
        assert!(report.force_kill_error.is_some());
        let kill_err = build_timeout_termination_error(
            "fallback kill test",
            Duration::from_millis(60),
            b"stderr detail",
            report,
        );
        assert_eq!(kill_err.code, AppErrorCode::IoError);
        assert!(kill_err.message.contains("process-tree force kill failed"));
        assert!(kill_err.message.contains("simulated force-kill failure"));
        assert!(kill_err.message.contains("simulated sigterm failure"));
        assert!(kill_err.message.contains("stderr detail"));
    }

    #[test]
    fn resolve_git_paths_reads_raw_bytes_with_bom_and_non_utf8_on_posix() {
        let dir = TestRepoDir::new("raw_dotgit");
        let main_git = dir.base_dir().join("main.git");
        fs::create_dir(&main_git).expect("create main git dir");

        let wt_git = match platform::current_platform() {
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux => {
                // 在 POSIX 上直接断言非 UTF-8 原始字节经解析后无损保留（不走 UTF-8 替换）
                let raw_pointer = b"\xEF\xBB\xBFGitDir: wt-\xff-git\r\n";
                let parsed_pointer = parse_gitdir_pointer_bytes(raw_pointer)
                    .expect("parse raw non-utf8 gitdir pointer bytes");
                assert_eq!(parsed_pointer, b"wt-\xff-git");

                let raw_name = platform::path_buf_from_raw_bytes(parsed_pointer)
                    .expect("construct non-utf8 dir name on posix");
                assert_eq!(raw_name.as_os_str().as_encoded_bytes(), b"wt-\xff-git");

                let raw_commondir =
                    trim_ascii_bytes(strip_utf8_bom(b"\xEF\xBB\xBF  ../common-\xff.git  \r\n"));
                assert_eq!(raw_commondir, b"../common-\xff.git");
                let raw_common_path = platform::path_buf_from_raw_bytes(raw_commondir)
                    .expect("construct non-utf8 commondir path on posix");
                assert_eq!(
                    raw_common_path.as_os_str().as_encoded_bytes(),
                    b"../common-\xff.git"
                );

                // 尝试在真实文件系统创建非 UTF-8 目录；若底层文件系统拒绝（如 macOS APFS EILSEQ / errno 92），
                // 则回退使用合法 UTF-8 目录名继续完成端到端路径解析验证
                let non_utf8_wt_git = dir.base_dir().join(&raw_name);
                match fs::create_dir(&non_utf8_wt_git) {
                    Ok(()) => non_utf8_wt_git,
                    Err(err)
                        if err.kind() == ErrorKind::InvalidInput
                            || (cfg!(target_os = "macos") && err.raw_os_error() == Some(92))
                            || (cfg!(target_os = "linux") && err.raw_os_error() == Some(84)) =>
                    {
                        let fallback = dir.base_dir().join("wt-utf8-git");
                        fs::create_dir(&fallback).expect("create fallback utf8 worktree git dir");
                        fallback
                    }
                    Err(err) => {
                        panic!("create worktree git dir failed unexpectedly: {err}");
                    }
                }
            }
            platform::PlatformTarget::Windows => {
                let utf8_wt_git = dir.base_dir().join("wt-utf8-git");
                fs::create_dir(&utf8_wt_git).expect("create worktree git dir");
                utf8_wt_git
            }
        };

        // commondir 带 UTF-8 BOM、前后空格与 CRLF
        let commondir_bytes = b"\xEF\xBB\xBF  ../main.git  \r\n";
        fs::write(wt_git.join("commondir"), commondir_bytes).expect("write commondir");

        let wt_root = dir.base_dir().join("wt_root");
        fs::create_dir(&wt_root).expect("create wt_root");
        let wt_dot_git = wt_root.join(".git");
        fs::write(wt_git.join("gitdir"), format!("{}\n", wt_dot_git.display()))
            .expect("write reverse gitdir");

        let mut dot_git_bytes = Vec::from(&b"\xEF\xBB\xBFGitDir: "[..]);
        dot_git_bytes.extend_from_slice(wt_git.as_os_str().as_encoded_bytes());
        dot_git_bytes.extend_from_slice(b"\r\n");
        fs::write(&wt_dot_git, &dot_git_bytes).expect("write raw .git pointer");

        let resolved = resolve_git_paths(&wt_root).expect("resolve raw-byte .git and commondir");
        assert!(resolved.is_linked_worktree);
        assert_eq!(resolved.git_dir, clean_lexical_path(&wt_git));
        assert_eq!(resolved.common_dir, clean_lexical_path(&main_git));
    }

    #[test]
    fn probe_repo_state_detects_git_identity_drift_and_expanded_fingerprint() {
        let repo_a = init_real_repo("drift_a");
        repo_a.write_file("a.txt", "from a\n");
        repo_a.git_ok(&["add", "a.txt"]);
        repo_a.git_ok(&["commit", "-m", "commit a"]);

        let repo_b = init_real_repo("drift_b");
        repo_b.write_file("b.txt", "from b\n");
        repo_b.git_ok(&["add", "b.txt"]);
        repo_b.git_ok(&["commit", "-m", "commit b"]);

        let worktree = repo_a.base_dir().join("drift_worktree");
        fs::create_dir(&worktree).expect("create drift worktree");
        let dot_git = worktree.join(".git");
        let gitdir_a = repo_a.path.join(".git");
        let gitdir_b = repo_b.path.join(".git");
        fs::write(&dot_git, format!("gitdir: {}\n", gitdir_a.display()))
            .expect("write initial gitdir_a pointer");

        let env_state = EnvFixState::shared();

        // 1. 仅首次探测后将 .git 指针切换为 gitdir_b：重试后应成功且路径与 HEAD 均属于 repo_b（绝不混合 repo_a 与 repo_b）
        let recovered = probe_repo_state_with_hook(&worktree, env_state, |attempt, _paths| {
            if attempt == 0 {
                fs::write(&dot_git, format!("gitdir: {}\n", gitdir_b.display()))
                    .expect("switch .git pointer to repo_b");
            }
        })
        .expect("drift on attempt 0 should recover on retry");
        assert_eq!(recovered.paths.git_dir, clean_lexical_path(&gitdir_b));
        let expected_b_oid = String::from_utf8_lossy(&repo_b.git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_string();
        assert_eq!(recovered.head_oid.as_deref(), Some(expected_b_oid.as_str()));

        // 2. 每次探测都持续切换 .git 身份：耗尽重试后必须返回 StaleState
        let mut toggle = false;
        let drift_err = probe_repo_state_with_hook(&worktree, env_state, |_attempt, _paths| {
            toggle = !toggle;
            let target = if toggle { &gitdir_a } else { &gitdir_b };
            fs::write(&dot_git, format!("gitdir: {}\n", target.display()))
                .expect("toggle .git pointer");
        })
        .expect_err("persistent identity drift must return StaleState");
        assert_eq!(drift_err.code, AppErrorCode::StaleState);

        // 3. 验证 RepoStateFingerprint 同时采样本地与公共 reftable/tables.list（即使不存在某侧目录）
        let paths_a = resolve_git_paths(&repo_a.path).expect("resolve repo_a");
        let fp_before = sample_repo_state_fingerprint(&paths_a).expect("fp before");
        let local_reftable = paths_a.git_dir.join("reftable");
        fs::create_dir(&local_reftable).expect("create local reftable dir");
        fs::write(local_reftable.join("tables.list"), "0x1.ref\n")
            .expect("write local tables.list");
        let fp_after = sample_repo_state_fingerprint(&paths_a).expect("fp after");
        assert_ne!(fp_before, fp_after);
    }

    #[test]
    fn run_std_command_with_timeout_terminates_descendant_holding_stdout_after_early_root_exit() {
        let tmp = platform::ExclusiveTempDir::new_or_panic("turret_state_pipe_holder");
        let pid_file = tmp.path().join("holder.pid");
        let pid_file_str = pid_file.to_string_lossy().into_owned();

        let cmd = match platform::current_platform() {
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux => {
                let mut c = std::process::Command::new("/bin/sh");
                c.args([
                    "-c",
                    "printf 'early-stdout\\n'; sleep 30 & pid=$!; printf '%s\\n' \"$pid\" > \"$1\"; exit 0",
                    "_",
                    &pid_file_str,
                ]);
                c
            }
            platform::PlatformTarget::Windows => {
                let mut c = std::process::Command::new("cmd.exe");
                c.args([
                    "/C",
                    "echo early-stdout & start /B cmd.exe /C \"ping -n 30 127.0.0.1 > nul\"",
                ]);
                c
            }
        };

        let started = Instant::now();
        let err = run_std_command_with_timeout(
            cmd,
            Duration::from_millis(150),
            "early exit stdout holder test",
        )
        .expect_err("stdout held open by descendant must trigger unified deadline timeout");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(2),
            "unified deadline timeout took too long: {elapsed:?}"
        );
        assert_eq!(err.code, AppErrorCode::GitCliFailed);
        assert!(err.message.contains("timed out"));

        if matches!(
            platform::current_platform(),
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux
        ) {
            let pid_text = fs::read_to_string(&pid_file).expect("read descendant pid file");
            let descendant_pid: u32 = pid_text.trim().parse().expect("parse descendant pid");
            assert!(descendant_pid > 0);
            assert!(
                !platform::is_process_alive(descendant_pid),
                "descendant pid {descendant_pid} holding stdout open must be killed on timeout"
            );
        }
    }

    #[test]
    fn run_std_command_with_timeout_refuses_to_signal_post_reap_pgid_member_and_returns_io_error() {
        if !matches!(
            platform::current_platform(),
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux
        ) {
            return;
        }

        fn wait_pid_file(path: &Path) -> Option<u32> {
            for _ in 0..200 {
                if let Ok(text) = fs::read_to_string(path) {
                    if let Ok(parsed) = text.trim().parse::<u32>() {
                        if parsed > 1 {
                            return Some(parsed);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            None
        }

        let tmp = platform::ExclusiveTempDir::new_or_panic("turret_state_post_reap_pgid");
        let root_pid_file = tmp.path().join("root.pid");
        let relay_pid_file = tmp.path().join("relay.pid");
        let trigger_file = tmp.path().join("late.trigger");
        let late_pid_file = tmp.path().join("late.pid");

        let root_pid_str = root_pid_file.to_string_lossy().into_owned();
        let relay_pid_str = relay_pid_file.to_string_lossy().into_owned();
        let trigger_str = trigger_file.to_string_lossy().into_owned();
        let late_pid_str = late_pid_file.to_string_lossy().into_owned();

        let helper_root_file = root_pid_file.clone();
        let helper_relay_file = relay_pid_file.clone();
        let helper_trigger_file = trigger_file.clone();
        let helper_late_file = late_pid_file.clone();
        let helper = std::thread::spawn(move || -> Result<(u32, u32, u32), String> {
            let root_pid = wait_pid_file(&helper_root_file)
                .ok_or_else(|| "root pid file not written in time".to_string())?;
            let relay_pid = wait_pid_file(&helper_relay_file)
                .ok_or_else(|| "relay pid file not written in time".to_string())?;

            // 等待 run_std_command_with_timeout 的 child.try_wait() 提前回收根进程并锁定 T_reap
            let mut root_reaped = false;
            for _ in 0..200 {
                if !platform::is_process_alive(root_pid) {
                    root_reaped = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if !root_reaped {
                return Err(format!("root pid {root_pid} was not reaped in time"));
            }

            // 在根已被提前回收后的管道排空窗口中延迟再触发同 PGID 新成员启动（严格晚于 T_reap）
            std::thread::sleep(Duration::from_millis(80));
            fs::write(&helper_trigger_file, b"go\n")
                .map_err(|err| format!("failed to write trigger file: {err}"))?;
            let late_pid = wait_pid_file(&helper_late_file)
                .ok_or_else(|| "late member pid file not written in time".to_string())?;

            let mut relay_exited = false;
            for _ in 0..200 {
                if !platform::is_process_alive(relay_pid) {
                    relay_exited = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if !relay_exited {
                return Err(format!(
                    "relay pid {relay_pid} did not exit after spawning late member"
                ));
            }
            Ok((root_pid, relay_pid, late_pid))
        });

        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args([
            "-c",
            "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
             printf '%s\\n' \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
             (while [ ! -f \"$3\" ]; do sleep 0.01; done; \
              sleep 15 & lpid=$!; \
              printf '%s\\n' \"$lpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\") & \
             rpid=$!; \
             printf '%s\\n' \"$rpid\" > \"$2.tmp\"; mv \"$2.tmp\" \"$2\"; \
             sleep 0.03; exit 0",
            "_",
            &root_pid_str,
            &relay_pid_str,
            &trigger_str,
            &late_pid_str,
        ]);

        let err = run_std_command_with_timeout(
            cmd,
            Duration::from_millis(1200),
            "early root reap post-reap pgid member test",
        )
        .expect_err("post-reap same-PGID member holding stdout must fail timeout without mis-kill");

        let helper_res = helper.join().expect("helper thread panicked");
        let (root_pid, relay_pid, late_pid) = match helper_res {
            Ok(pids) => pids,
            Err(setup_err) => {
                if let Some(root_pid) = wait_pid_file(&root_pid_file) {
                    let _ = platform::terminate_process_tree_step(root_pid, true);
                }
                panic!("test setup failed: {setup_err}");
            }
        };

        let late_still_alive = platform::is_process_alive(late_pid);
        let _ = platform::terminate_process_tree_step(root_pid, true);
        for _ in 0..40 {
            if !platform::is_process_alive(late_pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        assert_ne!(
            late_pid, relay_pid,
            "post-reap member must be freshly forked after T_reap"
        );
        assert!(
            late_still_alive,
            "post-reap same-PGID member pid {late_pid} must NOT be signaled after early root reap"
        );
        assert_eq!(
            err.code,
            AppErrorCode::IoError,
            "unproven post-reap PGID member must surface ExitUnconfirmed as IoError, got: {err:?}"
        );
        assert!(
            err.message
                .contains("process-tree termination was incomplete"),
            "expected incomplete termination diagnostic, got: {}",
            err.message
        );
        assert!(
            err.message.contains("process group"),
            "expected process group liveness diagnostic, got: {}",
            err.message
        );
    }

    fn create_test_symlink(target: &Path, link: &Path) -> bool {
        match platform::current_platform() {
            platform::PlatformTarget::MacOs | platform::PlatformTarget::Linux => {
                let status = std::process::Command::new("ln")
                    .arg("-s")
                    .arg(target)
                    .arg(link)
                    .status()
                    .expect("run ln -s for symlink test");
                assert!(status.success(), "ln -s failed for {}", link.display());
                true
            }
            platform::PlatformTarget::Windows => {
                let Ok(out) = std::process::Command::new("cmd.exe")
                    .arg("/C")
                    .arg("mklink")
                    .arg(link)
                    .arg(target)
                    .output()
                else {
                    return false;
                };
                out.status.success()
            }
        }
    }

    #[test]
    fn test_repo_dir_rejects_dash_c_escaping_into_external_repo() {
        let sentinel = init_real_repo("sentinel_dash_c");
        sentinel.write_file("sentinel.txt", "sentinel\n");
        sentinel.git_ok(&["add", "sentinel.txt"]);
        sentinel.git_ok(&["commit", "-m", "sentinel commit"]);

        let repo = init_real_repo("dash_c_victim");
        let child_dir = repo.path.join("child");
        fs::create_dir(&child_dir).expect("create child dir");
        let sentinel_git_dir = sentinel.path.join(".git");
        fs::write(
            child_dir.join(".git"),
            format!("gitdir: {}\n", sentinel_git_dir.display()),
        )
        .expect("write external gitdir pointer inside child");

        let err = repo
            .try_git(&["-C", "child", "config", "--local", "test.marker", "1"])
            .expect_err("-C child pointing to external repo must be rejected");
        assert!(err.contains("escaped"), "unexpected error message: {err}");

        let compact_err = repo
            .try_git(&["-Cchild", "config", "--local", "test.marker", "1"])
            .expect_err("-Cchild pointing to external repo must be rejected");
        assert!(
            compact_err.contains("escaped"),
            "unexpected compact error message: {compact_err}"
        );

        let sentinel_marker = sentinel.git(&["config", "--local", "--get", "test.marker"]);
        assert!(
            !sentinel_marker.status.success(),
            "sentinel repo config must remain untouched"
        );
    }

    #[test]
    fn test_repo_dir_rejects_subcommand_and_config_boundary_bypass() {
        let repo = init_real_repo("subcmd_boundary");
        repo.write_file("base.txt", "base\n");
        repo.git_ok(&["add", "base.txt"]);
        repo.git_ok(&["commit", "-m", "base"]);

        let external = platform::ExclusiveTempDir::new_or_panic("turret_10a2_ext_subcmd");
        let ext_template = external.path().join("ext_template");
        let ext_config = external.path().join("ext_config");
        fs::write(&ext_config, "original\n").expect("write sentinel ext_config");
        let ext_hooks = external.path().join("ext_hooks");
        let ext_archive = external.path().join("ext.tar");
        let ext_bundle = external.path().join("ext.bundle");
        let ext_patches = external.path().join("ext_patches");
        let ext_clone = external.path().join("ext_clone");
        let ext_wt = external.path().join("ext_wt");

        let ext_template_str = ext_template.to_string_lossy().into_owned();
        let ext_config_str = ext_config.to_string_lossy().into_owned();
        let ext_hooks_str = ext_hooks.to_string_lossy().into_owned();
        let ext_archive_str = ext_archive.to_string_lossy().into_owned();
        let ext_bundle_str = ext_bundle.to_string_lossy().into_owned();
        let ext_patches_str = ext_patches.to_string_lossy().into_owned();
        let ext_clone_str = ext_clone.to_string_lossy().into_owned();
        let ext_wt_str = ext_wt.to_string_lossy().into_owned();

        let r1 = repo.try_git(&["init", "--template=", &ext_template_str]);
        assert!(r1.is_err());
        assert!(!ext_template.exists());

        let r2 = repo.try_git(&["init", "--template", &ext_template_str]);
        assert!(r2.is_err());
        assert!(!ext_template.exists());

        let r3 = repo.try_git(&["config", "--file", &ext_config_str, "test.k", "v"]);
        assert!(r3.is_err());
        assert_eq!(
            fs::read_to_string(&ext_config).expect("read sentinel ext_config"),
            "original\n"
        );

        let r4 = repo.try_git(&["config", "--global", "test.k", "v"]);
        assert!(r4.is_err());

        let hooks_kv = format!("core.hooksPath={ext_hooks_str}");
        let r5 = repo.try_git(&["-c", &hooks_kv, "status"]);
        assert!(r5.is_err());

        let r6 = repo.try_git(&["archive", "-o", &ext_archive_str, "HEAD"]);
        assert!(r6.is_err());
        assert!(!ext_archive.exists());

        let r7 = repo.try_git(&["bundle", "create", &ext_bundle_str, "HEAD"]);
        assert!(r7.is_err());
        assert!(!ext_bundle.exists());

        let r8 = repo.try_git(&["format-patch", "-1", "-o", &ext_patches_str]);
        assert!(r8.is_err());
        assert!(!ext_patches.exists());

        let r9 = repo.try_git(&["clone", ".", &ext_clone_str]);
        assert!(r9.is_err());
        assert!(!ext_clone.exists());

        let r10 = repo.try_git(&[
            "worktree",
            "add",
            "--orphan",
            "-b",
            "orphan-wt",
            &ext_wt_str,
        ]);
        assert!(r10.is_err());
        assert!(!ext_wt.exists());
    }

    #[test]
    fn test_repo_dir_rejects_leaf_and_parent_symlink_writes() {
        let repo = init_real_repo("symlink_write");
        let external = platform::ExclusiveTempDir::new_or_panic("turret_10a2_ext_sym");
        let ext_sentinel = external.path().join("sentinel.txt");
        fs::write(&ext_sentinel, "do-not-modify\n").expect("write external sentinel file");
        let ext_dangling = external.path().join("dangling_target.txt");

        let leaf_link = repo.path.join("leaf_link.txt");
        if create_test_symlink(&ext_sentinel, &leaf_link) {
            let err = repo
                .try_write_file("leaf_link.txt", "overwrite\n")
                .expect_err("writing through leaf symlink must be rejected");
            assert!(err.contains("symlink"), "unexpected error: {err}");
            assert_eq!(
                fs::read_to_string(&ext_sentinel).expect("read external sentinel"),
                "do-not-modify\n"
            );
        }

        let dangling_link = repo.path.join("dangling_link.txt");
        if create_test_symlink(&ext_dangling, &dangling_link) {
            let err = repo
                .try_write_file("dangling_link.txt", "created-through-dangling\n")
                .expect_err("writing through dangling leaf symlink must be rejected");
            assert!(err.contains("symlink"), "unexpected error: {err}");
            assert!(!ext_dangling.exists());
        }

        let dir_link = repo.path.join("dir_link");
        if create_test_symlink(external.path(), &dir_link) {
            let err = repo
                .try_write_file("dir_link/escaped.txt", "escaped\n")
                .expect_err("writing through parent symlink dir must be rejected");
            assert!(err.contains("symlink"), "unexpected error: {err}");
            assert!(!external.path().join("escaped.txt").exists());
        }

        // 验证包含祖先符号链接（如 macOS /var -> /private/var）但最终落在 canonical_root 内的路径允许通过，
        // 而停在 canonical_root 之上的祖先路径必须被顶层 enforce_final_root 拒绝
        let canonical_root = fs::canonicalize(repo.base_dir()).expect("canonicalize base_dir");
        let inside_via_raw_base = repo.base_dir().join("inside_via_base");
        assert!(resolve_and_verify_path_within_root(
            &canonical_root,
            &canonical_root,
            &inside_via_raw_base,
            false,
        )
        .is_ok());
        if let Some(above_root) = repo.base_dir().parent() {
            assert!(resolve_and_verify_path_within_root(
                &canonical_root,
                &canonical_root,
                above_root,
                false,
            )
            .is_err());
        }
    }

    #[test]
    fn test_repo_dir_rejects_init_reinit_option_abbrevs_config_env_and_non_bare_outside_wt() {
        let sentinel = init_real_repo("sentinel_p002");
        sentinel.write_file("sentinel.txt", "sentinel\n");
        sentinel.git_ok(&["add", "sentinel.txt"]);
        sentinel.git_ok(&["commit", "-m", "sentinel commit"]);
        let sentinel_config_path = sentinel.path.join(".git").join("config");
        let sentinel_config_before =
            fs::read(&sentinel_config_path).expect("read sentinel git config before");

        let repo = init_real_repo("p002_hardening");
        repo.write_file("base.txt", "base\n");
        repo.git_ok(&["add", "base.txt"]);
        repo.git_ok(&["commit", "-m", "base commit"]);

        // 1. 阻断 A：child/.git 指向外部哨兵仓 S，`-C child init --template= --shared=group` 与 `init child ...` 均须被拦截且 S 未被修改
        let child_dir = repo.path.join("child");
        fs::create_dir(&child_dir).expect("create child dir");
        fs::write(
            child_dir.join(".git"),
            format!("gitdir: {}\n", sentinel.path.join(".git").display()),
        )
        .expect("write external gitfile in child");

        let init_dash_c_err = repo
            .try_git(&["-C", "child", "init", "--template=", "--shared=group"])
            .expect_err("-C child init targeting external gitfile must be rejected");
        assert!(
            init_dash_c_err.contains("escaped"),
            "unexpected -C child init error: {init_dash_c_err}"
        );

        let init_pos_err = repo
            .try_git(&["init", "--template=", "--shared=group", "child"])
            .expect_err("init child targeting external gitfile must be rejected");
        assert!(
            init_pos_err.contains("escaped"),
            "unexpected positional init error: {init_pos_err}"
        );

        assert_eq!(
            fs::read(&sentinel_config_path).expect("read sentinel git config after"),
            sentinel_config_before,
            "sentinel repo config must remain untouched after blocked init"
        );
        let shared_cfg = sentinel.git(&["config", "--local", "--get", "core.sharedRepository"]);
        assert!(
            !shared_cfg.status.success(),
            "sentinel core.sharedRepository must not be written"
        );

        // 合法空子目录在夹具内执行 `git init` 绝不能被误杀
        let fresh_sub = repo.base_dir().join("fresh_sub");
        fs::create_dir(&fresh_sub).expect("create fresh empty subdir");
        let fresh_sub_str = fresh_sub.to_string_lossy().into_owned();
        repo.git_ok(&["init", "--template=", &fresh_sub_str]);
        assert!(fresh_sub.join(".git").is_dir());

        // 2. 阻断 B：Git 长选项缩写（`config --fil=<ext>`、`--gl`、`--sy`、`--wo`、`init --sep=`/`--tem=`、`format-patch --out=`、`archive --out=`）
        let external = platform::ExclusiveTempDir::new_or_panic("turret_10a2_p002_ext");
        let ext_cfg = external.path().join("abbrev_cfg");
        fs::write(&ext_cfg, "original\n").expect("write ext_cfg sentinel");
        let ext_cfg_str = ext_cfg.to_string_lossy().into_owned();
        let ext_patches = external.path().join("abbrev_patches");
        let ext_patches_str = ext_patches.to_string_lossy().into_owned();
        let ext_archive = external.path().join("abbrev.tar");
        let ext_archive_str = ext_archive.to_string_lossy().into_owned();
        let ext_sep_git = external.path().join("abbrev_sep.git");
        let ext_sep_git_str = ext_sep_git.to_string_lossy().into_owned();
        let ext_tpl = external.path().join("abbrev_tpl");
        let ext_tpl_str = ext_tpl.to_string_lossy().into_owned();

        let fil_flag = format!("--fil={ext_cfg_str}");
        assert!(repo
            .try_git(&["config", &fil_flag, "test.marker", "1"])
            .is_err());
        let fi_flag = format!("--fi={ext_cfg_str}");
        assert!(repo
            .try_git(&["config", &fi_flag, "test.marker", "1"])
            .is_err());
        assert_eq!(
            fs::read_to_string(&ext_cfg).expect("read ext_cfg after abbrev config"),
            "original\n"
        );
        assert!(repo.try_git(&["config", "--gl", "test.k", "1"]).is_err());
        assert!(repo.try_git(&["config", "--sy", "test.k", "1"]).is_err());
        assert!(repo.try_git(&["config", "--wo", "test.k", "1"]).is_err());

        let sep_flag = format!("--sep={ext_sep_git_str}");
        assert!(repo.try_git(&["init", &sep_flag]).is_err());
        assert!(!ext_sep_git.exists());
        let tem_flag = format!("--tem={ext_tpl_str}");
        assert!(repo.try_git(&["init", &tem_flag]).is_err());
        assert!(!ext_tpl.exists());

        let fp_out_flag = format!("--out={ext_patches_str}");
        assert!(repo
            .try_git(&["format-patch", "-1", &fp_out_flag, "HEAD"])
            .is_err());
        assert!(!ext_patches.exists());

        let arch_out_flag = format!("--out={ext_archive_str}");
        assert!(repo.try_git(&["archive", &arch_out_flag, "HEAD"]).is_err());
        assert!(repo
            .try_git(&["archive", "-vo", &ext_archive_str, "HEAD"])
            .is_err());
        let arch_compact_short = format!("-9o{ext_archive_str}");
        assert!(repo
            .try_git(&["archive", &arch_compact_short, "HEAD"])
            .is_err());
        assert!(!ext_archive.exists());

        assert!(repo
            .try_git(&["format-patch", "-qo", &ext_patches_str, "-1", "HEAD"])
            .is_err());
        let fp_compact_short = format!("-ko{ext_patches_str}");
        assert!(repo
            .try_git(&["format-patch", &fp_compact_short, "-1", "HEAD"])
            .is_err());
        assert!(!ext_patches.exists());

        // 3. 阻断 C：`-c format.outputDirectory=<ext>`、`~user`/`%(...)` 插值、`--exec-path=<ext>` 与 `--config-env=format.outputDirectory=OUT` 均须拦截
        let ext_fp_c = external.path().join("cfg_c_patches");
        let ext_fp_c_str = ext_fp_c.to_string_lossy().into_owned();
        let fp_kv = format!("format.outputDirectory={ext_fp_c_str}");
        assert!(repo
            .try_git(&["-c", &fp_kv, "format-patch", "-1", "HEAD"])
            .is_err());
        let fp_compact = format!("-cformat.outputDirectory={ext_fp_c_str}");
        assert!(repo
            .try_git(&[&fp_compact, "format-patch", "-1", "HEAD"])
            .is_err());
        assert!(repo
            .try_git(&[
                "-c",
                "format.outputDirectory=~otheruser/ext_patches",
                "format-patch",
                "-1",
                "HEAD",
            ])
            .is_err());
        assert!(repo
            .try_git(&["-c", "core.hooksPath=%(prefix)/ext_hooks", "status"])
            .is_err());
        let exec_path_flag = format!("--exec-path={ext_tpl_str}");
        assert!(repo.try_git(&[&exec_path_flag, "status"]).is_err());
        assert!(!ext_fp_c.exists());

        // Windows verbatim UNC 前缀规范化不破坏 `\\server\share`
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\server\share\dir")),
            PathBuf::from(r"\\server\share\dir")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\temp\repo")),
            PathBuf::from(r"C:\temp\repo")
        );

        let cfg_env_err = repo
            .try_git(&[
                "--config-env=format.outputDirectory=OUT",
                "format-patch",
                "-1",
                "HEAD",
            ])
            .expect_err("--config-env for format.outputDirectory must be rejected");
        assert!(
            cfg_env_err.contains("config-env"),
            "unexpected --config-env error: {cfg_env_err}"
        );
        assert!(repo
            .try_git(&[
                "--config-e",
                "format.outputDirectory=OUT",
                "format-patch",
                "-1",
                "HEAD",
            ])
            .is_err());
        assert!(repo
            .try_git(&["-c", "core.fsmonitor=/bin/true", "status"])
            .is_err());
        assert!(repo
            .try_git(&["-c", "core.sshCommand=ssh", "status"])
            .is_err());
        assert!(repo
            .try_git(&["-c", "includeIf.gitdir:/tmp/.path=foo", "status"])
            .is_err());

        // 4. 三项 `rev-parse` 强校验：非裸仓但 `--is-inside-work-tree=false` 必须被拦截，合法裸仓放行
        let outside_wt_err = repo
            .try_git(&["-C", ".git", "config", "--local", "test.outside", "1"])
            .expect_err("non-bare repo outside work tree must be rejected");
        assert!(
            outside_wt_err.contains("is-inside-work-tree=false"),
            "unexpected non-bare outside worktree error: {outside_wt_err}"
        );

        let bare_sub = repo.base_dir().join("bare_sub");
        fs::create_dir(&bare_sub).expect("create bare_sub dir");
        let bare_sub_str = bare_sub.to_string_lossy().into_owned();
        repo.git_ok(&["init", "--bare", "--template=", &bare_sub_str]);
        repo.git_ok(&["-C", &bare_sub_str, "config", "--local", "test.bare", "1"]);
    }

    #[test]
    fn spawn_pipe_reader_never_forges_eof_on_read_error_or_panic() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    ErrorKind::BrokenPipe,
                    "injected read failure",
                ))
            }
        }

        struct PanickingReader;
        impl Read for PanickingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                panic!("injected reader panic before EOF");
            }
        }

        struct EofReader {
            remaining: Option<Vec<u8>>,
        }
        impl Read for EofReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if let Some(data) = self.remaining.take() {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    return Ok(n);
                }
                Ok(0)
            }
        }

        // 1. 非 Interrupted 读取错误必须仅标记失败，绝不置 EOF
        let fail_monitor = PipeEofMonitor::new(true, false);
        let fail_collector =
            spawn_pipe_reader(FailingReader, fail_monitor.clone(), PipeStreamKind::Stdout);
        let (done, _bytes, err) =
            wait_stream_until_deadline(&fail_collector, Instant::now() + Duration::from_secs(2));
        assert!(done);
        assert!(err
            .as_deref()
            .is_some_and(|m| m.contains("injected read failure")));
        assert!(!fail_monitor.is_stdout_eof());
        assert!(fail_monitor.is_stdout_failed());
        assert!(fail_monitor.has_read_failure());
        assert!(!fail_monitor.all_pipes_eof());

        // 2. 读流线程异常 panic 走 DoneGuard::drop 时必须仅标记失败，绝不置 EOF
        let panic_monitor = PipeEofMonitor::new(false, true);
        let panic_collector = spawn_pipe_reader(
            PanickingReader,
            panic_monitor.clone(),
            PipeStreamKind::Stderr,
        );
        let (done, _bytes, err) =
            wait_stream_until_deadline(&panic_collector, Instant::now() + Duration::from_secs(2));
        assert!(done);
        assert!(err
            .as_deref()
            .is_some_and(|m| m.contains("exited before observing EOF")));
        assert!(!panic_monitor.is_stderr_eof());
        assert!(panic_monitor.is_stderr_failed());
        assert!(panic_monitor.has_read_failure());
        assert!(!panic_monitor.all_pipes_eof());

        // 3. 真实 Ok(0) 才置位 EOF
        let ok_monitor = PipeEofMonitor::new(true, false);
        let ok_collector = spawn_pipe_reader(
            EofReader {
                remaining: Some(b"ok-bytes".to_vec()),
            },
            ok_monitor.clone(),
            PipeStreamKind::Stdout,
        );
        let (done, bytes, err) =
            wait_stream_until_deadline(&ok_collector, Instant::now() + Duration::from_secs(2));
        assert!(done);
        assert_eq!(bytes, b"ok-bytes");
        assert!(err.is_none());
        assert!(ok_monitor.is_stdout_eof());
        assert!(!ok_monitor.is_stdout_failed());
        assert!(!ok_monitor.has_read_failure());
        assert!(ok_monitor.all_pipes_eof());

        // 4. ExitUnconfirmed 绝不被误归类为普通 Git 超时（GitCliFailed），必须返回 IoError
        let unconfirmed_err = build_unified_timeout_error(
            "pipe error classification test",
            Duration::from_millis(100),
            b"",
            None,
            platform::TerminationOutcome::ExitUnconfirmed(
                "pipe read failure on stdout prevented verifying pipe EOF".to_string(),
            ),
        );
        assert_eq!(unconfirmed_err.code, AppErrorCode::IoError);
        assert!(unconfirmed_err.message.contains("pipe read failure"));

        let confirmed_err = build_unified_timeout_error(
            "confirmed timeout test",
            Duration::from_millis(100),
            b"",
            None,
            platform::TerminationOutcome::ConfirmedExited,
        );
        assert_eq!(confirmed_err.code, AppErrorCode::GitCliFailed);
    }

    #[test]
    fn resolve_git_paths_preserves_trailing_spaces_in_gitdir_pointer() {
        // 1. 纯字节解析校验（全平台适用）：仅剥离末尾 `\r`/`\n`，完整保留尾随空格与前导空格
        assert_eq!(
            parse_gitdir_pointer_bytes(b"gitdir: /tmp/repo/dir with trailing space \n"),
            Some(&b"/tmp/repo/dir with trailing space "[..])
        );
        assert_eq!(
            parse_gitdir_pointer_bytes(b"gitdir: ../dir_two_spaces  \r\n"),
            Some(&b"../dir_two_spaces  "[..])
        );
        assert_eq!(
            parse_gitdir_pointer_bytes(b"\xEF\xBB\xBFGitDir:  leading_and_trailing \r\n\n"),
            Some(&b" leading_and_trailing "[..])
        );
        assert_eq!(parse_gitdir_pointer_bytes(b"gitdir: \n"), None);
        assert_eq!(parse_gitdir_pointer_bytes(b"gitdir:/no-space\n"), None);

        // 2. 非 Windows 真实文件系统端到端验证：带尾随空格的 gitdir 目录名完整解析不剥离
        if platform::current_platform() != platform::PlatformTarget::Windows {
            let dir = TestRepoDir::new("trailing_space_gitdir");
            let gitdir_with_space = dir.base_dir().join("sep-gitdir ");
            fs::create_dir(&gitdir_with_space).expect("create gitdir with trailing space");

            let wt_dir = dir.base_dir().join("wt_trailing_space");
            fs::create_dir(&wt_dir).expect("create worktree root");
            fs::write(
                wt_dir.join(".git"),
                format!("gitdir: {}\r\n", gitdir_with_space.display()),
            )
            .expect("write .git pointer with trailing space");

            let resolved = resolve_git_paths(&wt_dir)
                .expect("resolve_git_paths must preserve trailing spaces in gitdir");
            assert_eq!(resolved.git_dir, clean_lexical_path(&gitdir_with_space));
            assert_eq!(resolved.common_dir, clean_lexical_path(&gitdir_with_space));
            assert!(!resolved.is_linked_worktree);
        }
    }

    #[test]
    fn test_repo_dir_rejects_unknown_top_level_options_and_parses_combined_short_flags() {
        let repo = init_real_repo("p002_top_and_short");
        repo.write_file("base.txt", "base\n");
        repo.git_ok(&["add", "base.txt"]);
        repo.git_ok(&["commit", "-m", "base commit"]);

        let external = platform::ExclusiveTempDir::new_or_panic("turret_10a2_ext_top_short");
        let ext_shallow = external.path().join("shallow.file");
        let ext_wt = external.path().join("ext_worktree");
        let ext_clone = external.path().join("ext_clone");
        let ext_init = external.path().join("ext_init");
        let ext_hooks = external.path().join("ext_hooks");
        let ext_shallow_str = ext_shallow.to_string_lossy().into_owned();
        let ext_wt_str = ext_wt.to_string_lossy().into_owned();
        let ext_clone_str = ext_clone.to_string_lossy().into_owned();
        let ext_init_str = ext_init.to_string_lossy().into_owned();
        let ext_hooks_str = ext_hooks.to_string_lossy().into_owned();

        // 1. 顶层未识别长选项（含 --shallow-file / --unknown-flag）必须显式拒绝，绝不静默跳过
        let shallow_err = repo
            .try_git(&["--shallow-file", &ext_shallow_str, "status"])
            .expect_err("unrecognized top-level --shallow-file must be rejected");
        assert!(
            shallow_err.contains("unsupported top-level git option"),
            "unexpected error: {shallow_err}"
        );
        let shallow_eq_flag = format!("--shallow-file={ext_shallow_str}");
        assert!(repo.try_git(&[&shallow_eq_flag, "status"]).is_err());
        let unknown_err = repo
            .try_git(&["--unknown-flag", "arg", "status"])
            .expect_err("unrecognized top-level --unknown-flag must be rejected");
        assert!(
            unknown_err.contains("unsupported top-level git option"),
            "unexpected error: {unknown_err}"
        );
        // 顶层无值布尔开关带 `=`、必带值缺参、未知短选项均须拒绝
        assert!(repo.try_git(&["--no-optional-locks=1", "status"]).is_err());
        assert!(repo.try_git(&["--bare=true", "status"]).is_err());
        assert!(repo.try_git(&["--namespace"]).is_err());
        assert!(repo.try_git(&["--super-prefix"]).is_err());
        assert!(repo.try_git(&["--attr-source"]).is_err());
        assert!(repo.try_git(&["-X", "status"]).is_err());
        // 合法顶层白名单选项正常放行
        repo.git_ok(&["--no-optional-locks", "--no-pager", "status"]);
        repo.git_ok(&["-P", "status"]);

        // 2. 子命令未识别长选项均须显式拒绝
        assert!(repo
            .try_git(&["worktree", "add", "--unknown-flag", "x", &ext_wt_str])
            .is_err());
        assert!(repo
            .try_git(&[
                "clone",
                "--shallow-file",
                &ext_shallow_str,
                ".",
                &ext_clone_str
            ])
            .is_err());
        assert!(repo
            .try_git(&["clone", "--unknown-flag", "x", ".", &ext_clone_str])
            .is_err());
        assert!(repo
            .try_git(&["archive", "--unknown-flag", "x", "HEAD"])
            .is_err());
        assert!(repo
            .try_git(&["format-patch", "--unknown-flag", "x", "-1", "HEAD"])
            .is_err());
        assert!(!ext_wt.exists());
        assert!(!ext_clone.exists());

        // 3. 组合短选项正确消费参数并拦阻仓外路径
        let wt_fb_err = repo
            .try_git(&["worktree", "add", "-fb", "review", &ext_wt_str, "HEAD"])
            .expect_err("worktree add -fb review <ext> HEAD must validate <ext>");
        assert!(
            wt_fb_err.contains("escaped"),
            "unexpected worktree -fb error: {wt_fb_err}"
        );
        assert!(repo
            .try_git(&["worktree", "add", "-fB", "review", &ext_wt_str, "HEAD"])
            .is_err());
        assert!(repo
            .try_git(&["worktree", "add", "-fbreview", &ext_wt_str, "HEAD"])
            .is_err());
        assert!(!ext_wt.exists());

        let clone_qb_err = repo
            .try_git(&["clone", "-qb", "main", ".", &ext_clone_str])
            .expect_err("clone -qb main . <ext> must validate <ext>");
        assert!(
            clone_qb_err.contains("escaped"),
            "unexpected clone -qb error: {clone_qb_err}"
        );
        assert!(repo
            .try_git(&["clone", "-qbmain", ".", &ext_clone_str])
            .is_err());
        let hooks_kv = format!("core.hooksPath={ext_hooks_str}");
        let in_root_clone = repo.base_dir().join("in_root_clone_bad_cfg");
        let in_root_clone_str = in_root_clone.to_string_lossy().into_owned();
        assert!(repo
            .try_git(&["clone", "-qc", &hooks_kv, ".", &in_root_clone_str])
            .is_err());
        assert!(repo
            .try_git(&["init", "-qb", "main", &ext_init_str])
            .is_err());
        assert!(!ext_clone.exists());
        assert!(!ext_init.exists());

        // 4. 合法仓内组合短选项应被正确放行
        let valid_wt = repo.base_dir().join("in_root_wt_fb");
        let valid_wt_str = valid_wt.to_string_lossy().into_owned();
        repo.git_ok(&["worktree", "add", "-fb", "review-ok", &valid_wt_str, "HEAD"]);
        assert!(valid_wt.join(".git").is_file());

        let valid_clone = repo.base_dir().join("in_root_clone_qb");
        let valid_clone_str = valid_clone.to_string_lossy().into_owned();
        repo.git_ok(&["clone", "-qb", "main", ".", &valid_clone_str]);
        assert!(valid_clone.join(".git").is_dir());
    }

    #[test]
    fn test_repo_dir_rejects_init_db_alias_boundary_bypass_and_reinit() {
        let repo = init_real_repo("p003_init_db_alias");
        let external = platform::ExclusiveTempDir::new_or_panic("turret_10i_ext_init_db");

        let ext_target = external.path().join("escaped_init_db");
        let ext_target_str = ext_target.to_string_lossy().into_owned();
        let ext_tpl = external.path().join("ext_template");
        fs::create_dir_all(&ext_tpl).expect("create external template dir");
        let ext_tpl_str = ext_tpl.to_string_lossy().into_owned();
        let ext_sep_git = external.path().join("escaped_sep_git");
        let ext_sep_git_str = ext_sep_git.to_string_lossy().into_owned();

        // 1. `init-db` 位置参数、双横线后路径、模板参数、分离 gitdir 与组合短选项均必须与 `init` 等价拦阻仓外路径
        let direct_err = repo
            .try_git(&["init-db", &ext_target_str])
            .expect_err("init-db <ext> must be rejected");
        assert!(
            direct_err.contains("escaped"),
            "unexpected init-db <ext> error: {direct_err}"
        );
        assert!(repo.try_git(&["init-db", "--", &ext_target_str]).is_err());
        assert!(repo
            .try_git(&["init-db", "-qb", "main", &ext_target_str])
            .is_err());
        assert!(repo
            .try_git(&["init-db", "--unknown-flag", "x", &ext_target_str])
            .is_err());

        let tpl_eq = format!("--template={ext_tpl_str}");
        let tpl_abbr = format!("--tem={ext_tpl_str}");
        let in_root_probe = repo.base_dir().join("init_db_probe_should_not_create");
        let in_root_probe_str = in_root_probe.to_string_lossy().into_owned();
        assert!(repo
            .try_git(&["init-db", &tpl_eq, &in_root_probe_str])
            .is_err());
        assert!(repo
            .try_git(&["init-db", "--template", &ext_tpl_str, &in_root_probe_str])
            .is_err());
        assert!(repo
            .try_git(&["init-db", &tpl_abbr, &in_root_probe_str])
            .is_err());

        let sep_eq = format!("--separate-git-dir={ext_sep_git_str}");
        let sep_abbr = format!("--sep={ext_sep_git_str}");
        assert!(repo
            .try_git(&["init-db", &sep_eq, &in_root_probe_str])
            .is_err());
        assert!(repo
            .try_git(&[
                "init-db",
                "--separate-git-dir",
                &ext_sep_git_str,
                &in_root_probe_str
            ])
            .is_err());
        assert!(repo
            .try_git(&["init-db", &sep_abbr, &in_root_probe_str])
            .is_err());

        assert!(!ext_target.exists());
        assert!(!ext_sep_git.exists());
        assert!(!in_root_probe.exists());

        // 2. 仓内子目录通过 `.git` 指针指向仓外哨兵仓库时，`init-db` 重初始化必须走 verify_init_target_within_root 拦阻
        let sentinel_git = external.path().join("sentinel.git");
        fs::create_dir_all(sentinel_git.join("objects")).expect("create sentinel objects");
        fs::create_dir_all(sentinel_git.join("refs")).expect("create sentinel refs");
        fs::write(sentinel_git.join("HEAD"), b"ref: refs/heads/main\n")
            .expect("write sentinel HEAD");
        let sentinel_cfg_before = b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n";
        fs::write(sentinel_git.join("config"), sentinel_cfg_before).expect("write sentinel config");

        let poisoned_child = repo.path.join("poisoned_child");
        fs::create_dir_all(&poisoned_child).expect("create poisoned child dir");
        fs::write(
            poisoned_child.join(".git"),
            format!("gitdir: {}\n", sentinel_git.display()),
        )
        .expect("write poisoned child .git pointer");

        let reinit_c_err = repo
            .try_git(&["-C", "poisoned_child", "init-db"])
            .expect_err("-C poisoned_child init-db must reject external sentinel .git");
        assert!(
            reinit_c_err.contains("escaped") || reinit_c_err.contains("rejected"),
            "unexpected -C init-db reinit error: {reinit_c_err}"
        );
        let reinit_arg_err = repo
            .try_git(&["init-db", "--template=", "--shared=group", "poisoned_child"])
            .expect_err("init-db poisoned_child must reject external sentinel .git");
        assert!(
            reinit_arg_err.contains("escaped") || reinit_arg_err.contains("rejected"),
            "unexpected init-db reinit error: {reinit_arg_err}"
        );
        assert_eq!(
            fs::read(sentinel_git.join("config")).expect("read sentinel config after"),
            sentinel_cfg_before
        );

        // 3. 合法仓内新目录执行 `git init-db` 应正常放行
        let valid_init_db = repo.base_dir().join("in_root_init_db_ok");
        let valid_init_db_str = valid_init_db.to_string_lossy().into_owned();
        repo.git_ok(&["init-db", "--template=", &valid_init_db_str]);
        assert!(valid_init_db.join(".git").is_dir());
    }

    #[test]
    fn test_head_full_branch_ref_preserves_special_plus_branch_name_without_force_ambiguity() {
        let repo = init_real_repo("r1_p001_plus_branch_state");
        repo.write_file("a.txt", "base\n");
        repo.git_ok(&["add", "a.txt"]);
        repo.git_ok(&["commit", "-m", "initial"]);

        // 检出合法但以 '+' 开头的本地分支 `+main`
        repo.git_ok(&["checkout", "-b", "+main"]);
        let probe = probe_repo_state(&repo.path).expect("probe state on +main branch");
        assert_eq!(probe.head_kind, HeadKind::Normal);
        assert_eq!(probe.head_branch.as_deref(), Some("+main"));
        assert_eq!(
            probe.head_full_branch_ref().as_deref(),
            Some("refs/heads/+main")
        );

        // `full_local_branch_ref` 接受合法短名并拒绝含 ':' 或完整 refs/ 前缀的非法输入
        assert_eq!(
            full_local_branch_ref("+main").expect("valid +main ref"),
            "refs/heads/+main"
        );
        assert!(full_local_branch_ref("main:other").is_err());
        assert!(full_local_branch_ref("refs/heads/main").is_err());
        assert!(full_local_branch_ref("-leading-dash").is_err());
    }
}
