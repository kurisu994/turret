//! 同步引用安全校验：分支存在性、Push refspec 与 Pull fetch refspec 防覆盖本地分支。

use super::sync_command::build_sync_git_command;
use super::sync_remote::validate_sync_remote_name_final;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::{validate_plain_branch_name, AppError, PullStrategy, SyncAuthMode};
use crate::repo_manager::WriteContext;
use std::ffi::OsString;
use std::fs;
use std::path::Path;

/// 使用系统 `git check-ref-format --branch` 复核同步分支短名合法性（在最终参数构造处双重校验）
pub(super) async fn verify_sync_branch_name_with_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    allow_leading_plus: bool,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    validate_plain_branch_name("branchName", branch_name, allow_leading_plus)?;

    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("check-ref-format"),
        OsString::from("--branch"),
        OsString::from(branch_name),
    ];
    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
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
        return Err(AppError::invalid_input(format!(
            "分支名称 '{branch_name}' 未通过 git check-ref-format 校验"
        )));
    }
    Ok(())
}

/// 核验本地仓库中确实存在 `refs/heads/<branch_name>`（阻断仓库仅存 `main` 时以 `+main` 冒充强推 refspec）
pub(super) async fn verify_local_branch_exists_for_push(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let full_ref = state::full_local_branch_ref(branch_name)?;
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("show-ref"),
        OsString::from("--verify"),
        OsString::from("--quiet"),
        OsString::from(&full_ref),
    ];
    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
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
        return Err(AppError::invalid_input(format!(
            "本地分支 '{branch_name}'（{full_ref}）不存在，拒绝推送"
        )));
    }
    Ok(())
}

/// 在最终确定源分支与目标分支后统一校验并构造完整非强推显式 refspec（`refs/heads/<src>:refs/heads/<dst>`），
/// 彻底消除 `+main` 等合法特殊分支名被 Git 解释为强推 refspec 的语义缺口（R1-P0-01）。
pub(super) fn build_safe_push_refspec(
    src_branch: &str,
    dst_branch: &str,
) -> Result<(String, String), AppError> {
    let src_ref = state::full_local_branch_ref(src_branch)?;
    let dst_ref = state::full_local_branch_ref(dst_branch)?;
    let refspec = format!("{src_ref}:{dst_ref}");
    if !refspec.starts_with("refs/heads/")
        || refspec.starts_with('+')
        || refspec.starts_with('-')
        || refspec.matches(':').count() != 1
        || !dst_ref.starts_with("refs/heads/")
    {
        return Err(AppError::invalid_input(format!(
            "构造推送 refspec 违反非强推安全边界：'{refspec}'"
        )));
    }
    Ok((refspec, dst_ref))
}

/// 在最终确定远端、源分支与目标分支后构造安全 `git push` 参数（R1-P0-01 & R1-P2-06）：
/// - 显式禁用 `remote.<name>.mirror` 镜像配置，通过显式完整单分支 `refs/heads/<src>:refs/heads/<dst>` 避免继承 `remote.<name>.push` 强推映射；
/// - 始终开启 `--porcelain` 以获取结构化目标引用与拒绝类型输出；
/// - 严禁拼接 `--force` / `-f` / `--force-with-lease` / `--mirror` / `--all` / `--no-verify`。
pub(super) fn build_safe_push_git_args(
    effective_remote: &str,
    src_branch: &str,
    dst_branch: &str,
    set_upstream: bool,
) -> Result<(Vec<OsString>, String), AppError> {
    let remote = validate_sync_remote_name_final(effective_remote)?;
    let (refspec, dst_ref) = build_safe_push_refspec(src_branch, dst_branch)?;

    let mut args = Vec::with_capacity(9);
    if !remote.contains('=') {
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("remote.{remote}.mirror=false")));
    }
    args.push(OsString::from("push"));
    args.push(OsString::from("--porcelain"));
    args.push(OsString::from("--progress"));
    if set_upstream {
        args.push(OsString::from("--set-upstream"));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(remote));
    args.push(OsString::from(refspec));
    Ok((args, dst_ref))
}

