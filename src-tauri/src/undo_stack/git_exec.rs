//! 撤销栈本地离线 Git 执行原语、严格引用/工作树占用探测、完整分支配置与 Stash 枚举（P0-04 / P0-07 / P1-05 / P1-06 / P1-11 / P1-12）
//!
//! 关键安全保证：
//! - 本地撤销所有写命令强制禁用外部 Hook（`core.hooksPath=<空目录>`）、禁用交互认证、禁用 `submodule.recurse`、
//!   禁用全部传输协议与 `GIT_NO_LAZY_FETCH=1`，并对 partial clone / promisor 仓库在 Git 2.40–2.44 下执行离线保护（P1-12）；
//! - 严格引用探测复用 `branch_ref_check` 的精确判空逻辑，绝不把 IO/超时/损坏输出吞成 `Missing` / `Unborn`（P0-07）；
//! - 完整读取与恢复 `branch.<name>.*` 本地配置节（含多值键与任意子键，P1-05）；
//! - 有界 stdout 枚举保护，防止超大输出引发内存失控（P1-11）。

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::env_fix::{BoundedStdoutCommandOutput, CancellationToken, EnvFixState, ProcessRunner};
use crate::git::cli_writer::{
    build_readonly_aux_git_command_for_paths, build_write_git_command_with_auth_and_envs,
    collect_active_git_operation_markers, git_version_supports_reliable_no_lazy_fetch,
    is_show_ref_verify_confirmed_absent, parse_git_version_major_minor,
    parse_show_ref_verify_output, path_for_git_env, worktree_git_dir_occupies_branch,
};
use crate::git::state;
use crate::ipc::{AppError, RepoOperationKind};
use crate::platform::{self, AuthMode};
use crate::repo_manager::WriteContext;

use super::filter_guard::{build_filter_disable_config_args, detect_configured_filters_readonly};
use super::fs_safe::sha256_bytes_hex;
use super::types::{
    CapturedBranchConfigEntry, CapturedHeadState, CapturedStashEntry, ExactRefState,
};

/// 只读探针单命令超时上限（15 秒）
pub(crate) const UNDO_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// 撤销写命令单步超时上限（30 秒）
pub(crate) const UNDO_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// HEAD 移动后补偿回滚单步超时上限（10 秒，使用全新未取消上下文，R2-04）
pub(crate) const UNDO_ROLLBACK_TIMEOUT: Duration = Duration::from_secs(10);

/// 通用列表类只读命令默认 stdout 上限（32 MiB）
pub(crate) const DEFAULT_LIST_STDOUT_LIMIT_BYTES: usize = 32 * 1024 * 1024;

/// 仅测试用：覆盖局部克隆旧版 Git 探测版本（用于确定性回归 P1-12 Git 2.40–2.44 离线拒绝路径）
#[cfg(test)]
static SIMULATED_UNDO_GIT_VERSION_FOR_TEST: std::sync::Mutex<Option<Option<(u32, u32)>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_simulated_undo_git_version_for_test(ver: Option<Option<(u32, u32)>>) {
    let mut g = SIMULATED_UNDO_GIT_VERSION_FOR_TEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *g = ver;
}

/// 只读探测所需的仓库规范路径、环境参数与真实操作追踪 ID（P2-02）
#[derive(Debug, Clone)]
pub(crate) struct UndoProbeContext {
    pub(crate) worktree_root: PathBuf,
    pub(crate) git_dir: PathBuf,
    pub(crate) common_dir: PathBuf,
    pub(crate) env_state: EnvFixState,
    pub(crate) extra_envs: Vec<(OsString, OsString)>,
    pub(crate) operation_id: Option<String>,
}

