//! 仓库身份只读快照与 Git 配置范围/布尔值解析、错误分类。

use super::identity_core::IdentityGitTarget;
use super::identity_safety::{compute_identity_config_version_async, compute_shares_git_dir_async};
use super::sync_progress::is_non_interactive_blocked_auth_env_key;
use super::write_errors::{detect_external_lock_from_stderr, extract_quoted_lock_path};
use super::write_support::{is_protected_repo_identity_env_key, path_for_git_env};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CommandOutput, ProcessRunner};
use crate::ipc::{
    sanitize_diagnostic, AppError, GpgSignSetting, IdentityValueOrigin, RepoIdentityGitConfigKey,
    RepoIdentityGpgSignField, RepoIdentitySnapshot, RepoIdentityStringField,
};
use crate::platform;
use crate::platform::{AuthMode, PathResolutionMode};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 构造单仓身份读/写 Git 子进程命令：
/// - 严格采用独立 argv、后台非交互策略与跨平台隐藏控制台窗口标志；
/// - 完整透传 `extra_envs`（受控隔离环境变量），并锁定 `GIT_DIR` / `GIT_WORK_TREE` / `GIT_COMMON_DIR`；
/// - 只读模式强制附加 `--no-optional-locks` 与 `GIT_OPTIONAL_LOCKS=0`，绝不写入任何文件。
pub(super) fn build_identity_git_command(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    args: &[OsString],
    readonly: bool,
) -> std::process::Command {
    let mut full_args = Vec::with_capacity(args.len() + 3);
    if readonly {
        full_args.push(OsString::from("--no-optional-locks"));
    }
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("color.ui=false"));
    full_args.extend(args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(target.worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );

    for (k, v) in target.extra_envs {
        if !is_protected_repo_identity_env_key(k) && !is_non_interactive_blocked_auth_env_key(k) {
            cmd.env(k, v);
        }
    }

    cmd.env("GIT_DIR", path_for_git_env(target.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(target.worktree_root));
    cmd.env("GIT_COMMON_DIR", path_for_git_env(target.common_dir));
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if readonly {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    cmd
}

/// 解析 `git config --null --get-all <key>` 的 NUL 结尾输出为有序值列表（保留空值与原始字符）
pub(super) fn parse_git_config_null_values(stdout: &[u8]) -> Vec<String> {
    if stdout.is_empty() {
        return Vec::new();
    }
    let trimmed = stdout.strip_suffix(b"\0").unwrap_or(stdout);
    trimmed
        .split(|&b| b == 0)
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect()
}

/// 将 Git `--show-scope` 作用域标签映射为契约枚举 `IdentityValueOrigin`
pub(super) fn map_git_config_scope_to_origin(scope: &str) -> IdentityValueOrigin {
    match scope.trim().to_ascii_lowercase().as_str() {
        "local" | "worktree" => IdentityValueOrigin::Local,
        "global" => IdentityValueOrigin::Global,
        "system" => IdentityValueOrigin::System,
        "" => IdentityValueOrigin::Unset,
        _ => IdentityValueOrigin::Inherited,
    }
}

/// 从 `git config --show-scope --null --get-all <key>` 输出中解析末条生效记录的作用域：
/// 同时兼容 Git 2.26+ 标准 `scope\0value\0` 与 `scope\tvalue\0` 两种分隔形态，并与精确无损 `expected_last_value` 交叉核验
pub(super) fn parse_last_scope_from_show_scope_null(
    stdout: &[u8],
    expected_count: usize,
    expected_last_value: &str,
) -> Option<String> {
    if stdout.is_empty() || expected_count == 0 {
        return None;
    }
    let trimmed = stdout.strip_suffix(b"\0").unwrap_or(stdout);
    let tokens: Vec<String> = trimmed
        .split(|&b| b == 0)
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect();

    // 1. 标准 `--show-scope --null` 成对输出：`scope\0value\0`（共 2 * N 项）
    if tokens.len() == expected_count.saturating_mul(2) && tokens.len() >= 2 {
        let scope = &tokens[tokens.len() - 2];
        let value = &tokens[tokens.len() - 1];
        if value == expected_last_value {
            return Some(scope.clone());
        }
    }

    // 2. 兼容制表符分隔输出：`scope\tvalue\0`（共 N 项）
    if tokens.len() == expected_count {
        if let Some((scope, value)) = tokens[tokens.len() - 1].split_once('\t') {
            if value == expected_last_value {
                return Some(scope.to_string());
            }
        }
    }

    // 3. 兜底匹配偶数成对尾记录
    if tokens.len() >= 2
        && tokens.len().is_multiple_of(2)
        && tokens[tokens.len() - 1] == expected_last_value
    {
        return Some(tokens[tokens.len() - 2].clone());
    }

    None
}

/// 将 `git config --type=bool` 返回的规范布尔文本解析为 `bool`
fn parse_git_bool_value(raw: &str, key: &str) -> Result<bool, AppError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(AppError::git_error(
            format!("读取 Git 布尔配置 '{key}' 时收到非预期结果 '{other}'"),
            None,
            None,
            None,
            None,
            None,
        )),
    }
}