/// 校验配置或请求给出的 Pull 来源引用严格为单一纯来源引用（RES-R1-P1-08）：
/// 禁止前导 `+`/`-`、禁止目标映射 `:`、禁止通配符 `*`/`?`/`[` 及非法控制字符，并通过 `git check-ref-format` 二次核验。
pub(super) async fn normalize_and_validate_pure_fetch_source_ref(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    raw_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty()
        || raw_ref != trimmed
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || trimmed.starts_with('+')
        || trimmed.starts_with('-')
        || trimmed.contains(':')
        || trimmed.contains('*')
        || trimmed.contains('?')
        || trimmed.contains('[')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed.ends_with('/')
        || trimmed.ends_with(".lock")
    {
        return Err(AppError::invalid_input(format!(
            "拉取来源引用 '{raw_ref}' 包含目标映射、强制标记或非法通配符，已拒绝执行 Pull"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "invalid_pull_source_ref",
            "rawSourceRef": raw_ref,
        })));
    }

    let full_source_ref = if let Some(short) = trimmed.strip_prefix("refs/heads/") {
        verify_sync_branch_name_with_git(runner, ctx, short, false, extra_envs).await?;
        format!("refs/heads/{short}")
    } else if trimmed.starts_with("refs/") {
        return Err(AppError::invalid_input(format!(
            "拉取来源引用 '{raw_ref}' 必须指向明确远端分支（refs/heads/<branch>），已拒绝非分支来源"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_branch_pull_source_ref",
            "rawSourceRef": raw_ref,
        })));
    } else {
        verify_sync_branch_name_with_git(runner, ctx, trimmed, false, extra_envs).await?;
        format!("refs/heads/{trimmed}")
    };

    let check_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("check-ref-format"),
        OsString::from(&full_source_ref),
    ];
    let mut check_cmd = build_sync_git_command(
        runner,
        ctx,
        &check_args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    check_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let check_out = runner
        .run_command(check_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if check_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git check-ref-format cancelled",
            None,
            None,
        ));
    }
    if !check_out.success {
        return Err(AppError::invalid_input(format!(
            "拉取来源引用 '{full_source_ref}' 未通过 git check-ref-format 校验"
        )));
    }
    Ok(full_source_ref)
}

/// 核验 `remote.<remote>.fetch` 配置不存在写入本地 `refs/heads/*` 或非远端追踪引用的危险目标映射（防止 Fetch / Push 附带修改非预期本地分支）
pub(super) async fn verify_remote_fetch_refspecs_do_not_target_local_heads(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let key = format!("remote.{remote}.fetch");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--null"),
        OsString::from("--get-all"),
        OsString::from("--"),
        OsString::from(&key),
    ];
    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git config remote fetch refspec check cancelled",
            None,
            None,
        ));
    }
    if !out.success {
        // 仅当键明确不存在（exit 1 且 stderr 为空）时放行；配置文件损坏、超时或异常一律 fail-closed 拒写！
        if out.status_code == Some(1) && out.stderr_lossy().trim().is_empty() {
            return Ok(());
        }
        return Err(AppError::invalid_input(format!(
            "无法安全读取远端 '{remote}' 的 fetch refspec 配置，已按安全策略拒绝写入"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unreadable_remote_fetch_refspec",
            "remoteName": remote,
        })));
    }
    for raw_spec in out.stdout.split(|&b| b == 0) {
        if raw_spec.is_empty() {
            continue;
        }
        let spec = String::from_utf8_lossy(raw_spec).trim().to_string();
        if spec.is_empty() || spec.starts_with('^') {
            continue;
        }
        if let Some((_, dst)) = spec.split_once(':') {
            let dst_norm = dst.trim();
            if dst_norm.is_empty() {
                continue;
            }
            let targets_local_or_unqualified = dst_norm == "HEAD"
                || dst_norm == "refs/heads"
                || dst_norm.starts_with("refs/heads/")
                || dst_norm == "refs/*"
                || !dst_norm.starts_with("refs/");
            if targets_local_or_unqualified {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote}' 的 fetch refspec 包含可能写入本地分支或非安全目标的映射（'{dst_norm}'），已拒绝执行同步"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_fetch_refspec",
                    "remoteName": remote,
                })));
            }
        }
    }
    Ok(())
}

