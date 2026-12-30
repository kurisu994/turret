//! HEAD、引用与进行中操作状态解析。

use super::{
    build_isolated_readonly_git_command, is_invalid_ref_placeholder, is_safe_ref_name,
    is_valid_oid_bytes, parse_symbolic_ref_target_bytes, run_std_command_with_timeout_cancellable,
    trim_ascii_bytes, RepoGitPaths, GIT_READONLY_PROBE_TIMEOUT, MAX_SYMBOLIC_REF_DEPTH,
};
use crate::env_fix::{CancellationToken, EnvFixState};
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use crate::ipc::RepoOperationKind;
use std::ffi::OsString;
use std::fs;
use std::path::Path;

pub(super) fn config_uses_non_files_ref_storage(dir: &Path) -> bool {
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

pub(super) fn has_non_files_ref_backend(paths: &RepoGitPaths) -> bool {
    paths.git_dir.join("reftable").is_dir()
        || paths.common_dir.join("reftable").is_dir()
        || config_uses_non_files_ref_storage(&paths.common_dir)
        || (paths.git_dir != paths.common_dir && config_uses_non_files_ref_storage(&paths.git_dir))
}

/// 探测 `git_dir/HEAD` 与对应松散/打包引用，并在 `reftable`/`.invalid` 等非 files 后端时回退只读 Git CLI
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn probe_head_state(
    paths: &RepoGitPaths,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    probe_head_state_with_env(paths, EnvFixState::shared())
}

pub(super) fn probe_head_state_with_env(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    probe_head_state_with_env_and_overrides(paths, env_state, &[])
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn probe_head_state_with_env_and_overrides(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    probe_head_state_with_env_overrides_and_cancel(paths, env_state, extra_envs, None)
}

pub(super) fn probe_head_state_with_env_overrides_and_cancel(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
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
        return probe_head_via_git_cli(paths, env_state, extra_envs, false, cancel);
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
            return probe_head_via_git_cli(paths, env_state, extra_envs, true, cancel);
        }
        let target = match std::str::from_utf8(target_bytes) {
            Ok(s) => s,
            Err(_) => return probe_head_via_git_cli(paths, env_state, extra_envs, false, cancel),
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

/// 当引用存储为 `reftable`、`refs/heads/.invalid` 或非 files 后端时，使用带隔离、取消令牌与超时的只读 Git CLI 解析 HEAD（P1-R7-07）
pub(super) fn probe_head_via_git_cli(
    paths: &RepoGitPaths,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    invalid_placeholder_without_backend: bool,
    cancel: Option<&CancellationToken>,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let worktree_root = &paths.worktree_root;
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("git symbolic-ref in {} cancelled", worktree_root.display()),
            None,
            None,
        ));
    }
    let sym_cmd = build_isolated_readonly_git_command(
        paths,
        env_state,
        extra_envs,
        &["--no-optional-locks", "symbolic-ref", "-q", "HEAD"],
    )?;
    let sym_out = run_std_command_with_timeout_cancellable(
        sym_cmd,
        GIT_READONLY_PROBE_TIMEOUT,
        cancel,
        &format!("git symbolic-ref in {}", worktree_root.display()),
    )?;
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("git symbolic-ref in {} cancelled", worktree_root.display()),
            None,
            None,
        ));
    }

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
    )?;
    let rev_out = run_std_command_with_timeout_cancellable(
        rev_cmd,
        GIT_READONLY_PROBE_TIMEOUT,
        cancel,
        &format!("git rev-parse in {}", worktree_root.display()),
    )?;
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("git rev-parse in {} cancelled", worktree_root.display()),
            None,
            None,
        ));
    }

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
pub(super) fn resolve_ref_target(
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
    paths: &RepoGitPaths,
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
    paths: &RepoGitPaths,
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
pub(super) fn probe_operation_state(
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

pub(super) fn read_u32_file(path: &Path) -> Option<u32> {
    let content = fs::read_to_string(path).ok()?;
    content.trim().parse::<u32>().ok()
}

/// 扫描 `git_dir/sequencer/todo` 非空非注释有效指令行，按首条有效指令动词区分 CherryPicking / Reverting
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
