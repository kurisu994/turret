//! 安全 Force-Push 的唯一目标锁定、无损推送地址解析、全源有效配置快照与地址重写拦截（W3A-R2-P0-05）

use super::identity_core::sha256_bytes_32;
use super::sync_command::build_sync_git_command;
use super::write_errors::classify_git_write_error;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{sanitize_diagnostic, AppError, SyncAuthMode};
use crate::ipc_m12::{push_url_contains_embedded_credentials, redact_push_url_for_error};
use crate::repo_manager::WriteContext;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Git `url.<base>.insteadOf` / `url.<base>.pushInsteadOf` 重写规则条目
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UrlRewriteRule {
    pub(crate) base: String,
    pub(crate) prefix: String,
    pub(crate) is_push_only: bool,
}

/// 单个被监控遗留目录（`remotes/` 或 `branches/`）的确定性内容快照
#[derive(Debug, Clone, PartialEq, Eq)]
struct DirSnapshotEntry {
    dir_path: PathBuf,
    /// `None` 表示目录不存在；`Some(map)` 为相对文件路径 -> 文件内容 SHA-256
    files: Option<BTreeMap<String, [u8; 32]>>,
}

/// 强推前采集的全源有效配置锁定快照（覆盖 local / worktree / include / includeIf / global / system 与 legacy `remotes/`/`branches/`，W3A-R2-P0-05）
#[derive(Debug, Clone)]
pub(super) struct ForcePushConfigLockSnapshot {
    monitored_files: Vec<(PathBuf, Option<[u8; 32]>)>,
    monitored_dirs: Vec<DirSnapshotEntry>,
    pub(super) configured_remote_names: HashSet<String>,
    /// 当前有效配置中显式存在 `remote.<name>.pushurl` 的远端集合（用于兼容 Git < 2.46，仅在确有既有 pushurl 时才发送清空对，W3A-R4-P1-04）
    pub(super) remotes_with_pushurl: HashSet<String>,
    pub(super) url_rewrite_rules: Vec<UrlRewriteRule>,
}

/// 强推最终生效配置覆盖集合（保证只读探测 `remote get-url --push --all` 与最终 `git push` 100% 共享完全一致的配置参数与环境，W3A-R4-P0-05 / P1-04）
#[derive(Debug, Clone)]
pub(crate) struct ForcePushConfigOverrides {
    pub(crate) cli_config_args: Vec<OsString>,
    pub(crate) remove_git_config_parameters: bool,
    pub(crate) env_overrides: Vec<(OsString, OsString)>,
}

impl ForcePushConfigOverrides {
    /// 将环境变量级配置覆盖（用于含 `=` 远端名的 `GIT_CONFIG_COUNT`）应用到目标命令
    pub(super) fn apply_envs_to_command(&self, cmd: &mut std::process::Command) {
        if self.remove_git_config_parameters {
            cmd.env_remove("GIT_CONFIG_PARAMETERS");
        }
        for (k, v) in &self.env_overrides {
            cmd.env(k, v);
        }
    }
}

/// 唯一推送端点锁定策略（完整兼容 Git 2.40–2.45 与 Git 2.46+，W4A-R2-P1-03）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PushUrlLockStrategy {
    /// 远端未配置既有显式 `pushurl`（继承态）：注入单条 `remote.<name>.pushurl=<locked>`，在 Git 2.40+ 全版本唯一生效
    InjectExplicit,
    /// 远端存在既有显式 `pushurl` 且 Git >= 2.46：注入空值重置项 + 锁定项（依赖 Git 2.46+ 空 pushurl 重置语义）
    ClearAndInject,
    /// 远端存在唯一合法显式 `pushurl` 且 Git 2.40–2.45（不支持空 pushurl 重置语义）：
    /// 严禁追加空 `pushurl=` 或重复 `pushurl`，改由全源 `config_lock`（写前 + pre-spawn 零 await 复核）与同参 `get-url --push --all` 实证唯一性
    ReuseVerifiedExisting,
}

/// 按实测 Git 版本与远端是否已有显式 `pushurl` 选择跨版本兼容的单端点锁定策略（W4A-R2-P1-03）
pub(crate) fn select_push_url_lock_strategy(
    git_version: Option<(u32, u32)>,
    has_explicit_pushurl: bool,
) -> PushUrlLockStrategy {
    if !has_explicit_pushurl {
        PushUrlLockStrategy::InjectExplicit
    } else if git_version.is_some_and(|ver| ver >= (2, 46)) {
        PushUrlLockStrategy::ClearAndInject
    } else {
        PushUrlLockStrategy::ReuseVerifiedExisting
    }
}

