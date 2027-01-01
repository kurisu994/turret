//! 远端标签删除只读准备探针（12E.1 / W4A-R2-P1-05）：
//! - 保持 `repo_list_tags` 纯本地离线零网络阻塞；
//! - 独立只读按需查询指定远端的唯一有效推送端点、`refs/tags/<name>` 远端直接对象 OID 与解引用目标、
//!   远端配置指纹与当前 `stateVersion`，与 `TagDeleteRemoteRequest` 形成端到端只读查询 → 用户确认 → 条件删除闭环；
//! - 全程无写锁、设 `GIT_OPTIONAL_LOCKS=0`、遵守单推送端点校验、禁止嵌入凭据与 `insteadOf`/`pushInsteadOf` 漂移、支持取消令牌与脱敏报错。

use super::sync_command::build_sync_git_command_for_paths;
use super::sync_force_push_guard::parse_git_version_major_minor;
use super::sync_force_push_target::{
    find_conflicting_url_rewrite_rule, is_lockable_explicit_push_target,
    parse_unique_lossless_push_url, UrlRewriteRule,
};
use super::wave3a_support::{ensure_active_wave3a_session, is_valid_hex_oid};
use super::write_support::{
    build_readonly_aux_git_command_for_paths, check_cancelled, merge_git_env_overrides,
    verify_request_repo_id,
};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::reader::{
    read_detailed_remotes_snapshot_readonly_for_binding, verify_live_handle_paths_and_binding,
};
use crate::ipc::{
    sanitize_diagnostic, validate_prepare_tag_delete_remote_request, AppError,
    PrepareTagDeleteRemoteRequest, PrepareTagDeleteRemoteResponse,
};
use crate::ipc_m12::{push_url_contains_embedded_credentials, redact_push_url_for_error};
use crate::repo_manager::{RepoHandle, RepoSessionToken};
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// 远端只读 `ls-remote --tags` 探针超时上限（30 秒，支持取消令牌随时中断）
const PREPARE_TAG_DELETE_REMOTE_LS_TIMEOUT: Duration = Duration::from_secs(30);

/// 本地 ODB 只读 `cat-file -t` 探测超时上限（5 秒）
const LOCAL_ODB_TYPE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 测试专用确定性钩子：允许模拟 Git 2.40–2.44 版本分支以及在最终异步路径核验窗口注入取消/关仓重开/版本推进屏障（W4A-R3-P1-01 / W4A-R5-P1-06）
#[cfg(test)]
#[derive(Default)]
pub(crate) struct PrepareTagDeleteRemoteTestHooks {
    /// `Some(ver)` 覆盖实际 Git 版本探测结果（`Some(Some((2, 44)))` 或 `Some(None)`）；`None` 执行真实版本探测
    pub simulated_git_version: Option<Option<(u32, u32)>>,
    /// 在最终两次异步路径核验之间（最后一次返回前）触发的确定性屏障钩子（复现 W4A-R5-P1-06）
    pub during_final_async_verify: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(not(test))]
#[derive(Default)]
struct PrepareTagDeleteRemoteTestHooks {}

/// 判断当前 Git 版本是否原生支持可靠禁止 promisor 懒加载（`--no-lazy-fetch` / `GIT_NO_LAZY_FETCH` 自 Git 2.45 引入，W4A-R3-P1-01）
pub(crate) fn git_version_supports_reliable_no_lazy_fetch(
    git_version: Option<(u32, u32)>,
) -> bool {
    git_version.is_some_and(|ver| ver >= (2, 45))
}

