//! 提交 OID、父链、装饰与消息元数据只读解析。

use super::{
    is_valid_oid_bytes, run_readonly_git, select_empty_tree_oid, trim_ascii_bytes, GitRepoBinding,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::AppError;
use crate::repo_manager::RepoHandle;
use std::collections::BTreeSet;
use std::ffi::OsString;

/// 校验请求 `repo_id` 非空、无控制字符且与目标 `RepoHandle` 完全一致
pub(super) fn validate_handle_repo_id(handle: &RepoHandle, repo_id: &str) -> Result<(), AppError> {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || repo_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "repoId must be non-empty and contain no control characters",
        ));
    }
    if repo_id != handle.repo_id() {
        return Err(AppError::invalid_input(format!(
            "Repository id mismatch: requested '{repo_id}', handle has '{}'",
            handle.repo_id()
        )));
    }
    Ok(())
}

/// 校验必填非空且不含控制字符的文本字段
pub(super) fn validate_non_empty_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(())
}

/// 校验 Git 引用或提交对象参数（非空、无空白或控制字符且不得以 `'-'` 开头，防止选项注入）
pub(super) fn validate_git_rev_arg(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain whitespace or control characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not start with '-'"
        )));
    }
    Ok(())
}

/// 纯只读将任意引用名、标签或短/完整 OID 解析为规范小写提交 OID（非提交对象或无效引用返回 `InvalidInput`）
pub(super) async fn resolve_commit_oid_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    rev: &str,
    label: &str,
) -> Result<String, AppError> {
    let commit_spec = format!("{rev}^{{commit}}");
    let args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from(commit_spec),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("Resolving {label} cancelled"),
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::invalid_input(format!(
            "Unable to resolve {label} '{rev}' to a valid commit"
        )));
    }
    let raw_oid = trim_ascii_bytes(&output.stdout);
    if !is_valid_oid_bytes(raw_oid) {
        return Err(AppError::git_error(
            format!("git rev-parse returned malformed commit OID for {label} '{rev}'"),
            output.status_code,
            Some(output.sanitized_stderr()),
            None,
            None,
            None,
        ));
    }
    Ok(std::str::from_utf8(raw_oid)
        .expect("ASCII hex OID is valid UTF-8")
        .to_ascii_lowercase())
}

/// 纯只读读取指定提交的全部父提交 OID 列表（保持提交对象内原始 parent 顺序）
pub(super) async fn read_commit_parent_oids_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    commit_oid: &str,
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=%P"),
        OsString::from(commit_oid),
        OsString::from("--"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit parent lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git log parent lookup failed for commit '{commit_oid}'"),
            None,
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let parents: Vec<String> = text
        .split_ascii_whitespace()
        .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
        .map(str::to_ascii_lowercase)
        .collect();
    Ok(parents)
}