/// 写锁内只读探测当前生效 Git 的 `(major, minor)` 版本（用于 Git 2.40–2.45 单显式 pushurl 兼容锁定策略，W4A-R2-P1-03）
pub(super) async fn probe_git_version_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<(u32, u32)>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--version"),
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
            "探测当前 Git 版本已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Ok(None);
    }
    Ok(super::sync_force_push_guard::parse_git_version_major_minor(
        &out.stdout_lossy(),
    ))
}

/// 构造安全强推最终配置覆盖（兼容旧签名，默认按 Git 2.46+ 清空语义调用）
pub(super) fn build_force_push_config_overrides(
    remote: &str,
    locked_push_url: &str,
    clear_existing_pushurl: bool,
) -> ForcePushConfigOverrides {
    let strategy = if clear_existing_pushurl {
        PushUrlLockStrategy::ClearAndInject
    } else {
        PushUrlLockStrategy::InjectExplicit
    };
    build_force_push_config_overrides_with_strategy(remote, locked_push_url, strategy)
}

/// 按显式策略构造推送唯一端点配置覆盖（支持 Git 2.40–2.45 `ReuseVerifiedExisting`，W4A-R2-P1-03）
pub(crate) fn build_force_push_config_overrides_with_strategy(
    remote: &str,
    locked_push_url: &str,
    strategy: PushUrlLockStrategy,
) -> ForcePushConfigOverrides {
    let mut cli_config_args = Vec::with_capacity(12);
    cli_config_args.push(OsString::from("-c"));
    cli_config_args.push(OsString::from("push.followTags=false"));
    cli_config_args.push(OsString::from("-c"));
    cli_config_args.push(OsString::from("push.recurseSubmodules=no"));
    cli_config_args.push(OsString::from("-c"));
    cli_config_args.push(OsString::from("submodule.recurse=false"));

    if !remote.contains('=') {
        cli_config_args.push(OsString::from("-c"));
        cli_config_args.push(OsString::from(format!("remote.{remote}.mirror=false")));
        match strategy {
            PushUrlLockStrategy::InjectExplicit => {
                cli_config_args.push(OsString::from("-c"));
                cli_config_args.push(OsString::from(format!(
                    "remote.{remote}.pushurl={locked_push_url}"
                )));
            }
            PushUrlLockStrategy::ClearAndInject => {
                cli_config_args.push(OsString::from("-c"));
                cli_config_args.push(OsString::from(format!("remote.{remote}.pushurl=")));
                cli_config_args.push(OsString::from("-c"));
                cli_config_args.push(OsString::from(format!(
                    "remote.{remote}.pushurl={locked_push_url}"
                )));
            }
            PushUrlLockStrategy::ReuseVerifiedExisting => {
                // Git 2.40–2.45 兼容路径：远端已校验为唯一显式 pushurl，绝不注入空值重置或重复 pushurl，
                // 保持由 `config_lock` 与同参 `verify_effective_locked_push_url_with_overrides` 保证唯一性
            }
        }
        ForcePushConfigOverrides {
            cli_config_args,
            remove_git_config_parameters: false,
            env_overrides: Vec::new(),
        }
    } else {
        let mut pairs: Vec<(String, String)> = vec![(
            format!("remote.{remote}.mirror"),
            "false".to_string(),
        )];
        match strategy {
            PushUrlLockStrategy::InjectExplicit => {
                pairs.push((
                    format!("remote.{remote}.pushurl"),
                    locked_push_url.to_string(),
                ));
            }
            PushUrlLockStrategy::ClearAndInject => {
                pairs.push((format!("remote.{remote}.pushurl"), String::new()));
                pairs.push((
                    format!("remote.{remote}.pushurl"),
                    locked_push_url.to_string(),
                ));
            }
            PushUrlLockStrategy::ReuseVerifiedExisting => {}
        }
        let mut env_overrides = Vec::with_capacity(1 + pairs.len() * 2);
        env_overrides.push((
            OsString::from("GIT_CONFIG_COUNT"),
            OsString::from(pairs.len().to_string()),
        ));
        for (idx, (k, v)) in pairs.into_iter().enumerate() {
            env_overrides.push((
                OsString::from(format!("GIT_CONFIG_KEY_{idx}")),
                OsString::from(k),
            ));
            env_overrides.push((
                OsString::from(format!("GIT_CONFIG_VALUE_{idx}")),
                OsString::from(v),
            ));
        }
        ForcePushConfigOverrides {
            cli_config_args,
            remove_git_config_parameters: true,
            env_overrides,
        }
    }
}