/// 纯只读探测当前生效 Git 的 `(major, minor)` 版本（不接触对象库或网络，W4A-R3-P1-01）
async fn probe_git_version_readonly_for_paths(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    operation_id: &str,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<Option<(u32, u32)>, AppError> {
    let args = [OsString::from("--version")];
    let cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &args,
        extra_envs,
    )?;
    let out = runner
        .run_command(cmd, cancel, Some(LOCAL_ODB_TYPE_PROBE_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "准备删除远端标签探测 Git 版本已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Ok(None);
    }
    Ok(parse_git_version_major_minor(&out.stdout_lossy()))
}

/// 从全源 `git config --includes --null --list` 只读解析全部已配置远端别名及 `url.<base>.(push)insteadOf` 重写规则
async fn read_remote_names_and_url_rewrite_rules_readonly(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    operation_id: &str,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<(HashSet<String>, Vec<UrlRewriteRule>), AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--null"),
        OsString::from("--list"),
    ];
    let cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &args,
        extra_envs,
    )?;
    let out = runner
        .run_command(cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "准备删除远端标签配置核验已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::git_error(
            "读取仓库有效 Git 配置以核验推送端点失败",
            out.status_code,
            Some(out.sanitized_stderr()),
            Some(operation_id.to_string()),
            None,
            None,
        ));
    }

    let mut configured_remote_names: HashSet<String> = HashSet::new();
    let mut url_rewrite_rules: Vec<UrlRewriteRule> = Vec::new();
    for entry in out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let (key_bytes, val_bytes) = match entry.iter().position(|&b| b == b'\n') {
            Some(idx) => (&entry[..idx], &entry[idx + 1..]),
            None => (entry, &[][..]),
        };
        let Ok(key_str) = std::str::from_utf8(key_bytes) else {
            continue;
        };
        let Ok(val_str) = std::str::from_utf8(val_bytes) else {
            continue;
        };
        if let Some(rest) = key_str.strip_prefix("remote.") {
            if let Some((rname, _sub)) = rest.rsplit_once('.') {
                if !rname.is_empty() {
                    configured_remote_names.insert(rname.to_string());
                }
            }
        }
        if let Some(rest) = key_str.strip_prefix("url.") {
            if let Some((base, subkey)) = rest.rsplit_once('.') {
                if !base.is_empty() {
                    if subkey.eq_ignore_ascii_case("insteadof") {
                        url_rewrite_rules.push(UrlRewriteRule {
                            base: base.to_string(),
                            prefix: val_str.to_string(),
                            is_push_only: false,
                        });
                    } else if subkey.eq_ignore_ascii_case("pushinsteadof") {
                        url_rewrite_rules.push(UrlRewriteRule {
                            base: base.to_string(),
                            prefix: val_str.to_string(),
                            is_push_only: true,
                        });
                    }
                }
            }
        }
    }
    Ok((configured_remote_names, url_rewrite_rules))
}

/// 纯只读探测目标远端的唯一实际推送端点（严格拒绝多 pushurl、遗留 remotes/branches、嵌入凭据与重写漂移）
#[allow(clippy::too_many_arguments)]
async fn resolve_unique_push_url_readonly(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    remote_name: &str,
    operation_id: &str,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<String, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("remote"),
        OsString::from("get-url"),
        OsString::from("--push"),
        OsString::from("--all"),
        OsString::from("--"),
        OsString::from(remote_name),
    ];
    let cmd = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &args,
        extra_envs,
    )?;
    let out = runner
        .run_command(cmd, cancel, Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id.to_string()),
            "准备删除远端标签读取推送端点已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 未配置或无法解析唯一有效推送端点：{}",
            out.sanitized_stderr()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_not_found_or_invalid_push_url",
            "remoteName": remote_name,
        })));
    }

    let push_url = parse_unique_lossless_push_url(&out.stdout, remote_name)?;
    if push_url_contains_embedded_credentials(&push_url) {
        let safe_url = redact_push_url_for_error(&push_url);
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 的推送地址（'{safe_url}'）包含嵌入明文凭据或敏感查询参数，已拒绝准备删除远端标签，请改用系统凭据管理器或 SSH 密钥认证"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_url_embedded_credentials_not_allowed",
            "remoteName": remote_name,
            "displayPushUrl": safe_url,
        })));
    }
    if !is_lockable_explicit_push_target(&push_url) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 的推送地址 '{}' 不是明确的 URL / SCP / 文件路径格式，无法安全锁定唯一端点",
            redact_push_url_for_error(&push_url)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_lockable_push_url",
            "remoteName": remote_name,
        })));
    }

    let (configured_remotes, rewrite_rules) = read_remote_names_and_url_rewrite_rules_readonly(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        operation_id,
        extra_envs,
        cancel,
    )
    .await?;
    if !configured_remotes.contains(remote_name) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 未在标准 Git 配置中声明（可能来自遗留 remotes/ 或 branches/ 文件），已拒绝准备远端标签删除"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "legacy_or_unconfigured_remote",
            "remoteName": remote_name,
        })));
    }
    if configured_remotes.contains(&push_url) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 的推送地址与另一已配置远端别名冲突，无法安全锁定唯一端点"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_collides_with_remote_alias",
            "remoteName": remote_name,
        })));
    }
    if let Some((rule, _rewritten)) = find_conflicting_url_rewrite_rule(&push_url, &rewrite_rules) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 的推送地址会再次命中 Git URL 重写规则（{}），无法锁定唯一推送端点",
            sanitize_diagnostic(&rule.base)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_rewrite_conflict",
            "remoteName": remote_name,
        })));
    }

    Ok(push_url)
}