/// 构造严格本地离线、禁外部 Hook、禁协议传输、禁外部过滤器与禁懒取的撤销写命令（P1-12 / R2-15）
pub(crate) fn build_local_undo_write_git_command_with_filters(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    filter_disable_args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    override_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    let empty_hooks_dir = platform::ensure_verified_empty_hooks_dir().map_err(|err| {
        AppError::io_error(format!(
            "创建或核验撤销命令禁用外部 Hook 的隔离空目录失败: {err}"
        ))
    })?;
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));

    let mut full_args = Vec::with_capacity(args.len() + filter_disable_args.len() + 30);
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("color.ui=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.quotePath=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.fsmonitor=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.splitIndex=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("submodule.recurse=false"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.askPass="));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("credential.helper="));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("core.sshCommand=ssh -o BatchMode=yes"));
    // 彻底封锁所有传输协议，保证本地撤销绝不触发隐式远端访问或 promisor 拉取（P1-12）
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("protocol.allow=never"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("protocol.file.allow=never"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("protocol.http.allow=never"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("protocol.https.allow=never"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("protocol.ssh.allow=never"));
    full_args.push(OsString::from("-c"));
    full_args.push(OsString::from("protocol.git.allow=never"));
    full_args.push(OsString::from("-c"));
    full_args.push(hooks_kv);
    // R2-15：显式禁用仓库中全部已配置的外部 smudge / filter.process / clean 过滤器（防止 Git LFS 等隐式联网）
    full_args.extend(filter_disable_args.iter().cloned());
    full_args.extend(args.iter().cloned());

    let mut cmd = build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &full_args,
        true,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    )?;
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.env("GCM_INTERACTIVE", "never");
    cmd.env("GIT_ASKPASS", "");
    cmd.env("SSH_ASKPASS", "");
    cmd.env("SSH_ASKPASS_REQUIRE", "never");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("LANGUAGE", "C");
    for (k, v) in override_envs {
        cmd.env(k, v);
    }
    Ok(cmd)
}

/// 构造不带额外过滤器列表的本地离线撤销写命令（用于不触发工作区过滤器的引用/索引操作）
pub(crate) fn build_local_undo_write_git_command(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    override_envs: &[(OsString, OsString)],
) -> Result<std::process::Command, AppError> {
    build_local_undo_write_git_command_with_filters(
        runner,
        ctx,
        args,
        &[],
        extra_envs,
        override_envs,
    )
}

/// 执行带可选附加环境变量与显式禁用外部过滤器的本地离线撤销写命令（P1-12 / R2-15）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_local_undo_write_git_with_filters_and_env(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    filter_disable_args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    override_envs: &[(OsString, OsString)],
    label: &str,
) -> Result<(), AppError> {
    let cmd = build_local_undo_write_git_command_with_filters(
        runner,
        ctx,
        args,
        filter_disable_args,
        extra_envs,
        override_envs,
    )?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(UNDO_WRITE_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("{label}已取消"),
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            format!("{label}失败"),
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}

/// 执行带可选附加环境变量的本地离线撤销写命令（P1-12）
pub(crate) async fn run_local_undo_write_git_with_extra_env(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    override_envs: &[(OsString, OsString)],
    label: &str,
) -> Result<(), AppError> {
    run_local_undo_write_git_with_filters_and_env(
        runner,
        ctx,
        args,
        &[],
        extra_envs,
        override_envs,
        label,
    )
    .await
}

/// 执行不带额外 env 覆盖的本地离线撤销写命令
pub(crate) async fn run_local_undo_write_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    label: &str,
) -> Result<(), AppError> {
    run_local_undo_write_git_with_extra_env(runner, ctx, args, extra_envs, &[], label).await
}