/// 严格无损解析 `git remote get-url --push --all` 的原始字节输出（W3A-R2-P0-05）：
/// - 严禁使用 `stdout_lossy()` 与 `.trim()`，防止非 UTF-8 字节被替换或含首尾空格的真实路径被错误合并；
/// - 仅剥离单行末尾单个 `\n`（兼容 Windows 行尾 `\r\n`），拒绝内嵌 `\r`/`\n`/`\0`、非 UTF-8 与多条 pushurl。
pub(crate) fn parse_unique_lossless_push_url(
    raw_stdout: &[u8],
    remote: &str,
) -> Result<String, AppError> {
    if raw_stdout.contains(&0) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 的推送地址包含 NUL 字节，无法无损锁定，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_lossless_push_url",
            "remoteName": remote,
        })));
    }
    let text = std::str::from_utf8(raw_stdout).map_err(|_| {
        AppError::invalid_input(format!(
            "远端 '{remote}' 的推送地址包含非 UTF-8 字节，无法无损表示与锁定，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_utf8_push_url",
            "remoteName": remote,
        }))
    })?;

    if text.is_empty() {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 未配置有效的推送地址，已拒绝执行安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "missing_push_url",
            "remoteName": remote,
        })));
    }

    // 仅剥离输出最末尾的单个换行符，绝不对 URL 本身做 trim()
    let without_final_lf = text.strip_suffix('\n').unwrap_or(text);
    let raw_lines: Vec<&str> = without_final_lf.split('\n').collect();
    if raw_lines.len() > 1 {
        let non_empty_count = raw_lines.iter().filter(|l| !l.is_empty()).count();
        if non_empty_count > 1 {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 配置了 {non_empty_count} 个推送地址（多 pushurl），安全强推禁止向多地址同时强推以防部分写入"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "multiple_push_urls_not_allowed",
                "remoteName": remote,
                "pushUrlCount": non_empty_count,
            })));
        }
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 的推送地址输出包含多余换行符，无法无损锁定唯一地址，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_lossless_push_url",
            "remoteName": remote,
        })));
    }

    let single_raw = raw_lines[0];
    let single = if text.ends_with("\r\n") {
        single_raw.strip_suffix('\r').unwrap_or(single_raw)
    } else {
        single_raw
    };
    if single.is_empty() {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 未配置有效的推送地址，已拒绝执行安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "missing_push_url",
            "remoteName": remote,
        })));
    }
    if single.chars().any(|ch| ch.is_control() || ch == '\u{FEFF}') {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 的推送地址包含控制字符或零宽 BOM，无法无损锁定，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_lossless_push_url",
            "remoteName": remote,
        })));
    }

    Ok(single.to_string())
}

/// 判定已确认的推送地址是否具备明确 URL / SCP / 显式路径形态，避免无前缀裸名被 Git 误解为远端别名
pub(crate) fn is_lockable_explicit_push_target(target: &str) -> bool {
    if target.is_empty()
        || target.starts_with('-')
        || target.chars().any(|ch| ch.is_control() || ch == '\u{FEFF}')
    {
        return false;
    }
    // 禁止不安全外部命令/文件描述符伪协议
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.starts_with("fd::") {
        return false;
    }
    // 1. 标准 scheme:// URL
    if let Some((scheme, rest)) = target.split_once("://") {
        if !scheme.is_empty()
            && !rest.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return true;
        }
        return false;
    }
    // 2. 显式绝对或相对文件系统路径（含 POSIX `/`, `./`, `../` 与 Windows 盘符 `C:/`、`C:\`、UNC `\\`）
    if target.starts_with('/')
        || target.starts_with("./")
        || target.starts_with("../")
        || target.starts_with("\\\\")
        || target.starts_with(".\\")
        || target.starts_with("..\\")
    {
        return true;
    }
    let bytes = target.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return true;
    }
    // 3. SCP 风格 `[user@]host:path`（首个 `:` 前非空且无斜杠/空白，冒号后非空且非 `::`）
    if let Some((host_part, path_part)) = target.split_once(':') {
        if !host_part.is_empty()
            && !path_part.is_empty()
            && !path_part.starts_with(':')
            && !host_part.contains('/')
            && !host_part.contains('\\')
            && !host_part.chars().any(char::is_whitespace)
        {
            return true;
        }
    }
    false
}

