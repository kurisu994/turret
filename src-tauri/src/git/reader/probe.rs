//! 只读 HEAD、引用与进行中操作探测。
use crate::git::state;

use super::{
    check_cancelled, run_readonly_git, trim_ascii_bytes, GitRepoBinding, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::ipc::RepoOperationKind;
use std::ffi::OsString;
use std::fs;
use std::path::Path;

/// 符号引用最大解析深度，防止环形引用导致无限循环
pub(super) const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 纯只读探测仓库 HEAD 状态（直接读取 files 引用后端，非 files / reftable / `.invalid` 时回退只读 Git CLI，绝不运行 `git status`）
pub(super) async fn probe_head_state_readonly(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    cancel: Option<&CancellationToken>,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    check_cancelled(cancel, "HEAD probe cancelled")?;

    let paths_clone = paths.clone();
    let local_probe =
        tokio::task::spawn_blocking(move || try_probe_head_files_backend(&paths_clone))
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining HEAD probe: {err}"))
            })??;

    match local_probe {
        HeadFilesProbe::Resolved(kind, branch, oid) => Ok((kind, branch, oid)),
        HeadFilesProbe::NeedCli {
            invalid_placeholder_without_backend,
        } => {
            probe_head_via_readonly_cli(
                runner,
                binding,
                invalid_placeholder_without_backend,
                cancel,
            )
            .await
        }
    }
}

pub(super) enum HeadFilesProbe {
    Resolved(HeadKind, Option<String>, Option<String>),
    NeedCli {
        invalid_placeholder_without_backend: bool,
    },
}

pub(super) fn try_probe_head_files_backend(
    paths: &state::RepoGitPaths,
) -> Result<HeadFilesProbe, AppError> {
    if has_non_files_ref_backend(paths) {
        return Ok(HeadFilesProbe::NeedCli {
            invalid_placeholder_without_backend: false,
        });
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
            return Ok(HeadFilesProbe::NeedCli {
                invalid_placeholder_without_backend: true,
            });
        }
        let Ok(target) = std::str::from_utf8(target_bytes) else {
            return Ok(HeadFilesProbe::NeedCli {
                invalid_placeholder_without_backend: false,
            });
        };
        let head_branch = target
            .strip_prefix("refs/heads/")
            .filter(|branch| !branch.is_empty())
            .map(ToString::to_string);
        let resolved_oid = resolve_ref_target_files(paths, target)?;
        let head_kind = if resolved_oid.is_some() {
            HeadKind::Normal
        } else {
            HeadKind::Unborn
        };
        return Ok(HeadFilesProbe::Resolved(
            head_kind,
            head_branch,
            resolved_oid,
        ));
    }

    if is_valid_oid_bytes(trimmed_head) {
        let oid = std::str::from_utf8(trimmed_head)
            .expect("ASCII hex OID is valid UTF-8")
            .to_ascii_lowercase();
        return Ok(HeadFilesProbe::Resolved(
            HeadKind::Detached,
            None,
            Some(oid),
        ));
    }

    Err(AppError::invalid_input(format!(
        "Unrecognized HEAD contents in {}",
        head_path.display()
    )))
}