/// 严格按 Git `builtin/pull.c` 语义解析 `.git/FETCH_HEAD`：过滤所有 `not-for-merge` 条目，要求唯一合法 `for-merge` 提交 OID（RES-R1-P1-09）
pub(super) fn parse_single_for_merge_fetch_head_oid(git_dir: &Path) -> Result<String, AppError> {
    let fetch_head_path = git_dir.join("FETCH_HEAD");
    let raw = fs::read_to_string(&fetch_head_path).map_err(|err| {
        AppError::invalid_input(format!(
            "拉取远端后无法读取 FETCH_HEAD（{err}），无法确认可整合的唯一上游提交"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "fetch_head_unreadable",
        }))
    })?;
    let mut merge_oids: Vec<String> = Vec::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, '\t');
        let Some(oid_raw) = parts.next() else {
            continue;
        };
        let Some(flag_raw) = parts.next() else {
            continue;
        };
        // 原生 git pull 仅整合标记列为空的 `for-merge` 条目，跳过所有 `not-for-merge`
        if !flag_raw.is_empty() {
            continue;
        }
        let oid = oid_raw.trim();
        if matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            let lowered = oid.to_ascii_lowercase();
            if !merge_oids.contains(&lowered) {
                merge_oids.push(lowered);
            }
        }
    }
    match merge_oids.len() {
        1 => Ok(merge_oids.remove(0)),
        0 => Err(AppError::invalid_input(
            "FETCH_HEAD 中不存在可整合的 for-merge 候选提交（全部条目为 not-for-merge 或为空），已拒绝合并/变基",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "fetch_head_no_merge_candidate",
        }))),
        count => Err(AppError::invalid_input(format!(
            "FETCH_HEAD 中存在 {count} 个不明确的 for-merge 候选提交，已拒绝合并/变基"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "fetch_head_ambiguous_merge_candidates",
            "candidateCount": count,
        }))),
    }
}

/// 在最终确定远端与来源分支后构造安全 `git pull` 参数（保留辅助函数供参数校验单测复用）
#[allow(dead_code)]
pub(super) fn build_safe_pull_git_args(
    effective_remote: Option<&str>,
    branch_name: Option<&str>,
    strategy: PullStrategy,
) -> Result<Vec<OsString>, AppError> {
    let mut args = vec![OsString::from("pull")];
    match strategy {
        PullStrategy::Merge => {
            args.push(OsString::from("--no-rebase"));
            args.push(OsString::from("--no-edit"));
        }
        PullStrategy::Rebase => {
            args.push(OsString::from("--rebase"));
        }
    }
    args.push(OsString::from("--progress"));

    if let Some(remote_raw) = effective_remote {
        let remote = validate_sync_remote_name_final(remote_raw)?;
        args.push(OsString::from("--"));
        args.push(OsString::from(remote));
        if let Some(branch) = branch_name {
            validate_plain_branch_name("branchName", branch, false)?;
            let full_source_ref = format!("refs/heads/{branch}");
            if !full_source_ref.starts_with("refs/heads/")
                || full_source_ref.starts_with('+')
                || full_source_ref.contains(':')
            {
                return Err(AppError::invalid_input(format!(
                    "拉取来源引用违反只读来源边界：'{full_source_ref}'"
                )));
            }
            args.push(OsString::from(full_source_ref));
        }
    } else if branch_name.is_some() {
        return Err(AppError::invalid_input(
            "指定拉取来源分支时必须先解析到合法远端名称",
        ));
    }

    Ok(args)
}