/// 检验 `url.<base>.insteadOf` / `url.<base>.pushInsteadOf` 规则是否会对已确认的 `locked_url` 再次重写为不同目标（W3A-R2-P0-05 / W3A-R4-P0-05）：
/// 严禁跳过空前缀（`insteadOf = ""` / `pushInsteadOf = ""`），Git 最长前缀匹配允许空字符串前缀并对显式 `pushurl` 再次生效。
pub(crate) fn find_conflicting_url_rewrite_rule<'a>(
    locked_url: &str,
    rules: &'a [UrlRewriteRule],
) -> Option<(&'a UrlRewriteRule, String)> {
    // 先按最长前缀模拟 pushInsteadOf，再检查 insteadOf；等长前缀优先保留会改写目标的规则，凡会改写成不同于 locked_url 的目标一律拦截
    for push_only_pass in [true, false] {
        let mut best: Option<(&UrlRewriteRule, usize, String)> = None;
        for rule in rules {
            if rule.is_push_only != push_only_pass {
                continue;
            }
            if locked_url.starts_with(&rule.prefix) {
                let len = rule.prefix.len();
                let rewritten = format!("{}{}", rule.base, &locked_url[len..]);
                let changes_target = rewritten != locked_url;
                let should_replace = match &best {
                    None => true,
                    Some((_, best_len, best_rewritten)) => {
                        len > *best_len
                            || (len == *best_len && changes_target && best_rewritten == locked_url)
                    }
                };
                if should_replace {
                    best = Some((rule, len, rewritten));
                }
            }
        }
        if let Some((rule, _, rewritten)) = best {
            if rewritten != locked_url {
                return Some((rule, rewritten));
            }
        }
    }
    None
}

/// 在 `extra_envs` 中按大小写无关查找指定环境变量值（兼容跨平台环境变量大小写）
fn find_extra_env_value(extra_envs: &[(OsString, OsString)], key: &str) -> Option<OsString> {
    extra_envs
        .iter()
        .rev()
        .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(key))
        .map(|(_, v)| v.clone())
}

/// 解析有效环境变量：优先使用显式注入的 `extra_envs`，仅非隔离模式下回退进程环境以监控尚未创建的全局配置
fn resolve_effective_env_value(
    extra_envs: &[(OsString, OsString)],
    d0_isolated: bool,
    key: &str,
) -> Option<OsString> {
    if let Some(val) = find_extra_env_value(extra_envs, key) {
        return (!val.is_empty()).then_some(val);
    }
    if d0_isolated {
        return None;
    }
    std::env::var_os(key).filter(|v| !v.is_empty())
}

/// 将 `~/` 路径展开到当前受控 `HOME` / `USERPROFILE`（绝不绕过隔离环境直接触碰真实宿主目录）
fn expand_controlled_tilde_path(raw_path: &str, home_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = raw_path
        .strip_prefix("~/")
        .or_else(|| raw_path.strip_prefix("~\\"))
    {
        return home_dir.map(|h| h.join(rest));
    }
    Some(PathBuf::from(raw_path))
}

/// 递归采集目录内全部常规文件的相对路径与 SHA-256（用于监控 `$GIT_DIR/remotes` 与 `$GIT_DIR/branches` 并发篡改）
fn capture_dir_snapshot_sync(dir_path: &Path) -> Result<DirSnapshotEntry, AppError> {
    match fs::symlink_metadata(dir_path) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(DirSnapshotEntry {
                dir_path: dir_path.to_path_buf(),
                files: None,
            });
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "检查目录 '{}' 状态失败: {err}",
                dir_path.display()
            )));
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(AppError::invalid_input(format!(
                    "仓库远端目录 '{}' 为非预期符号链接或非目录，已拒绝安全强推",
                    dir_path.display()
                )));
            }
        }
    }

    let mut files = BTreeMap::new();
    let mut stack = vec![(dir_path.to_path_buf(), String::new())];
    while let Some((cur_dir, prefix)) = stack.pop() {
        let entries = fs::read_dir(&cur_dir).map_err(|err| {
            AppError::io_error(format!("读取目录 '{}' 失败: {err}", cur_dir.display()))
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(|err| {
                AppError::io_error(format!("遍历目录 '{}' 条目失败: {err}", cur_dir.display()))
            })?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let full_path = entry.path();
            let meta = fs::symlink_metadata(&full_path).map_err(|err| {
                AppError::io_error(format!(
                    "读取路径 '{}' 元数据失败: {err}",
                    full_path.display()
                ))
            })?;
            if meta.file_type().is_symlink() {
                return Err(AppError::invalid_input(format!(
                    "仓库遗留远端目录包含符号链接 '{}'，已拒绝安全强推",
                    full_path.display()
                )));
            }
            if meta.is_dir() {
                stack.push((full_path, rel));
            } else {
                let bytes = fs::read(&full_path).map_err(|err| {
                    AppError::io_error(format!(
                        "读取文件 '{}' 失败: {err}",
                        full_path.display()
                    ))
                })?;
                files.insert(rel, sha256_bytes_32(&bytes));
            }
        }
    }
    Ok(DirSnapshotEntry {
        dir_path: dir_path.to_path_buf(),
        files: Some(files),
    })
}

/// 同步读取单个配置文件内容的 SHA-256（不存在时返回 `Ok(None)`，仅做摘要计算绝不输出原文）
fn read_optional_file_sha256_sync(path: &Path) -> Result<Option<[u8; 32]>, AppError> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(sha256_bytes_32(&bytes))),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io_error(format!(
            "读取配置文件 '{}' 失败: {err}",
            path.display()
        ))),
    }
}