pub(super) async fn probe_head_via_readonly_cli(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    invalid_placeholder_without_backend: bool,
    cancel: Option<&CancellationToken>,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let worktree_root = &binding.worktree_root;
    let sym_args = [
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("HEAD"),
    ];
    let sym_out = run_readonly_git(
        runner,
        binding,
        &[],
        &sym_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if sym_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "HEAD probe cancelled",
            None,
            None,
        ));
    }

    let (is_symbolic, head_branch) = if sym_out.success {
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
    } else if sym_out.status_code == Some(1) {
        (false, None)
    } else if invalid_placeholder_without_backend {
        return Err(AppError::invalid_input(format!(
            "HEAD points to invalid ref placeholder without an active ref backend in {}",
            worktree_root.display()
        )));
    } else {
        return Err(sym_out.to_git_error(
            &format!("git symbolic-ref failed in {}", worktree_root.display()),
            None,
        ));
    };

    let rev_args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from("HEAD"),
    ];
    let rev_out = run_readonly_git(
        runner,
        binding,
        &[],
        &rev_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if rev_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "HEAD probe cancelled",
            None,
            None,
        ));
    }

    let head_oid = if rev_out.success {
        let raw_oid = trim_ascii_bytes(&rev_out.stdout);
        if !is_valid_oid_bytes(raw_oid) {
            return Err(AppError::invalid_input(format!(
                "git rev-parse returned malformed OID in {}",
                worktree_root.display()
            )));
        }
        Some(
            std::str::from_utf8(raw_oid)
                .expect("ASCII hex OID is valid UTF-8")
                .to_ascii_lowercase(),
        )
    } else if rev_out.status_code == Some(1) {
        None
    } else if invalid_placeholder_without_backend {
        return Err(AppError::invalid_input(format!(
            "HEAD points to invalid ref placeholder without an active ref backend in {}",
            worktree_root.display()
        )));
    } else {
        return Err(rev_out.to_git_error(
            &format!("git rev-parse failed in {}", worktree_root.display()),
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

pub(super) fn has_non_files_ref_backend(paths: &state::RepoGitPaths) -> bool {
    paths.git_dir.join("reftable").is_dir()
        || paths.common_dir.join("reftable").is_dir()
        || config_uses_non_files_ref_storage(&paths.common_dir)
        || (paths.git_dir != paths.common_dir && config_uses_non_files_ref_storage(&paths.git_dir))
}

pub(super) fn config_uses_non_files_ref_storage(dir: &Path) -> bool {
    let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&dir.join("config")) else {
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
                in_extensions =
                    trim_ascii_bytes(&line[1..close_idx]).eq_ignore_ascii_case(b"extensions");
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
                let val_part = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                let val = trim_ascii_bytes(val_part);
                if !val.is_empty() && !val.eq_ignore_ascii_case(b"files") {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn resolve_ref_target_files(
    paths: &state::RepoGitPaths,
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

pub(super) fn read_loose_ref_bytes_at(
    base_dir: &Path,
    ref_name: &str,
) -> Result<Option<Vec<u8>>, AppError> {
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

pub(super) fn read_loose_ref_bytes(
    paths: &state::RepoGitPaths,
    ref_name: &str,
) -> Result<Option<Vec<u8>>, AppError> {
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

pub(super) fn lookup_packed_ref(
    paths: &state::RepoGitPaths,
    ref_name: &str,
) -> Result<Option<String>, AppError> {
    let ref_bytes = ref_name.as_bytes();
    let common_packed = paths.common_dir.join("packed-refs");
    if common_packed.is_file() {
        let content = fs::read(&common_packed).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read packed-refs {}: {err}",
                common_packed.display()
            ))
        })?;
        if let Some(oid) = state::find_in_packed_refs_bytes(&content, ref_bytes) {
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
            if let Some(oid) = state::find_in_packed_refs_bytes(&content, ref_bytes) {
                return Ok(Some(oid));
            }
        }
    }
    Ok(None)
}

pub(super) fn parse_symbolic_ref_target_bytes(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii_bytes(raw);
    let is_ref_prefix = trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ref:"));
    if !is_ref_prefix {
        return None;
    }
    let target = trim_ascii_bytes(&trimmed[4..]);
    (!target.is_empty()).then_some(target)
}

pub(super) fn is_invalid_ref_placeholder(target: &[u8]) -> bool {
    target == b"refs/heads/.invalid" || target.ends_with(b"/.invalid")
}

pub(super) fn is_safe_ref_name(target: &str) -> bool {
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

pub(super) fn is_valid_oid_bytes(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

/// 严格按 `Rebasing > Merging > CherryPicking > Reverting > None` 优先级只读探测进行中仓库操作
pub(super) fn probe_operation_state_readonly(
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
    if let Some(op_kind) = probe_sequencer_todo_operation(git_dir) {
        return Ok((op_kind, None, None));
    }
    Ok((RepoOperationKind::None, None, None))
}

pub(super) fn read_u32_file(path: &Path) -> Option<u32> {
    let content = fs::read_to_string(path).ok()?;
    content.trim().parse::<u32>().ok()
}

pub(super) fn probe_sequencer_todo_operation(git_dir: &Path) -> Option<RepoOperationKind> {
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