/// 执行只读 `git config ... --null --get-all -- <key>`，仅在退出码为 1 且 stderr 为空时视作键未设置
pub(super) async fn run_readonly_git_config_get_all(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    scope_and_type_args: &[&str],
    key: &str,
) -> Result<Vec<String>, AppError> {
    // 若显式查询 `--local` 且仓库本地 `common_dir/config` 文件不存在，直接返回空列表
    if scope_and_type_args.contains(&"--local") {
        let common_cfg = target.common_dir.join("config");
        if fs::symlink_metadata(&common_cfg).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
            return Ok(Vec::new());
        }
    }

    let mut args = Vec::with_capacity(scope_and_type_args.len() + 5);
    args.push(OsString::from("config"));
    for flag in scope_and_type_args {
        args.push(OsString::from(flag));
    }
    args.push(OsString::from("--null"));
    args.push(OsString::from("--get-all"));
    args.push(OsString::from("--"));
    args.push(OsString::from(key));

    let cmd = build_identity_git_command(runner, target, &args, true);
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("git config read cancelled for {key}"),
            None,
            None,
        ));
    }
    if output.timed_out {
        return Err(output.to_git_error(&format!("git config --get-all {key}"), None));
    }
    if !output.success {
        if output.status_code == Some(1) && output.stderr_lossy().trim().is_empty() {
            return Ok(Vec::new());
        }
        return Err(output.to_git_error(&format!("git config --get-all {key}"), None));
    }
    Ok(parse_git_config_null_values(&output.stdout))
}

/// 仅用于旧版 Git 不支持 `--show-scope` 时的回退分层探针（配置文件缺失视作该层未命中）
async fn probe_fallback_scope_last_value(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    scope_flag: &str,
    bool_typed: bool,
    key: &str,
) -> Option<String> {
    let mut args = vec![OsString::from("config"), OsString::from(scope_flag)];
    if bool_typed {
        args.push(OsString::from("--type=bool"));
    }
    args.push(OsString::from("--null"));
    args.push(OsString::from("--get-all"));
    args.push(OsString::from("--"));
    args.push(OsString::from(key));

    let cmd = build_identity_git_command(runner, target, &args, true);
    let output = runner
        .run_command(cmd, None, Some(AUX_GIT_TIMEOUT))
        .await
        .ok()?;
    if !output.success {
        return None;
    }
    parse_git_config_null_values(&output.stdout)
        .into_iter()
        .last()
}

/// 判定已生效 Git 配置键的真实来源（优先使用原生 `--show-scope --null` 并与无作用域值交叉校验，老版本自动回退分层探测）
async fn detect_git_config_origin(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    key: &str,
    bool_typed: bool,
    effective_count: usize,
    effective_last_value: &str,
    local_last_value: Option<&str>,
) -> Result<IdentityValueOrigin, AppError> {
    let mut args = vec![OsString::from("config"), OsString::from("--show-scope")];
    if bool_typed {
        args.push(OsString::from("--type=bool"));
    }
    args.push(OsString::from("--null"));
    args.push(OsString::from("--get-all"));
    args.push(OsString::from("--"));
    args.push(OsString::from(key));

    let cmd = build_identity_git_command(runner, target, &args, true);
    let output = runner.run_command(cmd, None, Some(AUX_GIT_TIMEOUT)).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("git config --show-scope cancelled for {key}"),
            None,
            None,
        ));
    }
    if output.timed_out {
        return Err(output.to_git_error(&format!("git config --show-scope {key}"), None));
    }

    if output.success {
        if let Some(scope) = parse_last_scope_from_show_scope_null(
            &output.stdout,
            effective_count,
            effective_last_value,
        ) {
            return Ok(map_git_config_scope_to_origin(&scope));
        }
    } else {
        let stderr_lower = output.stderr_lossy().to_ascii_lowercase();
        let unsupported_flag = stderr_lower.contains("unknown option")
            || stderr_lower.contains("unrecognized")
            || output.status_code == Some(129);
        if !unsupported_flag {
            if output.status_code == Some(1) && stderr_lower.trim().is_empty() {
                return Ok(IdentityValueOrigin::Unset);
            }
            return Err(output.to_git_error(&format!("git config --show-scope {key}"), None));
        }
    }

    // 兼容极老 Git 版本的分层回退判定：worktree -> local -> global -> system -> inherited
    let wt_enabled = probe_fallback_scope_last_value(
        runner,
        target,
        "--local",
        true,
        "extensions.worktreeConfig",
    )
    .await
    .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if wt_enabled
        && probe_fallback_scope_last_value(runner, target, "--worktree", bool_typed, key)
            .await
            .as_deref()
            == Some(effective_last_value)
    {
        return Ok(IdentityValueOrigin::Local);
    }
    if local_last_value == Some(effective_last_value) {
        return Ok(IdentityValueOrigin::Local);
    }
    if probe_fallback_scope_last_value(runner, target, "--global", bool_typed, key)
        .await
        .as_deref()
        == Some(effective_last_value)
    {
        return Ok(IdentityValueOrigin::Global);
    }
    if probe_fallback_scope_last_value(runner, target, "--system", bool_typed, key)
        .await
        .as_deref()
        == Some(effective_last_value)
    {
        return Ok(IdentityValueOrigin::System);
    }
    Ok(IdentityValueOrigin::Inherited)
}