/// 在 URL 校验**之前**采集全源有效配置锁定快照（W3A-R2-P0-05）：
/// - 通过只读 `git --no-optional-locks config --includes --show-origin --show-scope --null --list`（强制 `GIT_OPTIONAL_LOCKS=0`）
///   发现全部生效的 local / worktree / include / includeIf / global / system 配置文件、全部 `remote.<name>.*` 别名与 `url.*.(push)?insteadOf` 规则；
/// - 将所有已知标准配置文件路径、全部 `include.path` / `includeIf.*.path` 目标（即使当前尚不存在）以及遗留 `remotes/`/`branches/` 目录纳入同步指纹基线，
///   确保在 URL 校验前到 `git push` 启动前的整个窗口内任何配置漂移都会在临写前零 await 复核中被即时拦截。
pub(super) async fn capture_effective_config_lock_snapshot(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<ForcePushConfigLockSnapshot, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--show-origin"),
        OsString::from("--show-scope"),
        OsString::from("--null"),
        OsString::from("--list"),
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
            "采集安全强推全源配置锁定快照已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git config --includes --show-origin --show-scope --null --list",
        ));
    }

    let d0_isolated = runner.is_d0_isolated();
    let controlled_home = resolve_effective_env_value(extra_envs, d0_isolated, "HOME")
        .or_else(|| resolve_effective_env_value(extra_envs, d0_isolated, "USERPROFILE"))
        .map(PathBuf::from);
    let controlled_xdg =
        resolve_effective_env_value(extra_envs, d0_isolated, "XDG_CONFIG_HOME").map(PathBuf::from);
    let controlled_global =
        resolve_effective_env_value(extra_envs, d0_isolated, "GIT_CONFIG_GLOBAL")
            .map(PathBuf::from);
    let controlled_system =
        resolve_effective_env_value(extra_envs, d0_isolated, "GIT_CONFIG_SYSTEM")
            .map(PathBuf::from);
    let nosystem_enabled =
        resolve_effective_env_value(extra_envs, d0_isolated, "GIT_CONFIG_NOSYSTEM")
            .is_some_and(|v| v == "1" || v.to_string_lossy().eq_ignore_ascii_case("true"));

    let mut file_paths: BTreeSet<PathBuf> = BTreeSet::new();
    file_paths.insert(ctx.common_dir.join("config"));
    file_paths.insert(ctx.git_dir.join("config.worktree"));
    if ctx.common_dir != ctx.git_dir {
        file_paths.insert(ctx.common_dir.join("config.worktree"));
    }
    if let Some(ref global_cfg) = controlled_global {
        file_paths.insert(global_cfg.clone());
    } else {
        if let Some(ref h) = controlled_home {
            file_paths.insert(h.join(".gitconfig"));
        }
        if let Some(ref x) = controlled_xdg {
            file_paths.insert(x.join("git").join("config"));
        } else if let Some(ref h) = controlled_home {
            file_paths.insert(h.join(".config").join("git").join("config"));
        }
    }
    if !nosystem_enabled {
        if let Some(ref sys_cfg) = controlled_system {
            file_paths.insert(sys_cfg.clone());
        }
    }

    let mut configured_remote_names: HashSet<String> = HashSet::new();
    let mut remotes_with_pushurl: HashSet<String> = HashSet::new();
    let mut url_rewrite_rules: Vec<UrlRewriteRule> = Vec::new();

    // `--show-scope --show-origin --null --list` 每条记录固定输出 3 个 NUL 分隔段：
    // [scope] \0 [origin] \0 [key(\nvalue)?] \0
    let mut parts = out.stdout.split(|&b| b == 0);
    while let Some(scope_bytes) = parts.next() {
        if scope_bytes.is_empty() {
            continue;
        }
        let Some(origin_bytes) = parts.next() else {
            return Err(AppError::git_error(
                "解析 git config --show-scope --show-origin 输出失败（缺少 origin 段）",
                None,
                None,
                Some(ctx.operation_id.clone()),
                None,
                None,
            ));
        };
        let Some(kv_bytes) = parts.next() else {
            return Err(AppError::git_error(
                "解析 git config --show-scope --show-origin 输出失败（缺少键值段）",
                None,
                None,
                Some(ctx.operation_id.clone()),
                None,
                None,
            ));
        };

        let mut origin_file_path: Option<PathBuf> = None;
        if let Some(raw_path_bytes) = origin_bytes.strip_prefix(b"file:") {
            let path_str = std::str::from_utf8(raw_path_bytes).map_err(|_| {
                AppError::invalid_input(
                    "有效 Git 配置文件路径包含非 UTF-8 字节，无法可靠锁定配置来源，已拒绝安全强推",
                )
            })?;
            let parsed = PathBuf::from(path_str);
            let resolved = if parsed.is_absolute() {
                parsed
            } else {
                ctx.worktree_root.join(parsed)
            };
            file_paths.insert(resolved.clone());
            origin_file_path = Some(resolved);
        }

        let (key_bytes, val_bytes) = match kv_bytes.iter().position(|&b| b == b'\n') {
            Some(pos) => (&kv_bytes[..pos], Some(&kv_bytes[pos + 1..])),
            None => (kv_bytes, None),
        };
        let key_str = String::from_utf8_lossy(key_bytes);

        // 收集所有 `remote.<name>.*` 别名（含带 `.`/`/`/`://` 的 subsection）及已显式配置 `pushurl` 的远端
        if let Some(after_remote) = key_str.strip_prefix("remote.") {
            if let Some((remote_name, var)) = after_remote.rsplit_once('.') {
                if !remote_name.is_empty() {
                    configured_remote_names.insert(remote_name.to_string());
                    if var.eq_ignore_ascii_case("pushurl") {
                        remotes_with_pushurl.insert(remote_name.to_string());
                    }
                }
            }
        }

        // 收集所有 `url.<base>.insteadof` 与 `url.<base>.pushinsteadof` 重写规则
        if let Some(after_url) = key_str.strip_prefix("url.") {
            if let Some(base) = after_url.strip_suffix(".pushinsteadof") {
                let prefix = val_bytes
                    .map(std::str::from_utf8)
                    .transpose()
                    .map_err(|_| {
                        AppError::invalid_input(
                            "检测到非 UTF-8 的 url.*.pushInsteadOf 规则，无法安全验证目标锁定，已拒绝安全强推",
                        )
                    })?
                    .unwrap_or("");
                url_rewrite_rules.push(UrlRewriteRule {
                    base: base.to_string(),
                    prefix: prefix.to_string(),
                    is_push_only: true,
                });
            } else if let Some(base) = after_url.strip_suffix(".insteadof") {
                let prefix = val_bytes
                    .map(std::str::from_utf8)
                    .transpose()
                    .map_err(|_| {
                        AppError::invalid_input(
                            "检测到非 UTF-8 的 url.*.insteadOf 规则，无法安全验证目标锁定，已拒绝安全强推",
                        )
                    })?
                    .unwrap_or("");
                url_rewrite_rules.push(UrlRewriteRule {
                    base: base.to_string(),
                    prefix: prefix.to_string(),
                    is_push_only: false,
                });
            }
        }

        // 收集所有声明的 `include.path` 与 `includeIf.*.path` 目标文件（即使当前不存在也纳入监控防并发新建）
        let is_include_path = key_str == "include.path"
            || (key_str.starts_with("includeif.") && key_str.ends_with(".path"));
        if is_include_path {
            if let Some(raw_val) = val_bytes {
                if let Ok(inc_str) = std::str::from_utf8(raw_val) {
                    if !inc_str.is_empty() {
                        if let Some(inc_path) =
                            expand_controlled_tilde_path(inc_str, controlled_home.as_deref())
                        {
                            let resolved_inc = if inc_path.is_absolute() {
                                inc_path
                            } else if let Some(base_dir) =
                                origin_file_path.as_deref().and_then(Path::parent)
                            {
                                base_dir.join(inc_path)
                            } else {
                                ctx.common_dir.join(inc_path)
                            };
                            file_paths.insert(resolved_inc);
                        }
                    }
                }
            }
        }
    }

    let mut monitored_files = Vec::with_capacity(file_paths.len());
    for path in file_paths {
        let digest = read_optional_file_sha256_sync(&path)?;
        monitored_files.push((path, digest));
    }

    let mut dir_candidates = vec![ctx.git_dir.join("remotes"), ctx.git_dir.join("branches")];
    if ctx.common_dir != ctx.git_dir {
        dir_candidates.push(ctx.common_dir.join("remotes"));
        dir_candidates.push(ctx.common_dir.join("branches"));
    }
    let mut monitored_dirs = Vec::with_capacity(dir_candidates.len());
    for dir in dir_candidates {
        monitored_dirs.push(capture_dir_snapshot_sync(&dir)?);
    }

    Ok(ForcePushConfigLockSnapshot {
        monitored_files,
        monitored_dirs,
        configured_remote_names,
        remotes_with_pushurl,
        url_rewrite_rules,
    })
}