/// 为指定提交选择对比基准父节点，返回 `(selected_parent_oid, diff_base_oid)`：
/// - 根提交：`requested_parent_oid` 必须为 `None`，返回 `(None, EMPTY_TREE_OID)`；
/// - 普通/合并提交：`requested_parent_oid` 为 `None` 时默认选第 0 个 parent；指定时校验其确实属于 `parent_oids`。
pub(super) async fn select_commit_parent_base(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    paths: &state::RepoGitPaths,
    commit_oid: &str,
    parent_oids: &[String],
    requested_parent_oid: Option<&str>,
) -> Result<(Option<String>, String), AppError> {
    if parent_oids.is_empty() {
        if let Some(req_parent) = requested_parent_oid {
            return Err(AppError::invalid_input(format!(
                "Root commit '{commit_oid}' has no parents; parentOid '{req_parent}' is invalid"
            )));
        }
        let empty_tree = select_empty_tree_oid(&paths.git_dir, &paths.common_dir);
        return Ok((None, empty_tree.to_string()));
    }

    let Some(raw_req) = requested_parent_oid else {
        let first = parent_oids[0].clone();
        return Ok((Some(first.clone()), first));
    };

    let req_lower = raw_req.trim().to_ascii_lowercase();
    if let Some(exact) = parent_oids.iter().find(|p| **p == req_lower) {
        return Ok((Some(exact.clone()), exact.clone()));
    }

    if req_lower.len() >= 4 && req_lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        let prefix_matches: Vec<&String> = parent_oids
            .iter()
            .filter(|p| p.starts_with(&req_lower))
            .collect();
        if prefix_matches.len() == 1 {
            let matched = prefix_matches[0].clone();
            return Ok((Some(matched.clone()), matched));
        }
    }

    if let Ok(resolved_parent) =
        resolve_commit_oid_readonly(runner, binding, raw_req, "parentOid").await
    {
        if let Some(matched) = parent_oids.iter().find(|p| **p == resolved_parent) {
            return Ok((Some(matched.clone()), matched.clone()));
        }
    }

    Err(AppError::invalid_input(format!(
        "Requested parentOid '{raw_req}' is not a parent of commit '{commit_oid}'"
    )))
}