/// 使用全新未取消、有限时的独立上下文执行补偿回滚 Git 命令，绝不因原操作已取消而放弃回滚，也不吞掉回滚错误（R2-04）
pub(crate) async fn run_local_undo_rollback_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    label: &str,
) -> Result<(), AppError> {
    let cmd = build_local_undo_write_git_command(runner, ctx, args, extra_envs, &[])?;
    let out = runner
        .run_command(cmd, None, Some(UNDO_ROLLBACK_TIMEOUT))
        .await?;
    if !out.success {
        return Err(AppError::git_error(
            format!("{label}失败"),
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}

/// 执行只读辅助 Git 命令（不加可选锁、禁外部 Hook、禁懒取、C locale，支持取消）
pub(crate) async fn run_readonly_git(
    pctx: &UndoProbeContext,
    args: &[OsString],
    cancel: Option<&CancellationToken>,
) -> Result<crate::env_fix::CommandOutput, AppError> {
    let runner =
        ProcessRunner::new(pctx.env_state.clone()).with_extra_envs(pctx.extra_envs.clone());
    let mut guarded_args = Vec::with_capacity(args.len() + 2);
    guarded_args.push(OsString::from("-c"));
    guarded_args.push(OsString::from("protocol.allow=never"));
    guarded_args.extend(args.iter().cloned());
    let mut cmd = build_readonly_aux_git_command_for_paths(
        &runner,
        &pctx.worktree_root,
        &pctx.git_dir,
        &pctx.common_dir,
        &guarded_args,
        &pctx.extra_envs,
    )?;
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("LANGUAGE", "C");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    let out = runner
        .run_command(cmd, cancel, Some(UNDO_PROBE_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            pctx.operation_id.clone(),
            "只读撤销状态探测已取消",
            None,
            None,
        ));
    }
    Ok(out)
}

/// 执行严格有界 stdout 预算的只读辅助 Git 命令（防止大仓清单撑爆内存，P1-11）
pub(crate) async fn run_readonly_git_bounded(
    pctx: &UndoProbeContext,
    args: &[OsString],
    override_envs: &[(OsString, OsString)],
    max_stdout_bytes: usize,
    cancel: Option<&CancellationToken>,
) -> Result<BoundedStdoutCommandOutput, AppError> {
    let runner =
        ProcessRunner::new(pctx.env_state.clone()).with_extra_envs(pctx.extra_envs.clone());
    let mut guarded_args = Vec::with_capacity(args.len() + 2);
    guarded_args.push(OsString::from("-c"));
    guarded_args.push(OsString::from("protocol.allow=never"));
    guarded_args.extend(args.iter().cloned());
    let mut cmd = build_readonly_aux_git_command_for_paths(
        &runner,
        &pctx.worktree_root,
        &pctx.git_dir,
        &pctx.common_dir,
        &guarded_args,
        &pctx.extra_envs,
    )?;
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("LANGUAGE", "C");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    for (k, v) in override_envs {
        cmd.env(k, v);
    }
    let out = runner
        .run_command_with_stdout_limit(cmd, cancel, Some(UNDO_PROBE_TIMEOUT), max_stdout_bytes)
        .await?;
    if out.output.cancelled {
        return Err(AppError::cancelled(
            pctx.operation_id.clone(),
            "只读撤销状态探测已取消",
            None,
            None,
        ));
    }
    Ok(out)
}

/// 执行严格有界 stdout 且显式禁用全部已配置外部过滤器（`clean`/`smudge`/`process`）的只读 Git 命令（R3-11）
pub(crate) async fn run_readonly_git_bounded_no_filters(
    pctx: &UndoProbeContext,
    args: &[OsString],
    override_envs: &[(OsString, OsString)],
    max_stdout_bytes: usize,
    cancel: Option<&CancellationToken>,
) -> Result<BoundedStdoutCommandOutput, AppError> {
    let filters = detect_configured_filters_readonly(pctx, cancel).await?;
    let disable_args = build_filter_disable_config_args(&filters);
    let mut full_args = Vec::with_capacity(disable_args.len() + args.len());
    full_args.extend(disable_args);
    full_args.extend(args.iter().cloned());
    run_readonly_git_bounded(pctx, &full_args, override_envs, max_stdout_bytes, cancel).await
}

/// 纯只读离线判定当前仓库是否启用了部分克隆（partial clone / promisor），并在 Git 2.40–2.44 下离线保护（P1-12）
pub(crate) async fn ensure_offline_promisor_safe_for_undo(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    let is_promisor = is_partial_clone_or_promisor_repo_readonly(pctx, cancel).await?;
    if !is_promisor {
        return Ok(());
    }
    let git_ver = probe_git_version_readonly(pctx, cancel).await?;
    if !git_version_supports_reliable_no_lazy_fetch(git_ver) {
        let ver_label = git_ver
            .map(|(maj, min)| format!("{maj}.{min}"))
            .unwrap_or_else(|| "未知版本".to_string());
        return Err(AppError::invalid_input(format!(
            "当前仓库启用了部分克隆（promisor），且本机 Git 版本（{ver_label}）低于 2.45，无法在保证离线零远端拉取的前提下执行本地撤销恢复，已拒绝执行，请升级至 Git 2.45+"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_promisor_requires_git_2_45",
            "gitVersion": ver_label,
        })));
    }
    Ok(())
}

async fn probe_git_version_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<Option<(u32, u32)>, AppError> {
    #[cfg(test)]
    {
        let simulated = *SIMULATED_UNDO_GIT_VERSION_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ver) = simulated {
            return Ok(ver);
        }
    }
    let out = run_readonly_git(pctx, &[OsString::from("--version")], cancel).await?;
    if !out.success {
        return Ok(None);
    }
    Ok(parse_git_version_major_minor(&out.stdout_lossy()))
}