/// 使用与最终 `git push` 完全一致的配置覆盖参数及环境变量，再次只读执行 `git remote get-url --push --all`（W3A-R4-P0-05 / W3A-R4-P1-04）：
/// - 实证当前 Git 版本与配置覆盖后的最终推送地址列表严格只有唯一一条，且逐字节等于用户确认的 `locked_push_url`；
/// - 若存在空前缀重写二次改写、旧版 Git（< 2.46）将空 `pushurl=` 追加为多地址或任何非唯一输出，均在启动推送前明确拒绝。
pub(super) async fn verify_effective_locked_push_url_with_overrides(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    effective_remote: &str,
    locked_push_url: &str,
    overrides: &ForcePushConfigOverrides,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let mut args = Vec::with_capacity(overrides.cli_config_args.len() + 7);
    args.push(OsString::from("--no-optional-locks"));
    args.extend(overrides.cli_config_args.iter().cloned());
    args.push(OsString::from("remote"));
    args.push(OsString::from("get-url"));
    args.push(OsString::from("--push"));
    args.push(OsString::from("--all"));
    args.push(OsString::from("--"));
    args.push(OsString::from(effective_remote));

    let mut cmd = build_sync_git_command(
        runner,
        ctx,
        &args,
        SyncAuthMode::NonInteractive,
        true,
        extra_envs,
    )?;
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    overrides.apply_envs_to_command(&mut cmd);

    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "验证安全强推最终生效推送地址已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Err(AppError::invalid_input(format!(
            "使用最终锁定配置探测远端 '{effective_remote}' 生效推送地址失败，当前 Git 版本或配置不支持安全锁定，已拒绝强推：{}",
            sanitize_diagnostic(out.stderr_lossy().trim())
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "effective_push_url_lock_verification_failed",
            "remoteName": effective_remote,
            "expectedPushUrl": sanitize_diagnostic(locked_push_url),
        })));
    }

    let effective_url = parse_unique_lossless_push_url(&out.stdout, effective_remote).map_err(|parse_err| {
        AppError::invalid_input(format!(
            "当前 Git 版本或远端 '{effective_remote}' 配置在应用地址锁定覆盖后未能得到唯一有效推送地址（{}），可能因 Git 版本低于 2.46 不支持清空既有 pushurl 或配置不兼容，已拒绝执行安全强推",
            parse_err.message
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "effective_push_url_lock_verification_failed",
            "remoteName": effective_remote,
            "expectedPushUrl": sanitize_diagnostic(locked_push_url),
            "parseError": parse_err.message,
        }))
    })?;

    if push_url_contains_embedded_credentials(&effective_url) {
        let redacted = redact_push_url_for_error(&effective_url);
        return Err(AppError::invalid_input(format!(
            "应用最终锁定配置后远端 '{effective_remote}' 的生效推送地址（'{redacted}'）包含嵌入式明文凭据或敏感查询参数，已拒绝执行安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_embedded_credentials_not_allowed",
            "remoteName": effective_remote,
            "pushUrl": redacted,
        })));
    }

    if effective_url != locked_push_url {
        return Err(AppError::invalid_input(format!(
            "应用最终锁定配置后远端 '{effective_remote}' 的生效推送地址（'{}'）与已确认地址（'{}'）不一致（可能触发了 URL 二次重写），已拒绝执行安全强推",
            sanitize_diagnostic(&effective_url),
            sanitize_diagnostic(locked_push_url),
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "effective_push_url_rewritten_after_lock",
            "remoteName": effective_remote,
            "expectedPushUrl": sanitize_diagnostic(locked_push_url),
            "effectivePushUrl": sanitize_diagnostic(&effective_url),
        })));
    }

    Ok(())
}

