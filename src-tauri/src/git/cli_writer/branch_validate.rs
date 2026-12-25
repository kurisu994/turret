//! 分支请求参数词法与语义校验：分支名规范化、会话捕获及只读 Git 名称核验。

use super::write_errors::classify_git_write_error;
use super::write_support::build_readonly_aux_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    validate_optional_commit_oid, validate_plain_branch_name, AppError, BranchCreateRequest,
    BranchDeleteRequest, BranchRenameRequest, MergeBranchRequest, RebaseBranchRequest,
    MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};
use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::Arc;

pub(super) fn validate_branch_name_lexical(branch_name: &str) -> Result<(), AppError> {
    if branch_name.trim().is_empty() {
        return Err(AppError::invalid_input("Branch name must not be empty"));
    }
    if branch_name.contains('\0') {
        return Err(AppError::invalid_input(
            "Branch name cannot contain NUL bytes",
        ));
    }
    if branch_name.starts_with('-') {
        return Err(AppError::invalid_input("Branch name cannot start with '-'"));
    }
    if branch_name == "HEAD" || branch_name == "@" {
        return Err(AppError::invalid_input(format!(
            "Branch name '{branch_name}' is reserved by Git"
        )));
    }
    if branch_name.contains("@{") {
        return Err(AppError::invalid_input(
            "Branch name cannot contain '@{' sequence",
        ));
    }
    Ok(())
}

/// 校验分支写请求必填标识字段非空且不含控制字符
fn validate_branch_required_token(field_name: &str, raw: &str) -> Result<(), AppError> {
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

/// 校验分支写请求的乐观并发版本号位于安全整数区间内
fn validate_branch_expected_state_version(value: u64) -> Result<(), AppError> {
    if !(MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT).contains(&value) {
        return Err(AppError::invalid_input(format!(
            "expectedStateVersion 必须位于 {MIN_EXPECTED_STATE_VERSION}..={MAX_JS_SAFE_INT} 安全整数区间内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验分支写请求中的 Git 引用或提交参数（非空、无空白或控制字符、拒绝以 `'-'` 开头防选项注入）
fn validate_branch_ref_arg(field_name: &str, raw: &str) -> Result<(), AppError> {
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

/// 将本地分支短名或完整本地引用 `refs/heads/<short>` 归一为合法短名；
/// 明确拒绝 `refs/tags/`、`refs/remotes/` 及其他非本地分支完整引用，防止跨命名空间误操作
pub(super) fn normalize_local_branch_name(field_name: &str, raw: &str) -> Result<String, AppError> {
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
    if let Some(short) = raw.strip_prefix("refs/heads/") {
        validate_plain_branch_name(field_name, short, true)?;
        return Ok(short.to_string());
    }
    if raw.starts_with("refs/tags/") || raw.starts_with("refs/remotes/") || raw.starts_with("refs/")
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 仅允许本地分支短名或 refs/heads/<name>，拒绝非本地分支引用 '{raw}'"
        )));
    }
    validate_plain_branch_name(field_name, raw, true)?;
    Ok(raw.to_string())
}

/// 校验创建本地分支请求参数（防空值、控制字符、非法分支名、版本号越界与 `'-'` 选项注入）
pub(crate) fn validate_branch_create_request(req: &BranchCreateRequest) -> Result<(), AppError> {
    validate_branch_required_token("repoId", &req.repo_id)?;
    validate_branch_required_token("operationId", &req.operation_id)?;
    validate_branch_expected_state_version(req.expected_state_version)?;
    validate_plain_branch_name("name", &req.name, true)?;
    if let Some(ref start_point) = req.start_point {
        validate_branch_ref_arg("startPoint", start_point)?;
    }
    Ok(())
}

/// 校验重命名本地分支请求参数（支持 `oldName` 传短名或 `refs/heads/<short>`；防空值、非法分支名、同名重命名与 `'-'` 选项注入）
pub(crate) fn validate_branch_rename_request(req: &BranchRenameRequest) -> Result<(), AppError> {
    validate_branch_required_token("repoId", &req.repo_id)?;
    validate_branch_required_token("operationId", &req.operation_id)?;
    validate_branch_expected_state_version(req.expected_state_version)?;
    let normalized_old = normalize_local_branch_name("oldName", &req.old_name)?;
    validate_plain_branch_name("newName", &req.new_name, true)?;
    if normalized_old == req.new_name {
        return Err(AppError::invalid_input(
            "新分支名称与旧分支名称相同，无需重命名",
        ));
    }
    Ok(())
}

/// 校验删除本地分支请求参数（支持 `name` 传短名或 `refs/heads/<short>`，拒绝 `refs/tags/` 与 `refs/remotes/`，
/// 校验可选 `expectedOid` 格式，且当 `force == true` 时强制要求携带完整合法的 `expectedOid`，C-R1-P0-02）
pub(crate) fn validate_branch_delete_request(req: &BranchDeleteRequest) -> Result<(), AppError> {
    validate_branch_required_token("repoId", &req.repo_id)?;
    validate_branch_required_token("operationId", &req.operation_id)?;
    validate_branch_expected_state_version(req.expected_state_version)?;
    normalize_local_branch_name("name", &req.name)?;
    validate_optional_commit_oid("expectedOid", req.expected_oid.as_deref())?;
    if req.force && req.expected_oid.is_none() {
        return Err(AppError::invalid_input(
            "强制删除本地分支必须提供完整合法的 expectedOid，禁止缺少目标提交校验执行强删",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "force_delete_requires_expected_oid",
            "field": "expectedOid",
        })));
    }
    Ok(())
}

/// 校验显式合并分支请求参数（防空值、版本号越界与 `'-'` 选项注入）
pub(crate) fn validate_merge_branch_request(req: &MergeBranchRequest) -> Result<(), AppError> {
    validate_branch_required_token("repoId", &req.repo_id)?;
    validate_branch_required_token("operationId", &req.operation_id)?;
    validate_branch_expected_state_version(req.expected_state_version)?;
    validate_branch_ref_arg("sourceRef", &req.source_ref)?;
    Ok(())
}

/// 校验显式变基分支请求参数（防空值、版本号越界与 `'-'` 选项注入）
pub(crate) fn validate_rebase_branch_request(req: &RebaseBranchRequest) -> Result<(), AppError> {
    validate_branch_required_token("repoId", &req.repo_id)?;
    validate_branch_required_token("operationId", &req.operation_id)?;
    validate_branch_expected_state_version(req.expected_state_version)?;
    validate_branch_ref_arg("ontoRef", &req.onto_ref)?;
    Ok(())
}

/// 捕获并校验当前活跃仓库会话令牌，防止已关闭或过期会话进入写队列
pub(super) fn capture_active_branch_session(
    handle: &RepoHandle,
    repo_id: &str,
    operation_id: &str,
    op_label: &str,
) -> Result<Arc<RepoSessionToken>, AppError> {
    let session_token = handle.session_token();
    if !handle.is_session_token_current(&session_token) {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!("仓库 '{repo_id}' 的会话已关闭或过期，拒绝执行{op_label}"),
            Some(operation_id.to_string()),
            Some(cur_state),
            Some(cur_index),
        ));
    }
    Ok(session_token)
}