/// 纯只读读取单个字符串身份字段（`user.name` 或 `user.email`）的 `--local` 值、生效值与来源
async fn read_identity_string_field(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
    key: RepoIdentityGitConfigKey,
) -> Result<RepoIdentityStringField, AppError> {
    let key_str = key.as_str();
    let local_value = run_readonly_git_config_get_all(runner, target, &["--local"], key_str)
        .await?
        .into_iter()
        .last();

    let mut effective_vals = run_readonly_git_config_get_all(runner, target, &[], key_str).await?;
    let effective_count = effective_vals.len();
    let Some(effective_value) = effective_vals.pop() else {
        return Ok(RepoIdentityStringField {
            local_value,
            effective_value: None,
            origin: IdentityValueOrigin::Unset,
        });
    };

    let origin = detect_git_config_origin(
        runner,
        target,
        key_str,
        false,
        effective_count,
        &effective_value,
        local_value.as_deref(),
    )
    .await?;

    Ok(RepoIdentityStringField {
        local_value,
        effective_value: Some(effective_value),
        origin,
    })
}

/// 纯只读读取 `commit.gpgSign` 三态本地覆盖、最终生效布尔值与来源（严格遵循 Git `--type=bool` 布尔语义）
async fn read_identity_gpg_sign_field(
    runner: &ProcessRunner,
    target: &IdentityGitTarget<'_>,
) -> Result<RepoIdentityGpgSignField, AppError> {
    let key_str = RepoIdentityGitConfigKey::CommitGpgSign.as_str();
    let local_raw =
        run_readonly_git_config_get_all(runner, target, &["--local", "--type=bool"], key_str)
            .await?
            .into_iter()
            .last();
    let local_setting = match local_raw.as_deref() {
        None => GpgSignSetting::Inherit,
        Some(raw) => {
            if parse_git_bool_value(raw, key_str)? {
                GpgSignSetting::Enabled
            } else {
                GpgSignSetting::Disabled
            }
        }
    };

    let mut effective_vals =
        run_readonly_git_config_get_all(runner, target, &["--type=bool"], key_str).await?;
    let effective_count = effective_vals.len();
    let Some(effective_raw) = effective_vals.pop() else {
        return Ok(RepoIdentityGpgSignField {
            local_setting,
            effective_enabled: None,
            origin: IdentityValueOrigin::Unset,
        });
    };

    let effective_enabled = parse_git_bool_value(&effective_raw, key_str)?;
    let origin = detect_git_config_origin(
        runner,
        target,
        key_str,
        true,
        effective_count,
        &effective_raw,
        local_raw.as_deref(),
    )
    .await?;

    Ok(RepoIdentityGpgSignField {
        local_setting,
        effective_enabled: Some(effective_enabled),
        origin,
    })
}

/// 读取自洽的单仓身份完整快照（前后比对 `configVersion` 防止读期间并发修改导致版本与字段错位；重试耗尽仍漂移时返回 `StaleState`，绝不放行错配快照）
pub(super) async fn read_repo_identity_snapshot(
    runner: &ProcessRunner,
    repo_id: &str,
    target: &IdentityGitTarget<'_>,
) -> Result<RepoIdentitySnapshot, AppError> {
    read_repo_identity_snapshot_core(runner, repo_id, target, None).await
}