impl ForcePushConfigLockSnapshot {
    /// 临写前零 await 同步复核全部已采集配置文件与遗留远端目录均与 URL 校验前的基准完全一致（W3A-R2-P0-05）
    pub(super) fn verify_unchanged_sync(
        &self,
        operation_id: &str,
        base_state_version: u64,
        base_index_version: u64,
    ) -> Result<(), AppError> {
        for (path, expected_digest) in &self.monitored_files {
            let live_digest = read_optional_file_sha256_sync(path)?;
            if &live_digest != expected_digest {
                return Err(AppError::stale_state(
                    "启动安全强推前检测到生效 Git 配置文件已发生变化（远端地址、重写规则或 include 配置可能被修改），已中止推送",
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "force_push_config_drifted",
                })));
            }
        }
        for dir_snap in &self.monitored_dirs {
            let live_dir = capture_dir_snapshot_sync(&dir_snap.dir_path)?;
            if live_dir != *dir_snap {
                return Err(AppError::stale_state(
                    "启动安全强推前检测到仓库遗留远端配置目录发生变化，已中止推送",
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "force_push_config_drifted",
                })));
            }
        }
        Ok(())
    }

    /// 检查指定名称是否命中 `$GIT_DIR/remotes/<name>` 或 `$GIT_DIR/branches/<name>`（含共享 `common_dir`）中的遗留远端文件；
    /// 同时比对精确键与 ASCII 大小写无关键，防范大小写不敏感文件系统上的遗留远端绕过（W3A-R3-P1-15）
    pub(super) fn has_legacy_remote_entry(&self, name: &str) -> bool {
        let normalized_key = name.replace('\\', "/");
        self.monitored_dirs.iter().any(|dir_snap| {
            dir_snap.files.as_ref().is_some_and(|files| {
                files.contains_key(name)
                    || files.contains_key(&normalized_key)
                    || files
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case(&normalized_key))
            })
        })
    }

    /// 检查已确认的推送目标是否与 `$GIT_DIR/remotes` 或 `$GIT_DIR/branches` 中的遗留条目重名（按相对键核对，避免 `Path::join` 遇绝对路径丢弃前缀）
    fn collides_with_legacy_remote_entry(&self, locked_url: &str) -> bool {
        self.has_legacy_remote_entry(locked_url)
    }
}

