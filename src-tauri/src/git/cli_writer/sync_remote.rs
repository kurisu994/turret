//! 同步远端读取与解析：Push/Pull 远端选择、配置读取及远端名最终校验。

use super::sync_command::build_sync_git_command;
use super::write_errors::classify_git_write_error;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{AppError, SyncAuthMode};
use crate::repo_manager::WriteContext;
use std::ffi::OsString;

/// 纯只读查询单个 Git 配置值（仅当退出码为 1 且无错误输出时视作键不存在返回 `Ok(None)`；
/// 任何配置语法错误、权限异常或超时均显式返回 `Err`，绝不静默降级为 `origin`，C-R1-P0-03 / R1-P1-05）
pub(super) async fn read_git_config_value_for_sync(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    key: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--get"),
        OsString::from(key),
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
            "git config lookup cancelled",
            None,
            None,
        ));
    }
    if output.timed_out {
        return Err(output.to_git_error(
            &format!("git config --get {key}"),
            Some(ctx.operation_id.clone()),
        ));
    }
    if !output.success {
        // Git `config --get` 在键不存在时稳定返回退出码 1 且 stderr 为空；其余非零退出（如坏 config 128、非法键 2）必须显式报错
        if output.status_code == Some(1) && output.stderr_lossy().trim().is_empty() {
            return Ok(None);
        }
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            &format!("git config --get {key}"),
        ));
    }
    let val = output.stdout_lossy().trim().to_string();
    if val.is_empty() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

/// 纯只读查询仓库已配置的全部远端列表
pub(super) async fn list_configured_remotes_for_sync(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("remote"),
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
            "git remote lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git remote",
        ));
    }
    Ok(output
        .stdout_lossy()
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect())
}

/// Push / Publish 目标远端解析输入（按 Git 推送优先级顺序裁定）
#[derive(Debug, Clone, Default)]
pub(super) struct PushRemoteResolutionInputs {
    pub(super) branch_push_remote: Option<String>,
    pub(super) remote_push_default: Option<String>,
    pub(super) branch_remote: Option<String>,
    pub(super) configured_remotes: Vec<String>,
}

/// 纯函数解析 Push / Publish 目标远端（C-R1-P0-03 / R1-P1-05）：
/// 严格按 `branch.<name>.pushRemote` → `remote.pushDefault` → `branch.<name>.remote` → `origin` 解析；
/// 命中本地自引用远端 `.`（如跟踪本地分支）时严禁静默降级为 `origin`，直接返回明确错误要求显式选择目标远端；
/// 仅当以上配置均未设置且仓库恰好只有一个远端时才采用唯一远端；存在多远端且目标有歧义时明确报错。
pub(super) fn select_push_remote(inputs: &PushRemoteResolutionInputs) -> Result<String, AppError> {
    let normalize = |opt: Option<&String>| -> Option<String> {
        opt.map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };

    for (source_label, candidate) in [
        (
            "branch.<name>.pushRemote",
            normalize(inputs.branch_push_remote.as_ref()),
        ),
        (
            "remote.pushDefault",
            normalize(inputs.remote_push_default.as_ref()),
        ),
        (
            "branch.<name>.remote",
            normalize(inputs.branch_remote.as_ref()),
        ),
    ] {
        if let Some(remote) = candidate {
            if remote == "." {
                return Err(AppError::invalid_input(format!(
                    "推送远端配置 {source_label} 指向本地仓库 '.'（非远端仓库），拒绝静默降级为 origin；请显式指定推送目标远端或配置 pushRemote"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "local_dot_push_remote",
                    "configSource": source_label,
                })));
            }
            return Ok(remote);
        }
    }

    if inputs.configured_remotes.iter().any(|r| r == "origin") {
        return Ok("origin".to_string());
    }
    match inputs.configured_remotes.len() {
        0 => Err(AppError::invalid_input(
            "当前仓库未配置任何 Git 远端，请先添加远端或显式指定 remoteName",
        )),
        1 => Ok(inputs.configured_remotes[0].clone()),
        _ => {
            let mut sorted = inputs.configured_remotes.clone();
            sorted.sort();
            Err(AppError::invalid_input(format!(
                "当前仓库存在多个远端（{}），且未配置 branch.<name>.pushRemote、remote.pushDefault、branch.<name>.remote 或 origin；请显式选择推送目标远端",
                sorted.join(", ")
            )))
        }
    }
}

/// 异步解析 Push / Publish 默认目标远端（C-R1-P0-03 / R1-P1-05）
pub(super) async fn resolve_push_remote_for_sync(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    let branch_push_remote = match branch_name {
        Some(branch) => {
            read_git_config_value_for_sync(
                runner,
                ctx,
                &format!("branch.{branch}.pushRemote"),
                extra_envs,
            )
            .await?
        }
        None => None,
    };
    let remote_push_default =
        read_git_config_value_for_sync(runner, ctx, "remote.pushDefault", extra_envs).await?;
    let branch_remote = match branch_name {
        Some(branch) => {
            read_git_config_value_for_sync(
                runner,
                ctx,
                &format!("branch.{branch}.remote"),
                extra_envs,
            )
            .await?
        }
        None => None,
    };
    let configured_remotes = list_configured_remotes_for_sync(runner, ctx, extra_envs).await?;

    select_push_remote(&PushRemoteResolutionInputs {
        branch_push_remote,
        remote_push_default,
        branch_remote,
        configured_remotes,
    })
}

/// 异步解析 Pull 默认来源远端（优先 `branch.<name>.remote` → `origin` → 唯一远端，命中本地 `.` 或多远端有歧义时报错要求显式选择）
pub(super) async fn resolve_pull_remote_for_sync(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    branch_name: Option<&str>,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    if let Some(branch) = branch_name {
        if let Some(configured) = read_git_config_value_for_sync(
            runner,
            ctx,
            &format!("branch.{branch}.remote"),
            extra_envs,
        )
        .await?
        {
            if configured == "." {
                return Err(AppError::invalid_input(
                    "当前分支的上游远端配置为本地仓库 '.'（跟踪本地分支），拒绝静默降级拉取 origin；请显式指定拉取远端",
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "local_dot_pull_remote",
                    "configSource": "branch.<name>.remote",
                })));
            }
            return Ok(configured);
        }
    }

    let remotes = list_configured_remotes_for_sync(runner, ctx, extra_envs).await?;
    if remotes.iter().any(|r| r == "origin") {
        return Ok("origin".to_string());
    }
    match remotes.len() {
        0 => Err(AppError::invalid_input(
            "当前仓库未配置任何 Git 远端，请先添加远端或显式指定 remoteName",
        )),
        1 => Ok(remotes[0].clone()),
        _ => {
            let mut sorted = remotes;
            sorted.sort();
            Err(AppError::invalid_input(format!(
                "当前仓库存在多个远端（{}），且未配置 branch.<name>.remote 或 origin；请显式选择拉取远端",
                sorted.join(", ")
            )))
        }
    }
}

/// 校验同步远端名合法性（非空、无空白/控制字符、不以 `-` 开头）
pub(super) fn validate_sync_remote_name_final(remote: &str) -> Result<String, AppError> {
    let trimmed = remote.trim();
    if trimmed.is_empty()
        || remote
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || trimmed.starts_with('-')
    {
        return Err(AppError::invalid_input(format!(
            "非法的同步远端名称：'{remote}'"
        )));
    }
    Ok(trimmed.to_string())
}