pub(super) async fn read_repo_identity_snapshot_core(
    runner: &ProcessRunner,
    repo_id: &str,
    target: &IdentityGitTarget<'_>,
    mut after_read_name_hook: Option<&mut (dyn FnMut(u8) + Send)>,
) -> Result<RepoIdentitySnapshot, AppError> {
    // RES-R1-P1-11：读取身份配置前先零阻塞拒绝 FIFO/socket/设备等特殊配置文件，防止阻塞后续只读 git config
    let special_check_paths = [
        target.common_dir.join("config"),
        target.git_dir.join("config"),
        target.git_dir.join("config.worktree"),
    ];
    tokio::task::spawn_blocking(move || {
        for candidate in &special_check_paths {
            if let Err(msg) = platform::reject_special_non_regular_entry(candidate) {
                return Err(AppError::io_error(msg));
            }
        }
        Ok::<(), AppError>(())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining special config entry pre-check task: {err}"
        ))
    })??;

    const MAX_ATTEMPTS: u8 = 3;
    let mut last_before = String::new();
    let mut last_after = String::new();

    for attempt in 0..MAX_ATTEMPTS {
        let version_before =
            compute_identity_config_version_async(target.git_dir, target.common_dir).await?;
        let user_name =
            read_identity_string_field(runner, target, RepoIdentityGitConfigKey::UserName).await?;
        if let Some(hook) = after_read_name_hook.as_deref_mut() {
            hook(attempt);
        }
        let user_email =
            read_identity_string_field(runner, target, RepoIdentityGitConfigKey::UserEmail).await?;
        let gpg_sign = read_identity_gpg_sign_field(runner, target).await?;
        let version_after =
            compute_identity_config_version_async(target.git_dir, target.common_dir).await?;

        if version_before == version_after {
            let shares_git_dir =
                compute_shares_git_dir_async(target.git_dir, target.common_dir).await;
            return Ok(RepoIdentitySnapshot {
                repo_id: repo_id.to_string(),
                git_dir_path: target.git_dir.to_string_lossy().into_owned(),
                common_git_dir_path: target.common_dir.to_string_lossy().into_owned(),
                shares_git_dir,
                config_version: version_after,
                user_name,
                user_email,
                gpg_sign,
            });
        }
        last_before = version_before;
        last_after = version_after;
    }

    Err(AppError::stale_state(
        format!(
            "读取仓库 '{repo_id}' 身份配置期间本地配置持续发生并发变更，无法生成一致快照，请重试"
        ),
        None,
        None,
        None,
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "identity_snapshot_concurrent_drift",
        "repoId": repo_id,
        "versionBefore": last_before,
        "versionAfter": last_after,
        "attempts": MAX_ATTEMPTS,
    })))
}

/// 对单仓身份配置写入失败执行精准分类与凭据脱敏（专门识别 `.git/config.lock` 外部锁冲突，绝不删除锁文件）
pub(super) fn classify_identity_config_write_error(
    output: &CommandOutput,
    common_dir: &Path,
    operation_id: &str,
    key: RepoIdentityGitConfigKey,
) -> AppError {
    let key_str = key.as_str();
    if output.cancelled {
        return AppError::cancelled(
            Some(operation_id.to_string()),
            format!("git config --local {key_str} cancelled"),
            None,
            None,
        );
    }
    if !output.timed_out {
        let raw_stderr = output.stderr_lossy();
        let lower = raw_stderr.to_ascii_lowercase();
        let config_lock_path = common_dir.join("config.lock");
        let is_config_lock = lower.contains("could not lock config file")
            && (lower.contains("file exists")
                || lower.contains("already exists")
                || fs::symlink_metadata(&config_lock_path).is_ok());

        if is_config_lock {
            let lock_path = extract_quoted_lock_path(&raw_stderr)
                .unwrap_or_else(|| sanitize_diagnostic(&config_lock_path.to_string_lossy()));
            let detail = sanitize_diagnostic(raw_stderr.trim());
            let msg = if detail.is_empty() {
                format!("Unable to acquire .git/config.lock while updating {key_str}")
            } else {
                format!("Unable to acquire .git/config.lock while updating {key_str}: {detail}")
            };
            let mut err = AppError::external_lock(msg, Some(lock_path));
            err.operation_id = Some(operation_id.to_string());
            return err.sanitize();
        }

        if let Some(lock_path) = detect_external_lock_from_stderr(&raw_stderr, common_dir) {
            let detail = sanitize_diagnostic(raw_stderr.trim());
            let msg = if detail.is_empty() {
                format!("Unable to acquire Git lock while updating {key_str}")
            } else {
                format!("Unable to acquire Git lock while updating {key_str}: {detail}")
            };
            let mut err = AppError::external_lock(msg, lock_path);
            err.operation_id = Some(operation_id.to_string());
            return err.sanitize();
        }
    }

    output
        .to_git_error(
            &format!("git config --local {key_str}"),
            Some(operation_id.to_string()),
        )
        .sanitize()
}