/// 校验目标远端确为标准 Git 配置远端且不存在遗留 `remotes/`/`branches/` 覆盖文件，同时确保已确认的唯一推送目标 URL
/// 绝不会被 Git 重新解析为远端别名或被 `url.*.(push)?insteadOf` 二次改写（W3A-R2-P0-05 / W3A-R3-P1-15）
pub(super) fn verify_locked_push_url_safe_against_alias_and_rewrite(
    effective_remote: &str,
    locked_url: &str,
    config_lock: &ForcePushConfigLockSnapshot,
) -> Result<(), AppError> {
    if !config_lock
        .configured_remote_names
        .contains(effective_remote)
    {
        return Err(AppError::invalid_input(format!(
            "远端 '{effective_remote}' 未在标准 Git 配置（remote.<name>.*）中声明，安全强推拒绝使用仅存在于遗留目录或未配置的远端"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_not_in_standard_git_config",
            "remoteName": effective_remote,
        })));
    }

    if config_lock.has_legacy_remote_entry(effective_remote) {
        return Err(AppError::invalid_input(format!(
            "远端 '{effective_remote}' 在仓库遗留目录（remotes/ 或 branches/）中存在遗留远端文件，可能通过遗留 Pull 规则绕过 remote.<name>.fetch 校验，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "legacy_remote_file_not_allowed",
            "remoteName": effective_remote,
        })));
    }

    if push_url_contains_embedded_credentials(locked_url) {
        let redacted = redact_push_url_for_error(locked_url);
        return Err(AppError::invalid_input(format!(
            "远端推送目标 '{redacted}' 包含嵌入式明文凭据、HTTP(S) 用户信息或敏感查询参数，为防止凭据进入 Git 参数或 Trace2 日志已拒绝安全强推，请改用系统凭据管理器或 SSH 密钥认证"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_embedded_credentials_not_allowed",
            "pushUrl": redacted,
        })));
    }

    if !is_lockable_explicit_push_target(locked_url) {
        let redacted = redact_push_url_for_error(locked_url);
        return Err(AppError::invalid_input(format!(
            "远端推送目标 '{redacted}' 不是可唯一锁定的显式 URL 或路径格式，存在被误判为远端别名的风险，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unqualified_push_url_not_lockable",
            "pushUrl": redacted,
        })));
    }

    if config_lock.configured_remote_names.contains(locked_url) {
        return Err(AppError::invalid_input(format!(
            "远端推送目标 '{}' 与已配置的远端别名重名，直接推送时可能被 Git 重定向至其他目标，已拒绝安全强推",
            sanitize_diagnostic(locked_url)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_collides_with_remote_alias",
            "pushUrl": sanitize_diagnostic(locked_url),
        })));
    }

    if config_lock.collides_with_legacy_remote_entry(locked_url) {
        return Err(AppError::invalid_input(format!(
            "远端推送目标 '{}' 与仓库遗留 remotes/branches 条目重名，已拒绝安全强推",
            sanitize_diagnostic(locked_url)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_collides_with_legacy_remote",
            "pushUrl": sanitize_diagnostic(locked_url),
        })));
    }

    if let Some((rule, rewritten)) =
        find_conflicting_url_rewrite_rule(locked_url, &config_lock.url_rewrite_rules)
    {
        return Err(AppError::invalid_input(format!(
            "远端推送目标 '{}' 会被生效的 url.*.{kind} 规则二次重写为其他目标，无法锁定唯一写入目标，已拒绝安全强推",
            sanitize_diagnostic(locked_url),
            kind = if rule.is_push_only {
                "pushInsteadOf"
            } else {
                "insteadOf"
            },
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_subject_to_url_rewrite",
            "pushUrl": sanitize_diagnostic(locked_url),
            "rewrittenUrl": sanitize_diagnostic(&rewritten),
            "ruleKind": if rule.is_push_only { "pushInsteadOf" } else { "insteadOf" },
        })));
    }

    Ok(())
}