/// 纯本地只读探针：尝试识别本地对象类型，严禁在 partial clone 中触发 promisor 懒加载或写入本地对象库（W4A-R3-P1-01）：
/// - 仅在 Git >= 2.45（原生支持 `--no-lazy-fetch` 与 `GIT_NO_LAZY_FETCH=1`）时，经统一只读构造器
///   `build_readonly_aux_git_command_for_paths` 执行 `git ... --no-lazy-fetch cat-file -t -- <oid>`；
/// - Git 2.40–2.44 或版本未知时无法可靠禁止 promisor 懒加载，直接跳过探测返回 `None`（`targetType: null`）。
#[allow(clippy::too_many_arguments)]
async fn probe_local_object_type_readonly(
    runner: &ProcessRunner,
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    oid: &str,
    git_version: Option<(u32, u32)>,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Option<String> {
    if !git_version_supports_reliable_no_lazy_fetch(git_version) {
        return None;
    }
    let args = [
        OsString::from("--no-lazy-fetch"),
        OsString::from("cat-file"),
        OsString::from("-t"),
        OsString::from("--"),
        OsString::from(oid),
    ];
    let Ok(cmd) = build_readonly_aux_git_command_for_paths(
        runner,
        worktree_root,
        git_dir,
        common_dir,
        &args,
        extra_envs,
    ) else {
        return None;
    };
    let Ok(out) = runner
        .run_command(cmd, cancel, Some(LOCAL_ODB_TYPE_PROBE_TIMEOUT))
        .await
    else {
        return None;
    };
    if !out.success || out.cancelled {
        return None;
    }
    let ty = out.stdout_lossy().trim().to_ascii_lowercase();
    if matches!(ty.as_str(), "commit" | "tree" | "blob" | "tag") {
        Some(ty)
    } else {
        None
    }
}

/// 准备删除远端标签的只读探针便捷入口（W4A-R2-P1-05）
pub async fn prepare_tag_delete_remote(
    handle: &RepoHandle,
    request: PrepareTagDeleteRemoteRequest,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    let session_token = handle.session_token();
    prepare_tag_delete_remote_for_session_with_env(handle, &session_token, request, &[], None).await
}

/// 测试专用入口：支持注入模拟 Git 版本以验证 Git 2.40–2.44 与未知版本严格跳过懒加载探测（W4A-R3-P1-01）
#[cfg(test)]
pub(crate) async fn prepare_tag_delete_remote_for_session_with_hooks(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: PrepareTagDeleteRemoteRequest,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: PrepareTagDeleteRemoteTestHooks,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    prepare_tag_delete_remote_internal(
        handle,
        session_token,
        request,
        extra_envs,
        cancel,
        hooks,
    )
    .await
}

/// 在不可变会话令牌与零写锁只读探针约束下准备删除指定远端标签所需的确认锚点（12E.1 / W4A-R2-P1-05）
pub async fn prepare_tag_delete_remote_for_session_with_env(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: PrepareTagDeleteRemoteRequest,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    prepare_tag_delete_remote_internal(
        handle,
        session_token,
        request,
        extra_envs,
        cancel,
        PrepareTagDeleteRemoteTestHooks::default(),
    )
    .await
}

async fn prepare_tag_delete_remote_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    request: PrepareTagDeleteRemoteRequest,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
    hooks: PrepareTagDeleteRemoteTestHooks,
) -> Result<PrepareTagDeleteRemoteResponse, AppError> {
    #[cfg(not(test))]
    let _ = hooks;
    validate_prepare_tag_delete_remote_request(&request)?;
    verify_request_repo_id(handle, &request.repo_id)?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &request.repo_id,
        &request.operation_id,
        "准备删除远端标签",
    )?;
    check_cancelled(cancel, &request.operation_id, "准备删除远端标签已取消")?;

    let operation_id = request.operation_id.clone();
    let repo_id = request.repo_id.clone();
    let remote_name = request.remote_name.clone();
    let tag_name = request.tag_name.clone();
    let auth_mode = request.auth_mode;
    let remote_ref = format!("refs/tags/{tag_name}");
    let peeled_ref = format!("{remote_ref}^{{}}");

    let extra_envs_owned = merge_git_env_overrides(handle.git_env_overrides(), extra_envs);
    let runner = ProcessRunner::new(handle.env_state().clone())
        .with_extra_envs(extra_envs_owned.clone());

    // 1. 仅核验活跃工作区物理节点身份与路径绑定并冻结开始时的已发布状态版本（绝不调用 handle.refresh_snapshot 触发完整 git status，
    //    防止 Git 2.40–2.44 blob:none 部分克隆下重命名检测隐式拉取缺失对象写入本地对象库，W4A-R3-P1-01 / W4A-R5-P1-06）
    let before_versions = handle.current_versions();
    handle
        .verify_live_worktree_identity_async(Some(operation_id.clone()))
        .await?;
    let (_live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    check_cancelled(cancel, &operation_id, "准备删除远端标签已取消")?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &repo_id,
        &operation_id,
        "准备删除远端标签",
    )?;
    if handle.current_versions() != before_versions {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!("准备删除远端标签开始核验期间仓库 '{repo_id}' 状态版本发生变化，请重新确认"),
            Some(operation_id),
            Some(cur_state),
            Some(cur_index),
        ));
    }

    // 2. 纯只读获取远端详细快照与配置指纹，并验证目标远端存在且非多 pushurl
    let detailed = read_detailed_remotes_snapshot_readonly_for_binding(&runner, &binding).await?;
    let Some(target_remote) = detailed
        .remotes
        .iter()
        .find(|item| item.entry.name == remote_name)
    else {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 不存在，无法准备删除远端标签"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_not_found",
            "remoteName": remote_name,
        })));
    };
    if target_remote.entry.push_urls.len() > 1 {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 配置了多个有效推送地址（多 pushurl），禁止直接执行远端标签删除"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "multiple_push_urls_not_allowed",
            "remoteName": remote_name,
            "pushUrlCount": target_remote.entry.push_urls.len(),
        })));
    }
    let config_fingerprint = target_remote.entry.config_fingerprint.clone();

    // 3. 严格按与写端一致的单端点规则解析并校验唯一生效 `pushUrl`
    let push_url = resolve_unique_push_url_readonly(
        &runner,
        &binding.worktree_root,
        &binding.git_dir,
        &binding.common_dir,
        &remote_name,
        &operation_id,
        &extra_envs_owned,
        cancel,
    )
    .await?;
    let display_push_url = redact_push_url_for_error(&push_url);

    // 4. 仅通过已确认的唯一推送端点只读执行 `git --no-optional-locks ls-remote --tags` 探测目标远端标签对象 OID 与解引用目标
    let ls_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("ls-remote"),
        OsString::from("--tags"),
        OsString::from("--"),
        OsString::from(&push_url),
        OsString::from(&remote_ref),
        OsString::from(&peeled_ref),
    ];
    let mut ls_cmd = build_sync_git_command_for_paths(
        &runner,
        &binding.worktree_root,
        &binding.git_dir,
        &binding.common_dir,
        &ls_args,
        auth_mode,
        true,
        &extra_envs_owned,
    )?;
    ls_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    ls_cmd.env("GIT_NO_LAZY_FETCH", "1");
    let ls_out = runner
        .run_command(ls_cmd, cancel, Some(PREPARE_TAG_DELETE_REMOTE_LS_TIMEOUT))
        .await?;
    if ls_out.cancelled {
        return Err(AppError::cancelled(
            Some(operation_id),
            "查询远端标签对象 OID 已取消",
            None,
            None,
        ));
    }
    if !ls_out.success {
        let clean_stderr = sanitize_diagnostic(ls_out.stderr_lossy().trim());
        let lower = clean_stderr.to_ascii_lowercase();
        if lower.contains("authentication failed")
            || lower.contains("could not read username")
            || lower.contains("could not read password")
            || lower.contains("terminal prompts disabled")
            || lower.contains("permission denied (publickey")
        {
            return Err(AppError::auth_failed(
                format!("查询远端 '{remote_name}' 标签信息认证失败：{clean_stderr}"),
                Some(clean_stderr),
            ));
        }
        return Err(AppError::git_error(
            format!("查询远端 '{remote_name}' 标签信息（git ls-remote --tags）失败：{clean_stderr}"),
            ls_out.status_code,
            Some(clean_stderr),
            Some(operation_id),
            None,
            None,
        ));
    }

    // W4A-R4-P0-01 / W4A-R5-P1-02：按原始字节精确比对远端标签名，严禁经 `from_utf8_lossy` 或 `.trim()` 混淆非 UTF-8 或带 Unicode 空白尾缀的引用
    let mut direct_oid: Option<String> = None;
    let mut peeled_oid: Option<String> = None;
    let remote_ref_bytes = remote_ref.as_bytes();
    let peeled_ref_bytes = peeled_ref.as_bytes();
    for raw_line in ls_out.stdout.split(|&b| b == b'\n') {
        let clean = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let Some(tab_pos) = clean.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let oid_bytes = &clean[..tab_pos];
        let ref_bytes = &clean[tab_pos + 1..];
        let Ok(oid_str) = std::str::from_utf8(oid_bytes) else {
            continue;
        };
        let oid = oid_str.trim().to_ascii_lowercase();
        if !is_valid_hex_oid(&oid) {
            continue;
        }
        if ref_bytes == remote_ref_bytes {
            direct_oid = Some(oid);
        } else if ref_bytes == peeled_ref_bytes {
            peeled_oid = Some(oid);
        }
    }

    let (exists_on_remote, remote_object_oid, peeled_target_oid, target_type) = match direct_oid {
        Some(direct) => {
            let effective_peeled = peeled_oid.unwrap_or_else(|| direct.clone());
            #[cfg(test)]
            let git_version = match hooks.simulated_git_version {
                Some(sim) => sim,
                None => {
                    probe_git_version_readonly_for_paths(
                        &runner,
                        &binding.worktree_root,
                        &binding.git_dir,
                        &binding.common_dir,
                        &operation_id,
                        &extra_envs_owned,
                        cancel,
                    )
                    .await?
                }
            };
            #[cfg(not(test))]
            let git_version = probe_git_version_readonly_for_paths(
                &runner,
                &binding.worktree_root,
                &binding.git_dir,
                &binding.common_dir,
                &operation_id,
                &extra_envs_owned,
                cancel,
            )
            .await?;
            let obj_type = probe_local_object_type_readonly(
                &runner,
                &binding.worktree_root,
                &binding.git_dir,
                &binding.common_dir,
                &effective_peeled,
                git_version,
                &extra_envs_owned,
                cancel,
            )
            .await;
            (true, Some(direct), Some(effective_peeled), obj_type)
        }
        None => (false, None, None, None),
    };

    // 5. W4A-R5-P1-06：先完成全部异步物理身份与路径绑定核验，随后在返回响应前零 `.await` 同步复核
    //    取消状态、原始活跃会话令牌、路径绑定与前后版本一致性，彻底杜绝取消/关仓重开窗口与旧配置指纹拼接新版本
    check_cancelled(cancel, &operation_id, "准备删除远端标签已取消")?;
    ensure_active_wave3a_session(
        handle,
        session_token,
        &repo_id,
        &operation_id,
        "准备删除远端标签",
    )?;
    handle
        .verify_live_worktree_identity_async(Some(operation_id.clone()))
        .await?;
    #[cfg(test)]
    if let Some(h) = hooks.during_final_async_verify {
        tokio::task::spawn_blocking(h).await.map_err(|err| {
            AppError::internal_error(format!(
                "执行 prepare_tag_delete_remote 最终异步核验测试钩子失败: {err}"
            ))
        })?;
    }
    let (_after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;

    // 全部异步核验已完成，以下同步门禁至返回之间零 `.await`
    // 先核验原始会话活跃性（关闭并重开相同物理目录时精确返回 StaleState，不被 close_repo 伴随取消掩盖），再核验取消状态与版本一致性
    ensure_active_wave3a_session(
        handle,
        session_token,
        &repo_id,
        &operation_id,
        "准备删除远端标签",
    )?;
    check_cancelled(cancel, &operation_id, "准备删除远端标签已取消")?;
    let after_versions = handle.current_versions();
    if after_binding != binding || after_versions != before_versions {
        return Err(AppError::stale_state(
            format!("准备删除远端标签期间仓库 '{repo_id}' 状态版本或路径绑定发生变化，请重新确认"),
            Some(operation_id),
            Some(after_versions.0),
            Some(after_versions.1),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "prepare_tag_delete_remote_state_drifted",
            "beforeStateVersion": before_versions.0,
            "afterStateVersion": after_versions.0,
            "beforeIndexVersion": before_versions.1,
            "afterIndexVersion": after_versions.1,
        })));
    }

    Ok(PrepareTagDeleteRemoteResponse {
        repo_id,
        operation_id,
        remote_name,
        tag_name,
        remote_ref,
        push_url,
        display_push_url,
        exists_on_remote,
        remote_object_oid,
        peeled_target_oid,
        target_type,
        config_fingerprint,
        state_version: before_versions.0,
    })
}
