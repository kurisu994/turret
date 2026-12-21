//! 只读 Git 仓库路径解析、状态机探测与允许操作校验模块

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::env_fix::EnvFixState;
use crate::ipc::{AllowedActions, AppError, HeadKind, RepoOperationKind};
use crate::platform::{self, AuthMode, GitRawPath, PathResolutionMode};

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
    probe_repo_state_with_hook(repo_path, env_state, |_attempt, _paths| {})
}

fn probe_repo_state_with_hook<F>(
    repo_path: &Path,
    env_state: &EnvFixState,
    mut after_probe_hook: F,
) -> Result<RepoStateProbe, AppError>
where
    F: FnMut(usize, &RepoGitPaths),
{
    for attempt in 0..=MAX_STATE_PROBE_RETRIES {
        let paths = resolve_git_paths(repo_path)?;
        let before_identity = canonicalize_repo_identity(&paths)?;
        let before_fp = sample_repo_state_fingerprint(&paths)?;

        let head_res = probe_head_state_with_env(&paths, env_state);
        let op_res = probe_operation_state(&paths.git_dir);
        let status_res = match (&head_res, &op_res) {
            (Ok(_), Ok(_)) => Some(run_readonly_porcelain_status(
                &paths.worktree_root,
                env_state,
            )),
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

/// 按原始字节解析 `.git` 指针文件中的 `gitdir: <path>` 目标路径（前缀大小写不敏感，支持 UTF-8 BOM）
fn parse_gitdir_pointer_bytes(raw_content: &[u8]) -> Option<&[u8]> {
    let stripped_bom = strip_utf8_bom(raw_content);
    for raw_line in stripped_bom.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let trimmed = trim_ascii_bytes(line);
        if trimmed.is_empty() {
            continue;
        }
        let prefix_is_gitdir = trimmed
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"gitdir:"));
        if prefix_is_gitdir {
            let target = trim_ascii_bytes(&trimmed[7..]);
            if !target.is_empty() {
                return Some(target);
            }
        }
        return None;
    }
    None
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
    let trimmed = trim_ascii_bytes(strip_utf8_bom(&raw));
    if trimmed.is_empty() {
        return Ok(git_dir.to_path_buf());
    }

    let raw_path = platform::path_buf_from_raw_bytes(trimmed).map_err(|err| {
        AppError::invalid_input(format!(
            "Invalid commondir path in {}: {err}",
            commondir_file.display()
        ))
    })?;
    let resolved = if raw_path.is_absolute() {
        clean_lexical_path(&raw_path)
    } else {
        clean_lexical_path(&git_dir.join(&raw_path))
    };

    if !resolved.is_dir() {
        return Err(AppError::invalid_input(format!(
            "Resolved commondir is not a directory: {}",
            resolved.display()
        )));
    }

    Ok(resolved)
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
    let Ok(bytes) = fs::read(&config_path) else {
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
    if has_non_files_ref_backend(paths) {
        return probe_head_via_git_cli(&paths.worktree_root, env_state, false);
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
            return probe_head_via_git_cli(&paths.worktree_root, env_state, true);
        }
        let target = match std::str::from_utf8(target_bytes) {
            Ok(s) => s,
            Err(_) => return probe_head_via_git_cli(&paths.worktree_root, env_state, false),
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
    worktree_root: &Path,
    env_state: &EnvFixState,
    invalid_placeholder_without_backend: bool,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let mut sym_cmd = build_isolated_readonly_git_command(
        worktree_root,
        env_state,
        &["--no-optional-locks", "symbolic-ref", "-q", "HEAD"],
    );
    let sym_out = run_std_command_with_timeout(
        &mut sym_cmd,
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

    let mut rev_cmd = build_isolated_readonly_git_command(
        worktree_root,
        env_state,
        &["--no-optional-locks", "rev-parse", "--verify", "-q", "HEAD"],
    );
    let rev_out = run_std_command_with_timeout(
        &mut rev_cmd,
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

fn build_isolated_readonly_git_command(
    worktree_root: &Path,
    env_state: &EnvFixState,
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
    cmd.current_dir(worktree_root);
    platform::strip_inherited_git_env(&mut cmd);
    platform::apply_platform_process_flags(&mut cmd, &policy_spec.policy);
    platform::prepare_process_group(&mut cmd);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("PATH", env_state.merged_path_env());
    cmd
}

#[derive(Default)]
struct StreamCollector {
    buf: Vec<u8>,
    done: bool,
    err: Option<String>,
}

fn spawn_pipe_reader<R: Read + Send + 'static>(
    mut reader: R,
) -> Arc<(Mutex<StreamCollector>, Condvar)> {
    let shared = Arc::new((Mutex::new(StreamCollector::default()), Condvar::new()));
    let thread_shared = Arc::clone(&shared);
    std::thread::spawn(move || {
        struct DoneGuard(Arc<(Mutex<StreamCollector>, Condvar)>);
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                let (lock, cvar) = &*self.0;
                let mut guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !guard.done {
                    guard.done = true;
                    cvar.notify_all();
                }
            }
        }

        let _done_guard = DoneGuard(Arc::clone(&thread_shared));
        let mut chunk = [0u8; 8192];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let (lock, _) = &*thread_shared;
                    let mut guard = lock
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.buf.extend_from_slice(&chunk[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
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

fn reap_child_bounded(
    child: &mut std::process::Child,
    exit_status: &mut Option<std::process::ExitStatus>,
    max_wait: Duration,
) {
    if exit_status.is_some() {
        return;
    }
    let deadline = Instant::now() + max_wait;
    let mut poll_sleep = Duration::from_millis(1);
    loop {
        match child.try_wait() {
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
    cmd: &mut std::process::Command,
    timeout: Duration,
    context: &str,
) -> Result<std::process::Output, AppError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut tree = platform::ProcessTreeHandle::prepare(cmd);
    let overall_deadline = Instant::now() + timeout;
    let mut child = cmd
        .spawn()
        .map_err(|err| AppError::io_error(format!("Failed to execute {context}: {err}")))?;
    tree.attach_pid(child.id());

    let stdout_collector = child.stdout.take().map(spawn_pipe_reader);
    let stderr_collector = child.stderr.take().map(spawn_pipe_reader);

    let mut poll_sleep = Duration::from_millis(1);
    let mut timed_out = false;
    let mut exit_status: Option<std::process::ExitStatus> = None;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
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
                let outcome = tree.terminate_tree_sync(
                    false,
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
                    reap_child_bounded(&mut child, &mut exit_status, Duration::from_millis(200));
                }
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
            reap_child_bounded(&mut child, &mut exit_status, Duration::from_millis(200));
        }

        let drain_budget = if outcome.is_confirmed_exited() {
            Duration::from_millis(150)
        } else {
            Duration::from_millis(30)
        };
        if let Some(ref c) = stderr_collector {
            stderr = wait_stream_until_deadline(c, Instant::now() + drain_budget).1;
        }
        return Err(build_unified_timeout_error(
            context,
            timeout,
            &stderr,
            exit_status,
            outcome,
        ));
    }

    if let Some(err_msg) = stdout_read_err {
        return Err(AppError::io_error(format!(
            "Failed reading {context} stdout: {err_msg}"
        )));
    }
    if let Some(err_msg) = stderr_read_err {
        return Err(AppError::io_error(format!(
            "Failed reading {context} stderr: {err_msg}"
        )));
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
    worktree_root: &Path,
    env_state: &EnvFixState,
) -> Result<PorcelainStatusSummary, AppError> {
    let mut cmd = build_isolated_readonly_git_command(
        worktree_root,
        env_state,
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
        &mut cmd,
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
    use super::*;
    use crate::ipc::AppErrorCode;

    fn is_git_init_args(args: &[&str]) -> bool {
        let mut iter = args.iter().copied();
        while let Some(arg) = iter.next() {
            if matches!(
                arg,
                "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
            ) {
                let _ = iter.next();
                continue;
            }
            if arg.starts_with('-') {
                continue;
            }
            return arg == "init";
        }
        false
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

        fn assert_repo_boundary(&self) {
            let canonical_base =
                fs::canonicalize(self.base_dir()).expect("canonicalize test base_dir");
            let canonical_cwd = fs::canonicalize(&self.path).expect("canonicalize test repo cwd");
            assert!(
                canonical_cwd.starts_with(&canonical_base),
                "Test cwd {} escaped base_dir {}",
                canonical_cwd.display(),
                canonical_base.display()
            );

            let out = run_test_git(
                &self.path,
                &self.empty_gitconfig,
                &[
                    "--no-optional-locks",
                    "rev-parse",
                    "--git-dir",
                    "--git-common-dir",
                    "--show-toplevel",
                ],
            );
            assert!(
                out.status.success(),
                "assert_repo_boundary rev-parse failed in {}: {}",
                self.path.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            let lines: Vec<&[u8]> = out
                .stdout
                .split(|&b| b == b'\n')
                .map(|line| trim_ascii_bytes(line.strip_suffix(b"\r").unwrap_or(line)))
                .filter(|line| !line.is_empty())
                .collect();
            assert_eq!(
                lines.len(),
                3,
                "Expected 3 rev-parse paths in assert_repo_boundary, got {}",
                lines.len()
            );
            for (label, raw_bytes) in [
                ("git-dir", lines[0]),
                ("git-common-dir", lines[1]),
                ("show-toplevel", lines[2]),
            ] {
                let parsed_path = platform::path_buf_from_raw_bytes(raw_bytes)
                    .expect("decode rev-parse path bytes");
                let resolved_path = if parsed_path.is_absolute() {
                    parsed_path
                } else {
                    self.path.join(parsed_path)
                };
                let canonical = fs::canonicalize(&resolved_path).unwrap_or_else(|err| {
                    panic!(
                        "canonicalize {label} ({}) failed: {err}",
                        resolved_path.display()
                    )
                });
                assert!(
                    canonical.starts_with(&canonical_base),
                    "Test {label} {} escaped base_dir {}",
                    canonical.display(),
                    canonical_base.display()
                );
            }
        }

        fn git(&self, args: &[&str]) -> std::process::Output {
            if is_git_init_args(args) {
                let canonical_base =
                    fs::canonicalize(self.base_dir()).expect("canonicalize test base_dir");
                let canonical_cwd =
                    fs::canonicalize(&self.path).expect("canonicalize test repo cwd");
                assert!(
                    canonical_cwd.starts_with(&canonical_base),
                    "Test init cwd {} escaped base_dir {}",
                    canonical_cwd.display(),
                    canonical_base.display()
                );
            } else {
                self.assert_repo_boundary();
            }
            run_test_git(&self.path, &self.empty_gitconfig, args)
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

        fn write_file(&self, rel: &str, content: &str) {
            self.assert_repo_boundary();
            let rel_path = Path::new(rel);
            assert!(
                !rel_path.is_absolute()
                    && !rel_path
                        .components()
                        .any(|c| matches!(c, Component::ParentDir)),
                "write_file path must stay relative inside repo: {rel}"
            );
            let target = self.path.join(rel_path);
            let canonical_base =
                fs::canonicalize(self.base_dir()).expect("canonicalize test base_dir");
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
                let canonical_parent =
                    fs::canonicalize(parent).expect("canonicalize test file parent");
                assert!(
                    canonical_parent.starts_with(&canonical_base),
                    "write_file parent {} escaped base_dir {}",
                    canonical_parent.display(),
                    canonical_base.display()
                );
            }
            fs::write(&target, content).expect("write test file");
        }
    }

    fn run_test_git(cwd: &Path, empty_gitconfig: &Path, args: &[&str]) -> std::process::Output {
        let env_state = EnvFixState::shared();
        let git_program = env_state.resolve_git_program_os(None);
        let policy_spec = platform::build_git_command_spec(
            platform::current_platform(),
            None,
            args,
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
        cmd.output().expect("spawn test git command")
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
        let err = run_std_command_with_timeout(&mut cmd, Duration::from_millis(60), "sleep test")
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
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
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

        let mut cmd = match platform::current_platform() {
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
            &mut cmd,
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
}