async fn is_partial_clone_or_promisor_repo_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    let pack_dir = pctx.common_dir.join("objects").join("pack");
    if let Ok(rd) = fs::read_dir(&pack_dir) {
        for entry in rd.flatten() {
            if entry
                .path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("promisor"))
            {
                return Ok(true);
            }
        }
    }
    let cfg_args = [
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &cfg_args, &[], 4 * 1024 * 1024, cancel).await?;
    if !bounded.output.success {
        return Ok(true);
    }
    for entry in bounded.output.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let (key_bytes, val_bytes) = match entry.iter().position(|&b| b == b'\n') {
            Some(pos) => (&entry[..pos], &entry[pos + 1..]),
            None => (entry, &b""[..]),
        };
        let key = String::from_utf8_lossy(key_bytes);
        let val = String::from_utf8_lossy(val_bytes).trim().to_string();
        if key.eq_ignore_ascii_case("extensions.partialclone") && !val.is_empty() {
            return Ok(true);
        }
        if let Some(rest) = key.strip_prefix("remote.") {
            if let Some((_name, var)) = rest.rsplit_once('.') {
                if var.eq_ignore_ascii_case("promisor") {
                    let is_false = matches!(
                        val.to_ascii_lowercase().as_str(),
                        "" | "false" | "no" | "off" | "0"
                    );
                    if !is_false {
                        return Ok(true);
                    }
                } else if var.eq_ignore_ascii_case("partialclonefilter") && !val.is_empty() {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// 严格纯只读探测指定完整引用的精确三态（`Missing` / `Direct(oid)` / `Symbolic(target)`），
/// 不递归展开符号引用别名、仅剥离协议换行（保留合法尾部 Unicode 空白），绝不把超时/IO/损坏输出吞成 `Missing`（P0-04 / P0-07 / R2-19）
pub(crate) async fn read_exact_ref_state_readonly(
    pctx: &UndoProbeContext,
    full_ref: &str,
    cancel: Option<&CancellationToken>,
) -> Result<ExactRefState, AppError> {
    let sym_args = [
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("--no-recurse"),
        OsString::from("--"),
        OsString::from(full_ref),
    ];
    let sym_out = run_readonly_git(pctx, &sym_args, cancel).await?;
    if sym_out.success {
        let target = sym_out
            .stdout_lossy()
            .trim_end_matches(&['\r', '\n'][..])
            .to_string();
        if target.is_empty() {
            return Err(AppError::git_error(
                format!("探测引用 '{full_ref}' 符号目标返回空值"),
                sym_out.status_code,
                Some(sym_out.sanitized_stderr()),
                pctx.operation_id.clone(),
                None,
                None,
            ));
        }
        return Ok(ExactRefState::Symbolic(target));
    }
    if sym_out.status_code != Some(1) {
        return Err(AppError::git_error(
            format!("探测引用 '{full_ref}' 符号状态失败"),
            sym_out.status_code,
            Some(sym_out.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let show_args = [
        OsString::from("show-ref"),
        OsString::from("--verify"),
        OsString::from("--"),
        OsString::from(full_ref),
    ];
    let show_out = run_readonly_git(pctx, &show_args, cancel).await?;
    if !show_out.success {
        let stderr = show_out.stderr_lossy();
        if is_show_ref_verify_confirmed_absent(show_out.status_code, &stderr, full_ref) {
            return Ok(ExactRefState::Missing);
        }
        return Err(AppError::git_error(
            format!("探测引用 '{full_ref}' 指向失败（已按安全策略拒绝误判为不存在）"),
            show_out.status_code,
            Some(show_out.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let stdout = show_out.stdout_lossy();
    let oid = parse_show_ref_verify_output(&stdout, full_ref).map_err(|reason| {
        AppError::git_error(
            reason,
            show_out.status_code,
            Some(show_out.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        )
    })?;
    Ok(ExactRefState::Direct(oid))
}

/// 严格纯只读探测仓库当前 `HEAD` 状态（不递归展开别名、仅剥离协议换行、拒绝嵌套符号分支引用，绝不把探测失败误判为 `Unborn`，P0-07 / R2-19）
pub(crate) async fn read_head_state_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<CapturedHeadState, AppError> {
    let sym_args = [
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("--no-recurse"),
        OsString::from("HEAD"),
    ];
    let sym_out = run_readonly_git(pctx, &sym_args, cancel).await?;
    if sym_out.success {
        let branch_ref = sym_out
            .stdout_lossy()
            .trim_end_matches(&['\r', '\n'][..])
            .to_string();
        if branch_ref.is_empty() {
            return Err(AppError::git_error(
                "探测 HEAD 符号引用返回空值",
                sym_out.status_code,
                Some(sym_out.sanitized_stderr()),
                pctx.operation_id.clone(),
                None,
                None,
            ));
        }
        return match read_exact_ref_state_readonly(pctx, &branch_ref, cancel).await? {
            ExactRefState::Direct(oid) => {
                let short_name = branch_ref
                    .strip_prefix("refs/heads/")
                    .unwrap_or(&branch_ref)
                    .to_string();
                Ok(CapturedHeadState::Branch {
                    branch_ref,
                    short_name,
                    oid,
                })
            }
            ExactRefState::Missing => Ok(CapturedHeadState::Unborn { branch_ref }),
            ExactRefState::Symbolic(target) => {
                // R2-19：HEAD 指向的分支自身又为符号引用别名时，绝不静默折叠展开，直接拒绝以免恢复到错误引用
                Err(AppError::invalid_input(format!(
                    "HEAD 指向嵌套符号引用别名 '{branch_ref}' -> '{target}'，暂不支持撤销此类嵌套符号引用以避免误改目标分支"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "undo_unsupported_nested_symbolic_head",
                    "branchRef": branch_ref,
                    "symbolicTarget": target,
                })))
            }
        };
    }

    if sym_out.status_code != Some(1) {
        return Err(AppError::git_error(
            "探测 HEAD 符号引用失败",
            sym_out.status_code,
            Some(sym_out.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let rev_args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from("HEAD^{commit}"),
    ];
    let rev_out = run_readonly_git(pctx, &rev_args, cancel).await?;
    if rev_out.success {
        let oid = rev_out.stdout_lossy().trim().to_ascii_lowercase();
        if is_valid_hex_oid(&oid) {
            return Ok(CapturedHeadState::Detached { oid });
        }
    }
    Err(AppError::git_error(
        "无法解析当前分离头 HEAD 指向的提交 OID",
        rev_out.status_code,
        Some(rev_out.sanitized_stderr()),
        pctx.operation_id.clone(),
        None,
        None,
    ))
}

/// 检查指定本地分支是否正被**其他工作树**（非当前 `pctx.git_dir`）检出或占用（含 Rebase / Bisect 态，P0-04）
pub(crate) async fn find_other_worktree_using_branch_readonly(
    pctx: &UndoProbeContext,
    full_ref: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<String>, AppError> {
    let short_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
    let args = [
        OsString::from("worktree"),
        OsString::from("list"),
        OsString::from("--porcelain"),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], DEFAULT_LIST_STDOUT_LIMIT_BYTES, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "关联工作树清单输出超过内存预算上限，已拒绝枚举",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    let out = bounded.output;
    if !out.success {
        return Err(AppError::git_error(
            "枚举关联工作树以校验分支占用状态失败",
            out.status_code,
            Some(out.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let cur_git_dir = fs::canonicalize(&pctx.git_dir).unwrap_or_else(|_| pctx.git_dir.clone());
    let cur_wt_root =
        fs::canonicalize(&pctx.worktree_root).unwrap_or_else(|_| pctx.worktree_root.clone());

    // 先从 `worktree list --porcelain` 中查找直接检出目标分支的其他工作树（保留分支名尾部非换行空白，R2-19）
    let mut all_worktrees: Vec<String> = Vec::new();
    let mut cur_entry_wt: Option<String> = None;
    let mut cur_entry_branch: Option<String> = None;
    for raw_line in out.stdout_lossy().lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(wt) = cur_entry_wt.take() {
                if cur_entry_branch.as_deref() == Some(full_ref) {
                    let wt_canon = fs::canonicalize(&wt).unwrap_or_else(|_| PathBuf::from(&wt));
                    if wt_canon != cur_wt_root {
                        return Ok(Some(wt));
                    }
                }
                all_worktrees.push(wt);
            }
            cur_entry_branch = None;
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            cur_entry_wt = Some(p.to_string());
        } else if let Some(b) = line.strip_prefix("branch ") {
            cur_entry_branch = Some(b.to_string());
        }
    }
    if let Some(wt) = cur_entry_wt.take() {
        if cur_entry_branch.as_deref() == Some(full_ref) {
            let wt_canon = fs::canonicalize(&wt).unwrap_or_else(|_| PathBuf::from(&wt));
            if wt_canon != cur_wt_root {
                return Ok(Some(wt));
            }
        }
        all_worktrees.push(wt);
    }

    // 再扫描主仓 common_dir 与所有其他工作树的 Rebase / Bisect 占用状态
    let common_dir = pctx.common_dir.clone();
    let full_ref_owned = full_ref.to_string();
    let short_owned = short_name.to_string();
    tokio::task::spawn_blocking(move || -> Result<Option<String>, AppError> {
        let common_canon = fs::canonicalize(&common_dir).unwrap_or_else(|_| common_dir.clone());
        if common_canon != cur_git_dir
            && worktree_git_dir_occupies_branch(&common_dir, &full_ref_owned, &short_owned)
                .map_err(AppError::io_error)?
        {
            return Ok(Some(common_dir.to_string_lossy().into_owned()));
        }
        for wt_str in all_worktrees {
            let wt_path = PathBuf::from(&wt_str);
            let wt_canon = fs::canonicalize(&wt_path).unwrap_or_else(|_| wt_path.clone());
            if wt_canon == cur_wt_root {
                continue;
            }
            let resolved = state::resolve_git_paths(&wt_path)?;
            let gd_canon =
                fs::canonicalize(&resolved.git_dir).unwrap_or_else(|_| resolved.git_dir.clone());
            if gd_canon == cur_git_dir {
                continue;
            }
            if worktree_git_dir_occupies_branch(&resolved.git_dir, &full_ref_owned, &short_owned)
                .map_err(AppError::io_error)?
            {
                return Ok(Some(wt_str));
            }
        }
        Ok(None)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("检查关联工作树分支占用任务失败: {err}")))?
}

/// 纯只读验证指定提交 OID 是否仍存在于本地对象库中（先保证 partial clone 离线边界）
pub(crate) async fn verify_commit_object_exists_readonly(
    pctx: &UndoProbeContext,
    oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    ensure_offline_promisor_safe_for_undo(pctx, cancel).await?;
    let args = [
        OsString::from("cat-file"),
        OsString::from("-e"),
        OsString::from(format!("{oid}^{{commit}}")),
    ];
    let out = run_readonly_git(pctx, &args, cancel).await?;
    Ok(out.success)
}

/// 纯只读读取指定提交的父提交列表（仅输出 `%P` 且有界 stdout，避免读取超大提交说明，P0-08 / P1-04 / R2-14）
pub(crate) async fn read_commit_parents_readonly(
    pctx: &UndoProbeContext,
    commit_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    ensure_offline_promisor_safe_for_undo(pctx, cancel).await?;
    let args = [
        OsString::from("log"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--no-show-signature"),
        OsString::from("--format=tformat:%P"),
        OsString::from(commit_oid),
        OsString::from("--"),
    ];
    let bounded = run_readonly_git_bounded(pctx, &args, &[], 1024 * 1024, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "读取提交父提交清单超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            format!("读取提交 {commit_oid} 父提交链路失败"),
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let mut parents = Vec::new();
    for tok in bounded.output.stdout_lossy().split_ascii_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if is_valid_hex_oid(&lower) {
            parents.push(lower);
        }
    }
    Ok(parents)
}

/// 纯只读检查 `ancestor_oid` 是否为 `descendant_oid` 的祖先提交（用于验证快进合并归属，R2-10）
pub(crate) async fn is_commit_ancestor_readonly(
    pctx: &UndoProbeContext,
    ancestor_oid: &str,
    descendant_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    ensure_offline_promisor_safe_for_undo(pctx, cancel).await?;
    let args = [
        OsString::from("merge-base"),
        OsString::from("--is-ancestor"),
        OsString::from(ancestor_oid),
        OsString::from(descendant_oid),
    ];
    let out = run_readonly_git(pctx, &args, cancel).await?;
    if out.success {
        return Ok(true);
    }
    if out.status_code == Some(1) {
        return Ok(false);
    }
    Err(AppError::git_error(
        "核验提交祖先关系失败",
        out.status_code,
        Some(out.sanitized_stderr()),
        pctx.operation_id.clone(),
        None,
        None,
    ))
}

/// 纯只读有界读取指定提交树的全部条目 `(raw_path, mode, blob_oid)`（用于 Commit/Amend 预期写后暂存区构造与归属核验，R2-09 / R2-10）
pub(crate) async fn read_commit_tree_entries_readonly(
    pctx: &UndoProbeContext,
    commit_oid: &str,
    max_stdout_bytes: usize,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<(Vec<u8>, u32, String)>, AppError> {
    ensure_offline_promisor_safe_for_undo(pctx, cancel).await?;
    let args = [
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("--full-tree"),
        OsString::from("-z"),
        OsString::from(commit_oid),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], max_stdout_bytes, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(format!(
            "提交树清单输出超过内存预算上限（{max_stdout_bytes} 字节），已拒绝采集"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
            "maxStdoutBytes": max_stdout_bytes,
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            format!("读取提交 {commit_oid} 树条目失败"),
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let mut entries = Vec::new();
    for rec in bounded.output.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let header = String::from_utf8_lossy(&rec[..tab_pos]);
        let path_bytes = rec[tab_pos + 1..].to_vec();
        let mut parts = header.split_ascii_whitespace();
        let Some(mode_str) = parts.next() else {
            continue;
        };
        let Some(_obj_type) = parts.next() else {
            continue;
        };
        let Some(oid_str) = parts.next() else {
            continue;
        };
        let Ok(mode) = u32::from_str_radix(mode_str, 8) else {
            continue;
        };
        let oid = oid_str.to_ascii_lowercase();
        if !is_valid_hex_oid(&oid) {
            continue;
        }
        entries.push((path_bytes, mode, oid));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

/// 纯只读列出当前工作区相对 Index 存在未暂存修改或删除的全部已跟踪路径字节（有界 stdout，禁用外部 clean/process 过滤器，R3-11）
pub(crate) async fn list_dirty_tracked_worktree_paths_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let args = [
        OsString::from("diff-files"),
        OsString::from("--name-only"),
        OsString::from("-z"),
    ];
    let bounded = run_readonly_git_bounded_no_filters(
        pctx,
        &args,
        &[],
        DEFAULT_LIST_STDOUT_LIMIT_BYTES,
        cancel,
    )
    .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "工作区已跟踪修改路径清单超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "扫描工作区已跟踪文件修改清单失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let mut paths: Vec<Vec<u8>> = bounded
        .output
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_vec())
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// 纯只读列出当前 Index 相对指定提交存在暂存差异的全部路径字节（用于 Merge 写前本地改动保护，P0-02）
pub(crate) async fn list_staged_diff_paths_readonly(
    pctx: &UndoProbeContext,
    base_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<Vec<u8>>, AppError> {
    let args = [
        OsString::from("diff-index"),
        OsString::from("--cached"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(base_oid),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], DEFAULT_LIST_STDOUT_LIMIT_BYTES, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "暂存区相对基线差异路径清单超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "扫描暂存区差异路径清单失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let mut paths: Vec<Vec<u8>> = bounded
        .output
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_vec())
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// 纯只读列出两个提交树之间所有变更路径及各路径在旧树、新树中是否存在（`(raw_path, existed_in_old, exists_in_new)`，有界 stdout，R3-05）
pub(crate) async fn list_tree_diff_paths_readonly(
    pctx: &UndoProbeContext,
    old_oid: &str,
    new_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<(Vec<u8>, bool, bool)>, AppError> {
    ensure_offline_promisor_safe_for_undo(pctx, cancel).await?;
    let args = [
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("--no-commit-id"),
        OsString::from("--name-status"),
        OsString::from("--no-renames"),
        OsString::from("-z"),
        OsString::from(old_oid),
        OsString::from(new_oid),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], DEFAULT_LIST_STDOUT_LIMIT_BYTES, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "提交树差异路径清单超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "计算前后提交树差异路径清单失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let parts: Vec<&[u8]> = bounded
        .output
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .collect();
    let mut result = Vec::new();
    let mut idx = 0usize;
    while idx + 1 < parts.len() {
        let status = String::from_utf8_lossy(parts[idx]);
        let path_bytes = parts[idx + 1].to_vec();
        let existed_in_old = !status.starts_with('A');
        let exists_in_new = !status.starts_with('D');
        result.push((path_bytes, existed_in_old, exists_in_new));
        idx += 2;
    }
    Ok(result)
}

/// 纯只读列出指定提交树中的所有文件路径字节（用于 Unborn 分支 Checkout 撤销追踪新增路径，P1-13）
pub(crate) async fn list_commit_tree_paths_readonly(
    pctx: &UndoProbeContext,
    commit_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<Vec<u8>>, AppError> {
    ensure_offline_promisor_safe_for_undo(pctx, cancel).await?;
    let args = [
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from(commit_oid),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], DEFAULT_LIST_STDOUT_LIMIT_BYTES, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "提交树路径清单超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "列出目标提交树文件清单失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let mut paths: Vec<Vec<u8>> = bounded
        .output
        .stdout
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_vec())
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// 纯只读读取当前仓库 `refs/stash` reflog 全部条目（顶部起有序，含 OID 与原始 reflog 消息，P1-06）
pub(crate) async fn read_stash_entries_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<CapturedStashEntry>, AppError> {
    match read_exact_ref_state_readonly(pctx, "refs/stash", cancel).await? {
        ExactRefState::Missing => return Ok(Vec::new()),
        ExactRefState::Direct(_) | ExactRefState::Symbolic(_) => {}
    }

    let log_args = [
        OsString::from("log"),
        OsString::from("-g"),
        OsString::from("--no-show-signature"),
        OsString::from("--format=tformat:%H%x00%gs%x00%s%x00"),
        OsString::from("refs/stash"),
        OsString::from("--"),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &log_args, &[], DEFAULT_LIST_STDOUT_LIMIT_BYTES, cancel)
            .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "Stash 列表输出超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "只读枚举 Stash 列表与消息失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let mut parts: Vec<&[u8]> = bounded.output.stdout.split(|&b| b == 0).collect();
    if parts
        .last()
        .is_some_and(|tail| tail.iter().all(u8::is_ascii_whitespace))
    {
        parts.pop();
    }
    let mut entries = Vec::new();
    let (triples, _rem) = parts.as_chunks::<3>();
    for chunk in triples {
        let oid = String::from_utf8_lossy(chunk[0]).trim().to_ascii_lowercase();
        let reflog_msg = String::from_utf8_lossy(chunk[1]).trim().to_string();
        let subject_msg = String::from_utf8_lossy(chunk[2]).trim().to_string();
        if !is_valid_hex_oid(&oid) {
            continue;
        }
        let message = if !reflog_msg.is_empty() {
            reflog_msg
        } else if !subject_msg.is_empty() {
            subject_msg
        } else {
            format!("Restored stash {}", &oid[..oid.len().min(8)])
        };
        entries.push(CapturedStashEntry { oid, message });
    }
    Ok(entries)
}

/// 纯只读读取指定本地分支的完整 `--local` 配置节 `branch.<branch_name>.*`（保留顺序与所有多值键，P1-05）
pub(crate) async fn read_branch_local_config_section_readonly(
    pctx: &UndoProbeContext,
    branch_name: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<CapturedBranchConfigEntry>, AppError> {
    let args = [
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let bounded =
        run_readonly_git_bounded(pctx, &args, &[], 4 * 1024 * 1024, cancel).await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "本地分支配置清单超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            format!("读取分支「{branch_name}」的本地配置节失败"),
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }

    let prefix = format!("branch.{branch_name}.");
    let mut entries = Vec::new();
    for rec in bounded.output.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let (key_bytes, val_opt) = match rec.iter().position(|&b| b == b'\n') {
            Some(pos) => (
                &rec[..pos],
                Some(String::from_utf8_lossy(&rec[pos + 1..]).into_owned()),
            ),
            None => (rec, None),
        };
        let key_str = String::from_utf8_lossy(key_bytes);
        // Git `--list` 中 section（`branch`）和变量名均小写，subsection（`<branch_name>`）精确区分大小写
        if let Some(var_name) = key_str.strip_prefix(&prefix) {
            if !var_name.is_empty() && !var_name.contains('.') {
                entries.push(CapturedBranchConfigEntry {
                    key: key_str.into_owned(),
                    value: val_opt,
                });
            }
        }
    }
    Ok(entries)
}

/// 纯只读采集仓库当前工作区 `git status --porcelain=v2 -z` 的规范 SHA-256 指纹与变更路径列表（有界 stdout，禁用外部 clean/process 过滤器，R3-11）
pub(crate) async fn read_worktree_status_fingerprint_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<(String, Vec<String>), AppError> {
    let args = [
        OsString::from("status"),
        OsString::from("--porcelain=v2"),
        OsString::from("-z"),
    ];
    let bounded = run_readonly_git_bounded_no_filters(
        pctx,
        &args,
        &[],
        DEFAULT_LIST_STDOUT_LIMIT_BYTES,
        cancel,
    )
    .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "工作区状态输出超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "只读采集工作区状态指纹失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let sha = sha256_bytes_hex(&bounded.output.stdout);
    let mut changed_paths = Vec::new();
    let mut skip_next = false;
    for rec in bounded.output.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        if skip_next {
            skip_next = false;
            continue;
        }
        let line = String::from_utf8_lossy(rec);
        if let Some(rest) = line.strip_prefix("1 ") {
            if let Some(path) = rest.splitn(8, ' ').nth(7) {
                changed_paths.push(path.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("2 ") {
            if let Some(path) = rest.splitn(9, ' ').nth(8) {
                changed_paths.push(path.to_string());
            }
            skip_next = true;
        } else if let Some(rest) = line.strip_prefix("u ") {
            if let Some(path) = rest.splitn(10, ' ').nth(9) {
                changed_paths.push(path.to_string());
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            changed_paths.push(path.to_string());
        }
    }
    Ok((sha, changed_paths))
}

/// 纯只读离线探测仓库是否正处于进行中操作（含 `MERGE_HEAD` 等磁盘标记）及未合并冲突数（纯文件系统 + 只读 Index，绝不运行普通 `git status` 或触发外部 clean/process 过滤器，P1-04 / P2-02 / R3-11）
pub(crate) async fn probe_operation_state_readonly(
    pctx: &UndoProbeContext,
    cancel: Option<&CancellationToken>,
) -> Result<(RepoOperationKind, u32, Vec<&'static str>), AppError> {
    let git_dir = pctx.git_dir.clone();
    let (operation_kind, markers) = tokio::task::spawn_blocking(
        move || -> Result<(RepoOperationKind, Vec<&'static str>), AppError> {
            let (kind, _, _) = state::probe_operation_state_fs_readonly(&git_dir)?;
            let markers = collect_active_git_operation_markers(&git_dir);
            Ok((kind, markers))
        },
    )
    .await
    .map_err(|err| AppError::internal_error(format!("只读探测仓库操作标记任务失败: {err}")))??;

    // 仅读 `.git/index` 中的未合并（stage 1/2/3）条目计数，绝不读取工作区文件、绝不调用任何外部过滤器
    let unmerged_args = [
        OsString::from("ls-files"),
        OsString::from("--unmerged"),
        OsString::from("-z"),
    ];
    let bounded = run_readonly_git_bounded(
        pctx,
        &unmerged_args,
        &[],
        DEFAULT_LIST_STDOUT_LIMIT_BYTES,
        cancel,
    )
    .await?;
    if bounded.stdout_limit_reached {
        return Err(AppError::invalid_input(
            "未合并冲突清单输出超过内存预算上限，已拒绝采集",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "undo_capture_budget_exceeded",
        })));
    }
    if !bounded.output.success {
        return Err(AppError::git_error(
            "只读扫描暂存区未合并冲突路径失败",
            bounded.output.status_code,
            Some(bounded.output.sanitized_stderr()),
            pctx.operation_id.clone(),
            None,
            None,
        ));
    }
    let mut conflicted_paths: std::collections::BTreeSet<&[u8]> = std::collections::BTreeSet::new();
    for rec in bounded.output.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        if let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') {
            conflicted_paths.insert(&rec[tab_pos + 1..]);
        }
    }
    let conflict_count = u32::try_from(conflicted_paths.len()).unwrap_or(u32::MAX);
    Ok((operation_kind, conflict_count, markers))
}

/// 校验字符串是否为合法的 40 位 SHA-1 或 64 位 SHA-256 十六进制 OID
pub(crate) fn is_valid_hex_oid(raw: &str) -> bool {
    matches!(raw.len(), 40 | 64) && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 返回与给定 OID 长度匹配的 Git 全零空对象 OID（用于 `update-ref` 创建新引用的 CAS 预期旧值，P0-04）
pub(crate) fn zero_oid_for_len(oid_len: usize) -> &'static str {
    if oid_len == 64 {
        "0000000000000000000000000000000000000000000000000000000000000000"
    } else {
        "0000000000000000000000000000000000000000"
    }
}