/// 纯只读采集仓库内真实存在的远端符号引用全名集合（如 `refs/remotes/origin/HEAD`），
/// 用于在历史/详情引用徽标中仅过滤真实远端符号引用，保留合法本地分支 `refs/heads/staging/HEAD` 与标签 `refs/tags/releases/HEAD`（P2-06）
pub(super) async fn read_remote_symref_names_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<BTreeSet<String>, AppError> {
    let args = [
        OsString::from("for-each-ref"),
        OsString::from("--format=%(refname)%00%(symref)"),
        OsString::from("refs/remotes"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Remote symref lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!(
                "git for-each-ref refs/remotes failed in {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }

    let mut symrefs = BTreeSet::new();
    for raw_line in output.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(2, |&b| b == 0);
        let (Some(ref_bytes), Some(sym_bytes)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !trim_ascii_bytes(sym_bytes).is_empty() {
            let full_name = String::from_utf8_lossy(ref_bytes).into_owned();
            if !full_name.is_empty() {
                symrefs.insert(full_name);
            }
        }
    }
    Ok(symrefs)
}

/// 解析 `git log --decorate=full` 的 `%D` 引用徽标串（P2-06）：
/// - 仅过滤真实远端符号引用（如 `refs/remotes/<remote>/HEAD` 或 `refs/remotes/<remote>/HEAD -> ...`）；
/// - 完整保留合法本地分支（如 `refs/heads/staging/HEAD` -> `staging/HEAD`）、合法标签（如 `refs/tags/releases/HEAD` -> `tag: releases/HEAD`）、
///   `HEAD` / `HEAD -> <branch>` 与普通远端追踪分支短名。
pub(super) fn parse_decorate_badges(raw: &str, remote_symrefs: &BTreeSet<String>) -> Vec<String> {
    let mut badges = Vec::new();
    for token in raw.split(", ").map(str::trim).filter(|s| !s.is_empty()) {
        if token == "HEAD" {
            badges.push("HEAD".to_string());
            continue;
        }
        if let Some(target) = token.strip_prefix("HEAD -> ") {
            let short = target.strip_prefix("refs/heads/").unwrap_or(target);
            badges.push(format!("HEAD -> {short}"));
            continue;
        }
        if let Some(tag_ref) = token.strip_prefix("tag: ") {
            let short = tag_ref.strip_prefix("refs/tags/").unwrap_or(tag_ref);
            badges.push(format!("tag: {short}"));
            continue;
        }
        if let Some((lhs, _rhs)) = token.split_once(" -> ") {
            // 任何远端命名空间下的 `->` 符号引用指向（如 `refs/remotes/origin/HEAD -> refs/remotes/origin/main`）一律过滤
            if lhs.starts_with("refs/remotes/") || remote_symrefs.contains(lhs) {
                continue;
            }
            badges.push(token.to_string());
            continue;
        }
        if let Some(branch_short) = token.strip_prefix("refs/heads/") {
            badges.push(branch_short.to_string());
            continue;
        }
        if let Some(remote_short) = token.strip_prefix("refs/remotes/") {
            if remote_symrefs.contains(token) {
                continue;
            }
            badges.push(remote_short.to_string());
            continue;
        }
        if let Some(tag_short) = token.strip_prefix("refs/tags/") {
            badges.push(format!("tag: {tag_short}"));
            continue;
        }
        if remote_symrefs.contains(token) {
            continue;
        }
        badges.push(token.to_string());
    }
    badges
}

/// 将 Git 完整原始提交说明 `%B` 按实际首行（兼容 `\r\n` 与 `\n`）无损拆分为 `(subject, body)`（P1-16）：
/// - 绝不使用 `%s` / `%b`（`%s` 会折叠多行首段，`%b` 会丢弃首段第二行）；
/// - 标准 `标题\n\n正文` 仅剥离标题后的单个空行分隔符，多行首段 `标题\n第二行\n\n正文` 完整保留 `第二行\n\n正文` 于 `body`。
pub(super) fn split_commit_message_raw(raw: &str) -> (String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed_end = normalized.trim_end_matches(['\r', '\n']);
    match trimmed_end.split_once('\n') {
        Some((first_line, rest)) => {
            let subject = first_line.trim_end_matches('\r').to_string();
            let body = rest.strip_prefix('\n').unwrap_or(rest).to_string();
            (subject, body)
        }
        None => (trimmed_end.to_string(), String::new()),
    }
}

/// 解析 `--format=tformat:<F1>%x00<F2>%x00...%x00<Fk>%x00`（无 `-z`）的无歧义 NUL 分隔日志流（P1-16）：
/// - 每条记录严格包含 `fields_per_record` 个以 `\0` 终止的字段；
/// - `tformat:` 附加的换行仅落在下条记录字段 0（纯十六进制 `%H`）前导及流末尾，绝不污染 `%B` 或其他字段；
/// - 提交说明含 `0x1f`、多行首段或为空串均无损保真。
pub(super) fn parse_nul_delimited_log_records<'a>(
    stdout: &'a [u8],
    fields_per_record: usize,
    label: &str,
) -> Result<Vec<Vec<&'a [u8]>>, AppError> {
    if trim_ascii_bytes(stdout).is_empty() {
        return Ok(Vec::new());
    }
    let mut parts: Vec<&'a [u8]> = stdout.split(|&b| b == 0).collect();
    let Some(tail) = parts.pop() else {
        return Ok(Vec::new());
    };
    if !trim_ascii_bytes(tail).is_empty() || !parts.len().is_multiple_of(fields_per_record) {
        return Err(AppError::git_error(
            format!("Malformed NUL-delimited {label} record stream"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let mut records = Vec::with_capacity(parts.len() / fields_per_record);
    for chunk in parts.chunks_exact(fields_per_record) {
        records.push(chunk.to_vec());
    }
    Ok(records)
}

/// 纯只读检测 `ancestor_oid` 是否为 `descendant_oid` 的祖先提交（`git merge-base --is-ancestor`）
pub(super) async fn is_commit_ancestor_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    ancestor_oid: &str,
    descendant_oid: &str,
    cancel_label: &str,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("merge-base"),
        OsString::from("--is-ancestor"),
        OsString::from(ancestor_oid),
        OsString::from(descendant_oid),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(None, cancel_label, None, None));
    }
    if output.success {
        Ok(true)
    } else if output.status_code == Some(1) {
        Ok(false)
    } else {
        Err(output.to_git_error(
            &format!(
                "git merge-base --is-ancestor failed for '{ancestor_oid}' and '{descendant_oid}'"
            ),
            None,
        ))
    }
}