/// 使用原生 `git check-ref-format --branch` 二次校验本地分支短名合法性
pub(super) async fn verify_branch_name_with_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    field_name: &str,
    branch_name: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    validate_plain_branch_name(field_name, branch_name, true)?;
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("check-ref-format"),
        OsString::from("--branch"),
        OsString::from(branch_name),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git check-ref-format cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        let detail = output.sanitized_stderr();
        let msg = if detail.trim().is_empty() {
            format!("非法分支名称 '{branch_name}'")
        } else {
            format!("非法分支名称 '{branch_name}': {}", detail.trim())
        };
        return Err(AppError::invalid_input(msg));
    }
    Ok(())
}

/// 纯只读枚举仓库全部本地分支完整引用名（精确大小写匹配，兼容松散引用、packed-refs 与 reftable）
pub(super) async fn list_local_branch_ref_names(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashSet<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("show-ref"),
        OsString::from("--heads"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git show-ref cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        if output.status_code == Some(1) && output.stdout.is_empty() {
            return Ok(HashSet::new());
        }
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git show-ref",
        ));
    }
    let refs = output
        .stdout_lossy()
        .lines()
        .filter_map(|line| {
            line.trim_end_matches('\r')
                .split_once(' ')
                .map(|(_, refname)| refname.trim().to_string())
        })
        .filter(|name| !name.is_empty())
        .collect();
    Ok(refs)
}

/// 检查指定完整引用（如 `refs/remotes/...`、`refs/tags/...`）是否存在
pub(super) async fn exact_ref_exists(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    full_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<bool, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("show-ref"),
        OsString::from("--verify"),
        OsString::from("--quiet"),
        OsString::from(full_ref),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs);
    let output = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git show-ref cancelled",
            None,
            None,
        ));
    }
    if output.success {
        return Ok(true);
    }
    if output.status_code == Some(1) {
        return Ok(false);
    }
    Err(classify_git_write_error(
        &output,
        &ctx.git_dir,
        &ctx.operation_id,
        "git show-ref",
    ))
}
