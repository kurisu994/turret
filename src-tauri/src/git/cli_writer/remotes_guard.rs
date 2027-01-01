//! Remotes 写前安全守卫、命名空间隔离、配置指纹核验、多值条目标识定位、受守卫命令执行与独立补偿恢复
//!
//! 覆盖 W4A-R1-P0-01（Prune 范围证明）、P1-01（配置指纹）、P1-02（嵌套远端命名空间与真实引用差值）、
//! P1-04（来源与稳定条目唯一定位）、P1-06（独立收尾补偿与部分失败结构化上报）、P1-16（pre-spawn 启动许可）。

use super::branch_remote_refspec::{
    extract_normalized_positive_fetch_dst, normalize_fetch_refspec_dst,
    refspec_dst_may_intersect_namespace, NormalizedFetchDst,
};
use super::tags_remote_guard::verify_tag_tracking_ref_exclusive_symref_chain_with_git;
use super::wave3a_support::{
    acquire_wave3a_spawn_permit, build_cancelled_write_error, enrich_spawned_abnormal_output_error,
    enrich_spawned_process_failure_error, is_abnormal_spawned_write_output,
};
use super::write_errors::classify_git_write_error;
use super::write_support::{
    build_readonly_aux_git_command, build_write_git_command_with_auth_and_envs, check_cancelled,
    ensure_no_external_index_lock,
};
use super::{AUX_GIT_TIMEOUT, WRITE_GIT_TIMEOUT};
use crate::env_fix::ProcessRunner;
use crate::git::reader::{
    apply_git_url_rewrite_bytes, compute_expected_inherited_push_url_bytes,
    read_detailed_remotes_snapshot_readonly_for_binding, sanitize_remote_url_for_display,
    DetailedRemoteSnapshot, DetailedRemoteUrlEntry, DetailedRemotesSnapshot, GitRepoBinding,
    RawRemoteUrlConfigSlot, RawUrlRewriteRule,
};
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::AuthMode;
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 补偿收尾命令的有界超时上限（绝不复用已取消的 ctx.cancel）
const COMPENSATION_GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// 核验远端当前配置与影响范围指纹是否严格匹配确认时的 `expected_config_fingerprint`（W4A-R1-P1-01）
pub(super) fn verify_remote_config_fingerprint(
    ctx: &WriteContext,
    remote_name: &str,
    actual_fingerprint: &str,
    expected_fingerprint: &str,
) -> Result<(), AppError> {
    if !actual_fingerprint.eq_ignore_ascii_case(expected_fingerprint) {
        return Err(AppError::stale_state(
            format!(
                "远端 '{remote_name}' 的配置或关联分支/追踪引用已发生变化（配置指纹漂移），已拒绝执行写入，请刷新后重新确认"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_config_fingerprint_drifted",
            "remoteName": remote_name,
            "expectedConfigFingerprint": expected_fingerprint.to_ascii_lowercase(),
            "actualConfigFingerprint": actual_fingerprint,
        })));
    }
    Ok(())
}

/// 判断两个远端名是否存在目录前缀嵌套关系（如 `origin` 与 `origin/feature`）
pub(super) fn remote_names_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with('/'))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with('/'))
}

/// 判断单条 refspec 目标模式 `dst` 是否严格位于指定前缀 `prefix`（形如 `refs/remotes/<name>/`）下且路径段安全
fn validate_refspec_dst_under_prefix(
    dst: &str,
    prefix: &str,
    allow_wildcard: bool,
) -> Result<(), &'static str> {
    if !dst.starts_with(prefix) {
        return Err("target_outside_remote_namespace");
    }
    let stars = dst.matches('*').count();
    if stars > 1 || (!allow_wildcard && stars > 0) {
        return Err("invalid_wildcard_count");
    }
    for seg in dst.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.contains('\\')
            || seg.chars().any(char::is_control)
        {
            return Err("invalid_path_segment");
        }
    }
    Ok(())
}

/// 其他已配置远端的追踪命名空间前缀与规范化有效 fetch refspec 目标集合（供 Rename / Delete / Prune 统一隔离与符号引用链校验，W4A-R2-P1-02）
struct OtherRemoteTrackingConstraints {
    prefixes: Vec<String>,
    dst_patterns: Vec<(String, NormalizedFetchDst)>,
}

/// 收集所有其他已配置远端的命名空间前缀与规范化有效 fetch refspec 目标模式，供 Rename / Delete / Prune 统一隔离与符号引用链校验（W4A-R2-P1-02）
fn collect_other_remote_tracking_constraints(
    detailed: &DetailedRemotesSnapshot,
    target_remote: &str,
    op_desc: &str,
) -> Result<OtherRemoteTrackingConstraints, AppError> {
    let prefixes: Vec<String> = detailed
        .remotes
        .iter()
        .filter(|r| r.entry.name != target_remote)
        .map(|r| format!("refs/remotes/{}/", r.entry.name))
        .collect();

    let mut dst_patterns: Vec<(String, NormalizedFetchDst)> = Vec::new();
    for (other_remote, specs) in &detailed.fetch_refspecs_by_remote {
        if other_remote == target_remote {
            continue;
        }
        if detailed
            .has_non_utf8_fetch_refspec_by_remote
            .get(other_remote)
            .copied()
            .unwrap_or(false)
        {
            return Err(AppError::invalid_input(format!(
                "其他远端 '{other_remote}' 包含非 UTF-8 fetch refspec，无法确认{op_desc}不会跨远端影响，已保守拒绝执行"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "overlapping_remote_fetch_refspec",
                "remoteName": target_remote,
                "conflictingRemoteName": other_remote,
            })));
        }
        for spec in specs {
            if let Some(normalized_dst) = extract_normalized_positive_fetch_dst(spec) {
                dst_patterns.push((other_remote.clone(), normalized_dst));
            }
        }
    }

    Ok(OtherRemoteTrackingConstraints {
        prefixes,
        dst_patterns,
    })
}

/// 在写锁内收集全部 `refs/remotes/*`（区分直接引用与符号引用，用于命名空间安全检查与写前后精确差值）
pub(super) async fn read_remote_tracking_refs_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<(BTreeSet<String>, Vec<(String, String)>), AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("for-each-ref"),
        OsString::from("--sort=refname"),
        OsString::from("--format=%(refname)%00%(symref)"),
        OsString::from("refs/remotes"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取远端追踪引用列表已取消",
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git for-each-ref refs/remotes",
        ));
    }

    let mut direct_short_refs = BTreeSet::new();
    let mut symrefs = Vec::new();
    for raw_line in out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let Some(sep) = line.iter().position(|&b| b == 0) else {
            continue;
        };
        let full_ref = String::from_utf8_lossy(&line[..sep]).into_owned();
        let sym_target = String::from_utf8_lossy(&line[sep + 1..]).into_owned();
        if !sym_target.is_empty() {
            symrefs.push((full_ref, sym_target));
        } else if let Some(short) = full_ref.strip_prefix("refs/remotes/") {
            direct_short_refs.insert(short.to_string());
        }
    }
    Ok((direct_short_refs, symrefs))
}

/// 校验 Rename / Delete 操作的远端命名空间与 fetch refspec 严格隔离（W4A-R1-P1-02 / W4A-R2-P1-02 / W4A-R4-P0-01）：
/// - 拒绝存在嵌套前缀重叠的远端（如同时配置 `origin` 与 `origin/feature`），防止 Git 原生前缀枚举误移/误删另一远端追踪引用；
/// - Rename 时额外拒绝 `new_name` 与其他远端嵌套重叠，或磁盘已存在 `refs/remotes/<new_name>/*` 残留引用；
/// - 拒绝目标远端配置了指向非 `refs/remotes/<target>/` 的自定义映射，或其他远端映射（含精确/通配/不可证明模式）侵入本远端命名空间；
/// - 经标准只读 Git 逐跳核验目标命名空间内完整符号引用链（天然兼容 `files` 与 `reftable`），拒绝逃逸或跨远端指向。
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_remote_namespace_isolated_for_rename_or_delete(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    detailed: &DetailedRemotesSnapshot,
    target_name: &str,
    rename_new_name: Option<&str>,
    direct_short_refs: &BTreeSet<String>,
    symrefs: &[(String, String)],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let op_desc = if rename_new_name.is_some() {
        "重命名远端"
    } else {
        "删除远端"
    };

    // 1. 检查所有已配置远端名的前缀嵌套重叠
    for other in &detailed.remotes {
        if other.entry.name == target_name {
            continue;
        }
        if remote_names_overlap(target_name, &other.entry.name) {
            return Err(AppError::invalid_input(format!(
                "远端 '{target_name}' 与已配置远端 '{}' 存在嵌套命名空间重叠，{op_desc}可能连带影响另一远端的追踪引用，已拒绝操作",
                other.entry.name
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "overlapping_remote_namespace",
                "remoteName": target_name,
                "conflictingRemoteName": other.entry.name,
            })));
        }
        if let Some(new_name) = rename_new_name {
            if remote_names_overlap(new_name, &other.entry.name) {
                return Err(AppError::invalid_input(format!(
                    "目标远端名称 '{new_name}' 与已配置远端 '{}' 存在嵌套命名空间重叠，重命名可能污染另一远端的追踪引用，已拒绝操作",
                    other.entry.name
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "overlapping_remote_namespace",
                    "remoteName": new_name,
                    "conflictingRemoteName": other.entry.name,
                })));
            }
        }
    }

    // 2. 若为 Rename，检查 `refs/remotes/<new_name>/*` 不得存在残留追踪引用或符号引用
    if let Some(new_name) = rename_new_name {
        let new_short_prefix = format!("{new_name}/");
        let new_full_prefix = format!("refs/remotes/{new_name}/");
        let has_existing_under_new = direct_short_refs
            .iter()
            .any(|s| s.starts_with(&new_short_prefix))
            || symrefs
                .iter()
                .any(|(full, _)| full.starts_with(&new_full_prefix));
        if has_existing_under_new {
            return Err(AppError::invalid_input(format!(
                "目标远端命名空间 'refs/remotes/{new_name}/*' 已存在未归属引用，为防覆盖冲突已拒绝重命名"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "target_remote_namespace_not_empty",
                "targetRemoteName": new_name,
            })));
        }
    }

    // 3. 检查目标远端与全部其他远端的有效 fetch refspec，禁止自定义跨命名空间映射
    if detailed
        .has_non_utf8_fetch_refspec_by_remote
        .get(target_name)
        .copied()
        .unwrap_or(false)
    {
        return Err(AppError::invalid_input(format!(
            "远端 '{target_name}' 的 fetch refspec 包含非 UTF-8 字节，无法确认{op_desc}影响范围，已保守拒绝"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_custom_fetch_refspec",
            "remoteName": target_name,
        })));
    }

    let target_prefix = format!("refs/remotes/{target_name}/");
    let target_specs = detailed
        .fetch_refspecs_by_remote
        .get(target_name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for spec in target_specs {
        if spec.is_empty() || spec.starts_with('^') {
            continue;
        }
        if spec.chars().any(char::is_control) {
            return Err(AppError::invalid_input(format!(
                "远端 '{target_name}' 存在包含控制字符的 fetch refspec，无法无损证明{op_desc}安全边界，已拒绝操作"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_custom_fetch_refspec",
                "remoteName": target_name,
            })));
        }
        let body = spec.strip_prefix('+').unwrap_or(spec);
        let Some((src, dst)) = body.split_once(':') else {
            return Err(AppError::invalid_input(format!(
                "远端 '{target_name}' 存在非标准 fetch refspec（'{}'），无法确认{op_desc}安全边界，已拒绝操作",
                sanitize_diagnostic(spec)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_custom_fetch_refspec",
                "remoteName": target_name,
            })));
        };
        let src_stars = src.matches('*').count();
        let dst_stars = dst.matches('*').count();
        if dst.contains(':')
            || src.is_empty()
            || dst.is_empty()
            || src_stars > 1
            || dst_stars > 1
            || src_stars != dst_stars
        {
            return Err(AppError::invalid_input(format!(
                "远端 '{target_name}' 存在畸形或无法静态证明的 fetch refspec，已拒绝{op_desc}"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_custom_fetch_refspec",
                "remoteName": target_name,
            })));
        }
        let normalized_dst = normalize_fetch_refspec_dst(src, dst);
        if validate_refspec_dst_under_prefix(&normalized_dst, &target_prefix, true).is_err() {
            return Err(AppError::invalid_input(format!(
                "远端 '{target_name}' 的 fetch refspec 映射到专属命名空间之外（'{}'），无法安全证明{op_desc}不影响其他引用，已拒绝操作",
                sanitize_diagnostic(&normalized_dst)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_custom_fetch_refspec",
                "remoteName": target_name,
                "unsafeTarget": sanitize_diagnostic(&normalized_dst),
            })));
        }
    }

    // 4. 检查没有任何其他远端的有效（精确/通配/不可证明）fetch refspec 映射到本远端（或新远端）命名空间内（W4A-R2-P1-02）
    let other_constraints =
        collect_other_remote_tracking_constraints(detailed, target_name, op_desc)?;
    let new_prefix_opt = rename_new_name.map(|n| format!("refs/remotes/{n}/"));
    for (other_remote, normalized_dst) in &other_constraints.dst_patterns {
        if refspec_dst_may_intersect_namespace(normalized_dst, &target_prefix)
            || new_prefix_opt
                .as_deref()
                .is_some_and(|np| refspec_dst_may_intersect_namespace(normalized_dst, np))
        {
            return Err(AppError::invalid_input(format!(
                "其他远端 '{other_remote}' 的 fetch refspec（'{}'）与本次{op_desc}涉及的命名空间重叠，已拒绝操作以防跨远端误伤",
                sanitize_diagnostic(normalized_dst.as_str())
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "overlapping_remote_fetch_refspec",
                "remoteName": target_name,
                "conflictingRemoteName": other_remote,
            })));
        }
    }

    // 5. 经标准只读 Git 逐跳检查目标命名空间下的完整符号引用链（天然兼容 files 与 reftable，W4A-R4-P0-01）
    for (full_ref, sym_target) in symrefs {
        if full_ref.starts_with(&target_prefix) {
            if !sym_target.starts_with(&target_prefix) {
                return Err(AppError::invalid_input(format!(
                    "远端 '{target_name}' 追踪目录内存在指向外部命名空间的符号引用（'{full_ref}' -> '{sym_target}'），已拒绝{op_desc}"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_tracking_symref",
                    "remoteName": target_name,
                })));
            }
            verify_tag_tracking_ref_exclusive_symref_chain_with_git(
                runner,
                ctx,
                full_ref,
                target_name,
                &other_constraints.prefixes,
                &other_constraints.dst_patterns,
                extra_envs,
            )
            .await?;
        }
    }

    Ok(())
}

/// 写锁内严格证明 `git remote prune -- <remote_name>` 的清理范围仅属于目标远端专属追踪分支（W4A-R1-P0-01 / W4A-R2-P1-02 / W4A-R4-P0-01）：
/// - 解析该远端全部有效 `remote.<name>.fetch` refspec；
/// - 凡包含非 `refs/heads/...` 源映射（如 `refs/tags/*:refs/tags/*`）、非 `refs/remotes/<name>/...` 目标映射、
///   与其他已配置远端或嵌套远端重叠、多 `*` 模糊通配、非 UTF-8 字节或符号引用逃逸（兼容 `files` 与 `reftable`），一律拒绝执行。
pub(super) async fn verify_remote_fetch_refspecs_safe_for_prune(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    detailed: &DetailedRemotesSnapshot,
    remote_name: &str,
    symrefs: &[(String, String)],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    if detailed
        .has_non_utf8_fetch_refspec_by_remote
        .get(remote_name)
        .copied()
        .unwrap_or(false)
    {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 的 fetch refspec 包含非 UTF-8 字节，无法证明 Prune 不会误删本地标签或其他引用，已拒绝执行"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_prune_fetch_refspec",
            "remoteName": remote_name,
        })));
    }

    // 1. 嵌套远端前缀重叠检查（如存在 `origin` 与 `origin/feature`，prune `origin` 会覆盖 `refs/remotes/origin/feature/*`）
    for other in &detailed.remotes {
        if other.entry.name != remote_name && remote_names_overlap(remote_name, &other.entry.name) {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 与已配置远端 '{}' 存在嵌套命名空间重叠，Prune 可能误删另一远端的追踪引用，已拒绝执行",
                other.entry.name
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_overlapping_remote",
                "remoteName": remote_name,
                "conflictingRemoteName": other.entry.name,
            })));
        }
    }

    let target_prefix = format!("refs/remotes/{remote_name}/");
    let specs = detailed
        .fetch_refspecs_by_remote
        .get(remote_name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // 2. 逐条验证目标远端全部有效非负 fetch refspec（W4A-R1-P0-01 / W4A-R4-P0-01：空 fetch 不清空前置映射且严禁 Unicode trim）
    for raw_spec in specs {
        if raw_spec.is_empty() {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 包含空的 fetch refspec 项（Git 中不清空前序映射且语义指向 HEAD），无法安全证明 Prune 清理范围，已拒绝执行"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
            })));
        }
        if raw_spec.chars().any(char::is_control) {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 包含带控制字符的 fetch refspec，无法无损证明 Prune 清理范围，已拒绝执行"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
            })));
        }
        if let Some(neg_pat) = raw_spec.strip_prefix('^') {
            if neg_pat.is_empty() || neg_pat.contains(':') {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote_name}' 包含无法安全解析的负向 fetch refspec（'{}'），已拒绝执行 Prune",
                    sanitize_diagnostic(raw_spec)
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_prune_fetch_refspec",
                    "remoteName": remote_name,
                    "refspec": sanitize_diagnostic(raw_spec),
                })));
            }
            continue;
        }
        let body = raw_spec.strip_prefix('+').unwrap_or(raw_spec);
        let Some((src, dst)) = body.split_once(':') else {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 包含缺少目标映射的 fetch refspec（'{}'），无法确认 Prune 清理范围，已拒绝执行",
                sanitize_diagnostic(raw_spec)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
                "refspec": sanitize_diagnostic(raw_spec),
            })));
        };
        if src.is_empty() || dst.is_empty() || dst.contains(':') {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 包含格式异常的 fetch refspec（'{}'），已拒绝执行 Prune",
                sanitize_diagnostic(raw_spec)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
            })));
        }

        let src_stars = src.matches('*').count();
        let dst_stars = dst.matches('*').count();
        if src_stars > 1 || dst_stars > 1 || src_stars != dst_stars {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 的 fetch refspec（'{}'）包含无法安全证明范围的通配符，已拒绝执行 Prune",
                sanitize_diagnostic(raw_spec)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
                "refspec": sanitize_diagnostic(raw_spec),
            })));
        }

        // 源模式必须严格限定在 `refs/heads/` 下（拦截 `refs/tags/*:refs/tags/*`、`refs/*:refs/remotes/...` 等）
        if !src.starts_with("refs/heads/") {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 的 fetch refspec（'{}'）包含非分支命名空间源映射（可能波及标签或其他引用），已拒绝执行 Prune",
                sanitize_diagnostic(raw_spec)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
                "refspec": sanitize_diagnostic(raw_spec),
            })));
        }

        // 目标模式（经 Git 2.40 统一规则规范化）必须严格限定在 `refs/remotes/<remote_name>/` 下（拦截 `refs/tags/*`、`refs/heads/*` 或其他远端）
        let normalized_dst = normalize_fetch_refspec_dst(src, dst);
        if validate_refspec_dst_under_prefix(&normalized_dst, &target_prefix, true).is_err() {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 的 fetch refspec 目标（'{}'）超出该远端专属追踪分支命名空间 '{target_prefix}*'，可能误删本地标签或跨远端引用，已拒绝执行 Prune",
                sanitize_diagnostic(&normalized_dst)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_fetch_refspec",
                "remoteName": remote_name,
                "unsafeTarget": sanitize_diagnostic(&normalized_dst),
            })));
        }
    }

    // 3. 确认没有任何其他远端的规范化有效 fetch refspec 与 `refs/remotes/<remote_name>/` 目标空间重叠（W4A-R2-P1-02）
    let other_constraints =
        collect_other_remote_tracking_constraints(detailed, remote_name, "远端 Prune")?;
    for (other_remote, normalized_dst) in &other_constraints.dst_patterns {
        if refspec_dst_may_intersect_namespace(normalized_dst, &target_prefix) {
            return Err(AppError::invalid_input(format!(
                "其他远端 '{other_remote}' 的 fetch refspec（'{}'）映射到远端 '{remote_name}' 的追踪命名空间内，Prune 可能误删另一远端引用，已拒绝执行",
                sanitize_diagnostic(normalized_dst.as_str())
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_prune_overlapping_refspec",
                "remoteName": remote_name,
                "conflictingRemoteName": other_remote,
            })));
        }
    }

    // 4. 经标准只读 Git 逐跳确认目标追踪目录下不存在逃逸到其他命名空间或其他远端自定义映射的符号引用链或 OS symlink（兼容 files 与 reftable，W4A-R4-P0-01）
    for (full_ref, sym_target) in symrefs {
        if full_ref.starts_with(&target_prefix) {
            if !sym_target.starts_with(&target_prefix) {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote_name}' 追踪目录内存在指向外部命名空间的符号引用（'{full_ref}' -> '{sym_target}'），已拒绝执行 Prune"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_tracking_symref",
                    "remoteName": remote_name,
                })));
            }
            verify_tag_tracking_ref_exclusive_symref_chain_with_git(
                runner,
                ctx,
                full_ref,
                remote_name,
                &other_constraints.prefixes,
                &other_constraints.dst_patterns,
                extra_envs,
            )
            .await?;
        }
    }

    Ok(())
}

/// 唯一定位待编辑的仓库本地配置 URL 条目（W4A-R1-P1-04）：
/// - 优先按 `target_entry_id` 在全源生效条目列表中精确查找，禁止修改非本地（`included`/`global`/`system`/`worktree`）条目；
/// - 未传 `target_entry_id` 时，仅当全源仅 1 条可编辑项或 `expected_url` 在全源条目中**严格唯一命中 1 条**可编辑项时放行；
/// - 两条不同凭据但脱敏后相同的 URL、或 include + local 共存未指明唯一条目时一律拒绝（绝不误替错误项）。
pub(super) fn resolve_editable_remote_url_target<'a>(
    ctx: &WriteContext,
    remote: &'a DetailedRemoteSnapshot,
    is_push: bool,
    target_entry_id: Option<&str>,
    expected_url: Option<&str>,
) -> Result<Option<(usize, &'a DetailedRemoteUrlEntry)>, AppError> {
    let entries = if is_push {
        &remote.push_url_entries
    } else {
        &remote.fetch_url_entries
    };
    let effective_urls = if is_push {
        &remote.raw_effective_push_urls
    } else {
        &remote.raw_effective_fetch_urls
    };
    let kind_label = if is_push { "Push URL" } else { "Fetch URL" };
    let entry_id_field = if is_push {
        "targetPushUrlEntryId"
    } else {
        "targetFetchUrlEntryId"
    };

    // Push URL 当前无显式配置（继承态）：首次设置显式 Push URL，无需已有条目
    if is_push && entries.is_empty() {
        if let Some(target_id) = target_entry_id {
            return Err(AppError::stale_state(
                format!(
                    "远端 '{}' 当前未配置显式 Push URL（处于继承态），指定的 {entry_id_field} ('{target_id}') 已失效",
                    remote.entry.name
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "remote_url_entry_not_found",
                "remoteName": remote.entry.name,
            })));
        }
        return Ok(None);
    }

    if entries.is_empty() {
        return Err(AppError::invalid_input(format!(
            "远端 '{}' 当前未找到可定位的 {kind_label} 配置条目，无法安全替换",
            remote.entry.name
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_url_entry_not_found",
            "remoteName": remote.entry.name,
        })));
    }

    // 路径 A：调用方提供了稳定条目标识 `entry_id`（W4A-R1-P1-04：直接使用主 `.git/config` 物理槽位索引）
    if let Some(target_id) = target_entry_id {
        let mut matched: Vec<(usize, &DetailedRemoteUrlEntry)> = Vec::new();
        for entry in entries {
            if entry.entry_id.eq_ignore_ascii_case(target_id) {
                if !entry.editable {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{}' 所选 {kind_label} 条目来自外部配置层（{}），不支持通过仓库本地配置修改",
                        remote.entry.name, entry.source_scope
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_url_source_not_editable",
                        "remoteName": remote.entry.name,
                        "sourceScope": entry.source_scope,
                    })));
                }
                let Some(phys_idx) = entry.local_physical_index else {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{}' 所选 {kind_label} 条目缺少主配置物理槽位定位，已拒绝修改",
                        remote.entry.name
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "remote_url_entry_not_found",
                        "remoteName": remote.entry.name,
                    })));
                };
                matched.push((phys_idx, entry));
            }
        }
        return match matched.len() {
            1 => Ok(Some(matched[0])),
            0 => Err(AppError::stale_state(
                format!(
                    "远端 '{}' 中未找到指定的 {entry_id_field}，配置快照可能已漂移，请刷新后重试",
                    remote.entry.name
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "remote_url_entry_not_found",
                "remoteName": remote.entry.name,
            }))),
            _ => Err(AppError::invalid_input(format!(
                "远端 '{}' 中 {entry_id_field} 命中多条条目，无法唯一定位",
                remote.entry.name
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "ambiguous_remote_url_target",
                "remoteName": remote.entry.name,
            }))),
        };
    }

    // 路径 B：未提供 `entry_id`，且全源有效配置仅唯一 1 条（仍严格使用其主配置真实物理槽位索引，W4A-R1-P1-04）
    if entries.len() == 1 {
        let only = &entries[0];
        if !only.editable {
            return Err(AppError::invalid_input(format!(
                "远端 '{}' 的唯一 {kind_label} 来自外部配置层（{}），禁止通过仓库本地配置替换",
                remote.entry.name, only.source_scope
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "remote_url_source_not_editable",
                "remoteName": remote.entry.name,
                "sourceScope": only.source_scope,
            })));
        }
        let Some(phys_idx) = only.local_physical_index else {
            return Err(AppError::invalid_input(format!(
                "远端 '{}' 的 {kind_label} 条目缺少主配置物理槽位定位，已拒绝修改",
                remote.entry.name
            )));
        };
        return Ok(Some((phys_idx, only)));
    }

    // 路径 C：多值配置未提供 `entry_id` -> 仅当 `expected_url` 在全源条目中严格唯一命中 1 条且可编辑时才放行
    let Some(expected) = expected_url else {
        return Err(AppError::invalid_input(format!(
            "远端 '{}' 配置了多条 {kind_label}（共 {} 条），请提供 {entry_id_field} 以唯一定位待编辑项",
            remote.entry.name,
            entries.len()
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "ambiguous_remote_url_target",
            "remoteName": remote.entry.name,
            "entryCount": entries.len(),
        })));
    };

    let mut matched: Vec<(Option<usize>, &DetailedRemoteUrlEntry)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let cur_phys_idx = if entry.editable {
            entry.local_physical_index
        } else {
            None
        };
        let effective_match = effective_urls.get(idx).is_some_and(|eff| {
            let (sanitized_eff, _) = sanitize_remote_url_for_display(eff);
            eff == expected || sanitized_eff == expected
        });
        if entry.raw_value == expected || entry.display_url == expected || effective_match {
            matched.push((cur_phys_idx, entry));
        }
    }

    match matched.len() {
        0 => Err(AppError::stale_state(
            format!(
                "远端 '{}' 的 {kind_label} 列表中未找到预期地址，配置可能已漂移",
                remote.entry.name
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_url_entry_not_found",
            "remoteName": remote.entry.name,
        }))),
        1 => {
            let (phys_idx_opt, entry) = matched[0];
            if !entry.editable {
                return Err(AppError::invalid_input(format!(
                    "远端 '{}' 所选 {kind_label} 来自外部配置层（{}），不支持在本地配置中直接修改，已拒绝误改其他本地条目",
                    remote.entry.name, entry.source_scope
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "remote_url_source_not_editable",
                    "remoteName": remote.entry.name,
                    "sourceScope": entry.source_scope,
                })));
            }
            let Some(phys_idx) = phys_idx_opt else {
                return Err(AppError::invalid_input(format!(
                    "远端 '{}' 所选 {kind_label} 缺少主配置物理槽位定位，已拒绝修改",
                    remote.entry.name
                )));
            };
            Ok(Some((phys_idx, entry)))
        }
        count => Err(AppError::invalid_input(format!(
            "远端 '{}' 中预期 {kind_label} 命中了 {count} 条配置项（可能存在脱敏后相同或重复值），无法唯一定位，请改用 {entry_id_field} 指定精确条目",
            remote.entry.name
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "ambiguous_remote_url_target",
            "remoteName": remote.entry.name,
            "matchCount": count,
        }))),
    }
}

/// 严格无损读取仅存在于当前仓库主 `.git/config` 中的多值配置原始字节（`--local --no-includes --get-all --null`），绝不混入 include/global/worktree 且绝不经 `from_utf8_lossy` 丢字节（W4A-R1-P1-06）
pub(super) async fn read_local_only_config_values_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    key: &str,
    extra_envs: &[(OsString, OsString)],
    allow_cancelled_recovery: bool,
) -> Result<Vec<Vec<u8>>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--no-includes"),
        OsString::from("--get-all"),
        OsString::from("--null"),
        OsString::from("--"),
        OsString::from(key),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let cancel_ref = if allow_cancelled_recovery {
        None
    } else {
        ctx.cancel.as_ref()
    };
    let timeout = if allow_cancelled_recovery {
        COMPENSATION_GIT_TIMEOUT
    } else {
        AUX_GIT_TIMEOUT
    };
    let out = runner.run_command(cmd, cancel_ref, Some(timeout)).await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("读取本地配置 '{key}' 已取消"),
            None,
            None,
        ));
    }
    if !out.success {
        if out.status_code == Some(1) && out.stderr_lossy().trim().is_empty() {
            return Ok(Vec::new());
        }
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            &format!("git config --local --no-includes --get-all {key}"),
        ));
    }
    // W4A-R1-P1-04 / P1-06：`git config --get-all --null` 以 `\0` 终止每条值；
    // 仅剥离末尾单个终止 `\0` 后切分并保留无损原始字节，完整保留中间空值重置槽位与非 UTF-8 原始字节
    if out.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let body = out.stdout.strip_suffix(b"\0").unwrap_or(&out.stdout);
    let values = body.split(|&b| b == 0).map(|seg| seg.to_vec()).collect();
    Ok(values)
}

/// 严格无损读取仓库主 `.git/config` 中 `[remote "<name>"]` 节的全部键值条目（保留完整顺序、键名、空值与原始字节，绝不混入 include/global，W4A-R1-P1-06）
pub(super) async fn read_local_only_remote_section_entries_in_write_lock(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    extra_envs: &[(OsString, OsString)],
    allow_cancelled_recovery: bool,
) -> Result<Vec<(String, Option<Vec<u8>>)>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--local"),
        OsString::from("--no-includes"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let cancel_ref = if allow_cancelled_recovery {
        None
    } else {
        ctx.cancel.as_ref()
    };
    let timeout = if allow_cancelled_recovery {
        COMPENSATION_GIT_TIMEOUT
    } else {
        AUX_GIT_TIMEOUT
    };
    let out = runner.run_command(cmd, cancel_ref, Some(timeout)).await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            format!("读取远端 '{remote_name}' 本地配置节已取消"),
            None,
            None,
        ));
    }
    if !out.success {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git config --local --no-includes --list --null",
        ));
    }

    let mut entries = Vec::new();
    let expected_prefix = format!("remote.{remote_name}.");
    for seg in out.stdout.split(|&b| b == 0) {
        if seg.is_empty() {
            continue;
        }
        let (key_bytes, val_opt) = match seg.iter().position(|&b| b == b'\n') {
            Some(pos) => (&seg[..pos], Some(seg[pos + 1..].to_vec())),
            None => (seg, None),
        };
        let key = String::from_utf8_lossy(key_bytes);
        if let Some(var_name) = key.strip_prefix(&expected_prefix) {
            // 仅归属当前远端节的变量（排除子远端如 `remote.origin/sub.url` 当查询 `origin` 时，因前缀已带 `.` 但 subsection 可含 `.` 须确认 var_name 不含 `.`）
            if !var_name.is_empty() && !var_name.contains('.') {
                entries.push((var_name.to_ascii_lowercase(), val_opt));
            }
        }
    }
    Ok(entries)
}

/// 检查 `$GIT_DIR/remotes/<name>` 或 `$GIT_DIR/branches/<name>`（含 `common_dir`）是否存在遗留远端定义文件
fn has_legacy_remote_definition_file(ctx: &WriteContext, remote_name: &str) -> bool {
    let dirs = if ctx.git_dir != ctx.common_dir {
        vec![
            ctx.git_dir.join("remotes"),
            ctx.git_dir.join("branches"),
            ctx.common_dir.join("remotes"),
            ctx.common_dir.join("branches"),
        ]
    } else {
        vec![ctx.common_dir.join("remotes"), ctx.common_dir.join("branches")]
    };
    for dir in dirs {
        let mut p = dir;
        for seg in remote_name.split('/') {
            p.push(seg);
        }
        if std::fs::symlink_metadata(&p).is_ok() {
            return true;
        }
    }
    false
}

/// 校验目标远端的全部配置键及分支关联均完全位于仓库主 `.git/config` 内，防止 Rename/Delete 因 include/global/system 残留旧远端或丢失端点（W4A-R2-P1-01）
pub(super) fn verify_remote_config_local_only_for_rename_or_delete(
    ctx: &WriteContext,
    detailed: &DetailedRemotesSnapshot,
    target_remote: &DetailedRemoteSnapshot,
    rename_new_name: Option<&str>,
) -> Result<(), AppError> {
    let target_name = &target_remote.entry.name;
    let op_desc = if rename_new_name.is_some() {
        "重命名远端"
    } else {
        "删除远端"
    };

    if !target_remote.non_local_config_sources.is_empty() {
        return Err(AppError::invalid_input(format!(
            "远端 '{target_name}' 包含来自外部配置层（{}）的配置项，Git 原生{op_desc}仅修改仓库主配置文件，无法完整迁移或移除外部定义，已拒绝操作",
            target_remote.non_local_config_sources.join("、")
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_config_has_non_local_source",
            "remoteName": target_name,
            "sourceScopes": target_remote.non_local_config_sources,
        })));
    }

    if !target_remote.non_local_branch_association_sources.is_empty() {
        return Err(AppError::invalid_input(format!(
            "存在来自外部配置层（{}）的分支配置指向远端 '{target_name}'，Git 原生{op_desc}无法同步修改外部文件，已拒绝操作",
            target_remote.non_local_branch_association_sources.join("、")
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_branch_config_has_non_local_source",
            "remoteName": target_name,
            "sourceScopes": target_remote.non_local_branch_association_sources,
        })));
    }

    if has_legacy_remote_definition_file(ctx, target_name) {
        return Err(AppError::invalid_input(format!(
            "远端 '{target_name}' 存在遗留 remotes/ 或 branches/ 目录定义文件，无法通过仓库主配置完整{op_desc}，已拒绝操作"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "legacy_remote_file_not_allowed",
            "remoteName": target_name,
        })));
    }

    if let Some(new_name) = rename_new_name {
        if let Some(ext_sources) = detailed
            .non_local_remote_config_sources_by_remote
            .get(new_name)
        {
            if !ext_sources.is_empty() {
                return Err(AppError::invalid_input(format!(
                    "目标远端名称 '{new_name}' 在外部配置层（{}）已存在残留配置项，重命名后可能合并出非预期地址，已拒绝操作",
                    ext_sources.join("、")
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "target_remote_has_non_local_source",
                    "targetRemoteName": new_name,
                    "sourceScopes": ext_sources,
                })));
            }
        }
        if has_legacy_remote_definition_file(ctx, new_name) {
            return Err(AppError::invalid_input(format!(
                "目标远端名称 '{new_name}' 在遗留 remotes/ 或 branches/ 目录中已存在定义文件，已拒绝重命名"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "legacy_remote_file_not_allowed",
                "targetRemoteName": new_name,
            })));
        }
    }

    Ok(())
}

/// 判断错误详情中是否标记了子进程树退出未确认（`exitUnconfirmed == true`，W4A-R5-P1-04）
pub(super) fn error_has_exit_unconfirmed(err: &AppError) -> bool {
    err.details
        .as_ref()
        .and_then(|d| d.get("exitUnconfirmed"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// 受守卫本地写命令失败时的结构化进程执行状态（供 `--unset-all` 等多步重建精确决定是否补偿，W4A-R5-P1-04）
pub(super) struct GuardedWriteFailure {
    pub(super) error: AppError,
    pub(super) spawned: bool,
    pub(super) exit_unconfirmed: bool,
}

/// 在写锁内通过统一 pre-spawn 守卫执行单条本地远端写 Git 命令并返回精确的进程启动与退出确认状态（W4A-R1-P1-16 / W4A-R5-P1-04）
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_local_remote_write_git_guarded_detailed(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    op_label: &str,
    completed_action: &str,
    allow_exit_code_5: bool,
) -> Result<(String, bool), Box<GuardedWriteFailure>> {
    let mut full_args = vec![
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("core.editor=true"),
    ];
    full_args.extend(args.iter().cloned());
    let mut cmd = build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &full_args,
        true,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    )
    .map_err(|error| {
        Box::new(GuardedWriteFailure {
            error,
            spawned: false,
            exit_unconfirmed: false,
        })
    })?;
    cmd.env("LC_ALL", "C").env("LANG", "C");

    let spawned = AtomicBool::new(false);
    let out = runner
        .run_command_tracking_spawn_with_post_spawn(
            cmd,
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
            Some(&spawned),
            || {
                check_cancelled(ctx.cancel.as_ref(), &ctx.operation_id, &format!("{op_label}已取消"))?;
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                acquire_wave3a_spawn_permit(handle, session_token, ctx, op_label)
            },
            || {},
        )
        .await
        .map_err(|err| {
            let did_spawn = spawned.load(Ordering::Acquire);
            let exit_unconfirmed = error_has_exit_unconfirmed(&err);
            let error = enrich_spawned_process_failure_error(
                err,
                &ctx.operation_id,
                op_label,
                completed_action,
                did_spawn,
                None,
            );
            Box::new(GuardedWriteFailure {
                error,
                spawned: did_spawn,
                exit_unconfirmed,
            })
        })?;

    let did_spawn = spawned.load(Ordering::Acquire);
    if out.cancelled {
        return Err(Box::new(GuardedWriteFailure {
            error: build_cancelled_write_error(&ctx.operation_id, op_label, did_spawn),
            spawned: did_spawn,
            exit_unconfirmed: false,
        }));
    }
    if is_abnormal_spawned_write_output(&out) {
        let diag = sanitize_diagnostic(out.stderr_lossy().trim());
        return Err(Box::new(GuardedWriteFailure {
            error: enrich_spawned_abnormal_output_error(
                &out,
                &ctx.operation_id,
                op_label,
                op_label,
                completed_action,
                did_spawn,
                (!diag.is_empty()).then_some(diag),
                None,
            ),
            spawned: did_spawn,
            exit_unconfirmed: false,
        }));
    }
    if !out.success && !(allow_exit_code_5 && out.status_code == Some(5)) {
        return Err(Box::new(GuardedWriteFailure {
            error: classify_git_write_error(&out, &ctx.git_dir, &ctx.operation_id, op_label),
            spawned: did_spawn,
            exit_unconfirmed: false,
        }));
    }
    let combined = format!(
        "{}\n{}",
        out.stderr_lossy().trim(),
        out.stdout_lossy().trim()
    );
    let clean = sanitize_diagnostic(combined.trim());
    Ok((clean, did_spawn))
}

/// 在写锁内通过统一 pre-spawn 守卫执行单条本地远端写 Git 命令（W4A-R1-P1-16）：
/// - 紧邻 `spawn` 前同步复核取消、物理仓库身份、外部 `index.lock` 与 `SessionLaunchPermit`；
/// - 精确跟踪 `spawned` 标志以区分“启动前取消”与“启动后取消/异常退出”。
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_local_remote_write_git_guarded(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    op_label: &str,
    completed_action: &str,
    allow_exit_code_5: bool,
) -> Result<(String, bool), AppError> {
    run_local_remote_write_git_guarded_detailed(
        handle,
        session_token,
        runner,
        ctx,
        args,
        extra_envs,
        op_label,
        completed_action,
        allow_exit_code_5,
    )
    .await
    .map_err(|failure| failure.error)
}

/// 独立收尾控制的本地配置补偿执行器（绝不传入已取消的 `ctx.cancel`，有界短超时；
/// 同时在紧邻 spawn 前复核仓库物理身份、归属、外部 `index.lock` 与活跃会话许可，W4A-R1-P1-06 / P1-16）
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_local_remote_compensation_git(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    args: &[OsString],
    extra_envs: &[(OsString, OsString)],
    op_label: &str,
    allow_exit_code_5: bool,
) -> Result<(), AppError> {
    let mut full_args = vec![
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("core.editor=true"),
    ];
    full_args.extend(args.iter().cloned());
    let mut cmd = build_write_git_command_with_auth_and_envs(
        runner,
        ctx,
        &full_args,
        true,
        AuthMode::BackgroundNonInteractive,
        extra_envs,
    )?;
    cmd.env("LC_ALL", "C").env("LANG", "C");
    // 关键：补偿绝不绑定已取消令牌（允许单次操作取消后安全回滚），
    // 但必须在启动边界复核物理仓库身份、外部 index.lock 与会话启动许可，防止越界写配置（W4A-R1-P1-16）
    let spawned = AtomicBool::new(false);
    let out = runner
        .run_command_tracking_spawn_with_post_spawn(
            cmd,
            None,
            Some(COMPENSATION_GIT_TIMEOUT),
            Some(&spawned),
            || {
                ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
                acquire_wave3a_spawn_permit(handle, session_token, ctx, op_label)
            },
            || {},
        )
        .await?;
    if out.timed_out || out.stream_drain_timed_out || out.status_code.is_none() {
        return Err(AppError::git_error(
            format!("本地配置补偿命令（{op_label}）异常超时或被信号终止"),
            out.status_code,
            Some(sanitize_diagnostic(out.stderr_lossy().trim())),
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    if !out.success && !(allow_exit_code_5 && out.status_code == Some(5)) {
        return Err(classify_git_write_error(
            &out,
            &ctx.git_dir,
            &ctx.operation_id,
            op_label,
        ));
    }
    Ok(())
}

/// 判断全源 URL 配置槽位中是否存在任意外部/include/global/system/worktree 来源（无论出现在本地槽位之前还是之后，W4A-R1-P1-04）：
/// 当重复值必须执行 `--unset-all` + `--add` 整体重建时，清除尾部同名 `[remote]` 段的全部键可能使 Git 删除该尾段并在更早的同名 `[remote]` 段重新追加，
/// 从而越过位于其前的外部 `[include]`（例如空 `pushurl =` 重置项）彻底改变实际推送目的地，因此存在任意外部槽位即须写前拒绝。
pub(super) fn has_any_non_local_url_slot(slots: &[RawRemoteUrlConfigSlot]) -> bool {
    slots.iter().any(|slot| !slot.editable)
}

/// 判断对主 `.git/config` 中某个本地 URL 物理槽位的替换是否无法走原位替换而必须执行 `--unset-all` + `--add` 整体重建（W4A-R1-P1-04）
pub(super) fn url_slot_edit_requires_full_rebuild(
    before_local_values: &[Vec<u8>],
    expected_old_raw: &[u8],
) -> bool {
    before_local_values.len() > 1
        && before_local_values
            .iter()
            .filter(|v| v.as_slice() == expected_old_raw)
            .count()
            > 1
}

/// 判断主 `.git/config` 本地多值配置中是否存在非 UTF-8 原始字节（若需跨平台经 CLI 整体重建则无法无损重写，必须写前拒绝，W4A-R1-P1-06）
pub(super) fn local_url_values_contain_non_utf8(values: &[Vec<u8>]) -> bool {
    values.iter().any(|v| std::str::from_utf8(v).is_err())
}

/// 继承态首次向主 `.git/config` 追加显式 Push URL 前，预检全部外部空 `pushurl=` 重置槽位及其相对位置（W4A-R5-P1-01）：
/// - 在 Git 2.46+（`empty_url_resets_previous == true`）下，位于 `worktree` / `command` 层的空 `pushurl=` 永远在主 `.git/config` 之后生效，
///   必将清空刚追加的显式 Push URL；
/// - 位于 `included` 或其他非严格早于 `local`（非 `system`/`global`）层的空 `pushurl=`，若其后不存在主配置 `editable` 槽位以证明
///   主配置末尾 `[remote "<name>"]` 位于其后，同样无法证明新增显式 Push URL 最终生效；
/// - 无法证明新增值最终生效时，在执行任何写入（包括修改 Fetch URL）之前直接拒绝整个请求，确保零修改。
pub(super) fn verify_first_explicit_push_url_not_cleared_by_external_reset(
    remote: &DetailedRemoteSnapshot,
    empty_url_resets_previous: bool,
) -> Result<(), AppError> {
    if !empty_url_resets_previous {
        return Ok(());
    }
    let mut blocking_scopes: BTreeSet<String> = BTreeSet::new();
    for (idx, slot) in remote.all_push_url_slots.iter().enumerate() {
        if slot.editable || !slot.is_empty_reset {
            continue;
        }
        let scope = slot.scope.as_str();
        if matches!(scope, "worktree" | "command") {
            blocking_scopes.insert(slot.scope.clone());
            continue;
        }
        if !matches!(scope, "system" | "global") {
            let has_later_local_slot = remote.all_push_url_slots[idx + 1..]
                .iter()
                .any(|later| later.editable);
            if !has_later_local_slot {
                blocking_scopes.insert(slot.scope.clone());
            }
        }
    }
    if !blocking_scopes.is_empty() {
        let scopes_vec: Vec<String> = blocking_scopes.into_iter().collect();
        return Err(AppError::invalid_input(format!(
            "远端 '{}' 在后置外部配置层（{}）包含空 pushurl 重置项，在 Git 2.46+ 下会清空向仓库主配置新增的显式 Push URL 导致设置失效，已在修改任何配置前拒绝请求",
            remote.entry.name,
            scopes_vec.join("、")
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "external_trailing_empty_pushurl_blocks_explicit_push_url",
            "remoteName": remote.entry.name,
            "blockingScopes": scopes_vec,
        })));
    }
    Ok(())
}

/// 在启动需要多步补偿的配置编辑前，预先验证从 `planned_after_values` 回滚回 `before_local_values` 时
/// 所有可能写回主 `.git/config` 的原始值均可无损表示为 UTF-8（W4A-R5-P1-05）：
/// 严格镜像 `restore_local_config_values_if_matching` 的恢复分支，避免单值非 UTF-8 Fetch URL 等场景
/// 先执行第一步 `--replace-all` 后才在补偿阶段发现无法无损恢复。
pub(super) fn verify_local_config_rollback_lossless_before_multi_step_write(
    key: &str,
    before_local_values: &[Vec<u8>],
    planned_after_values: &[Vec<u8>],
    operation_id: &str,
) -> Result<(), AppError> {
    if before_local_values.is_empty() {
        return Ok(());
    }
    let make_err = || {
        AppError::invalid_input(format!(
            "本地配置 '{key}' 包含非 UTF-8 原始字节，多步编辑中途失败或取消时无法通过 CLI 无损回滚原值，已在执行任何写入前拒绝请求"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_utf8_remote_url_rollback_not_supported",
            "configKey": key,
            "operationId": operation_id,
        }))
    };

    if before_local_values.len() == 1 && planned_after_values.len() == 1 {
        if std::str::from_utf8(&before_local_values[0]).is_err() {
            return Err(make_err());
        }
        return Ok(());
    }

    if before_local_values.len() == planned_after_values.len() {
        let diff_indices: Vec<usize> = planned_after_values
            .iter()
            .zip(before_local_values.iter())
            .enumerate()
            .filter_map(|(idx, (after, orig))| (after != orig).then_some(idx))
            .collect();
        if diff_indices.is_empty() {
            return Ok(());
        }
        let can_in_place_fixed = diff_indices.len() == 1
            && planned_after_values
                .iter()
                .filter(|v| v.as_slice() == planned_after_values[diff_indices[0]].as_slice())
                .count()
                == 1;
        if can_in_place_fixed {
            let idx = diff_indices[0];
            if std::str::from_utf8(&before_local_values[idx]).is_err()
                || std::str::from_utf8(&planned_after_values[idx]).is_err()
            {
                return Err(make_err());
            }
            return Ok(());
        }
    }

    if local_url_values_contain_non_utf8(before_local_values) {
        return Err(make_err());
    }
    Ok(())
}

/// 严格校验拟通过 `git config` CLI 写入或匹配的原始字节值可无损表示为 UTF-8（绝不用 `from_utf8_lossy` 将非 UTF-8 字节改写为替换字符 U+FFFD，W4A-R1-P1-06）
pub(super) fn require_lossless_utf8_config_value<'a>(
    raw: &'a [u8],
    key: &str,
    operation_id: &str,
) -> Result<&'a str, AppError> {
    std::str::from_utf8(raw).map_err(|_| {
        AppError::invalid_input(format!(
            "本地配置 '{key}' 包含无法通过 CLI 无损重建的非 UTF-8 原始字节，已拒绝有损改写"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "non_utf8_remote_url_rebuild_not_supported",
            "configKey": key,
            "operationId": operation_id,
        }))
    })
}

/// 将指定本地多值配置键精确恢复为写前保存的无损原始字节列表（W4A-R1-P1-06 / P1-16）：
/// - 仅在当前物理原始字节列表已等于原值或匹配本次允许的已知落盘态之一时执行；
/// - **优先采用原位逆向替换**（单条用 `--replace-all`、多条单槽位且新值唯一用 `--fixed-value`），
///   避免删行重添改变主 `.git/config` 与外部 `[include]` 的相对生效顺序；
/// - 严禁以 `from_utf8_lossy` 有损重写非 UTF-8 原始字节；补偿后按原始字节逐项复核主 `.git/config`。
#[allow(clippy::too_many_arguments)]
pub(super) async fn restore_local_config_values_if_matching(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    runner: &ProcessRunner,
    ctx: &WriteContext,
    key: &str,
    allowed_live_states: &[&[Vec<u8>]],
    original_values: &[Vec<u8>],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let current =
        read_local_only_config_values_in_write_lock(runner, ctx, key, extra_envs, true).await?;
    if current == original_values {
        return Ok(());
    }
    if !allowed_live_states.contains(&current.as_slice()) {
        return Err(AppError::stale_state(
            format!("回滚前检测到本地配置 '{key}' 已与本次预期写入态不一致，已中止回滚以防覆盖外部修改"),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    }

    if original_values.is_empty() {
        let unset_args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--unset-all"),
            OsString::from("--"),
            OsString::from(key),
        ];
        run_local_remote_compensation_git(
            handle,
            session_token,
            runner,
            ctx,
            &unset_args,
            extra_envs,
            "git config --local --unset-all (rollback)",
            true,
        )
        .await?;
    } else if current.len() == 1 && original_values.len() == 1 {
        let orig_str =
            require_lossless_utf8_config_value(&original_values[0], key, &ctx.operation_id)?;
        // W4A-R1-P1-06：单条本地配置优先使用原位 `--replace-all` 逆向替换，严禁 `--unset-all` + `--add` 移动行位置
        let replace_args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--replace-all"),
            OsString::from("--"),
            OsString::from(key),
            OsString::from(orig_str),
        ];
        run_local_remote_compensation_git(
            handle,
            session_token,
            runner,
            ctx,
            &replace_args,
            extra_envs,
            "git config --local --replace-all (in-place rollback)",
            false,
        )
        .await?;
    } else if current.len() == original_values.len() {
        let diff_indices: Vec<usize> = current
            .iter()
            .zip(original_values.iter())
            .enumerate()
            .filter_map(|(idx, (cur, orig))| (cur != orig).then_some(idx))
            .collect();
        let can_in_place_fixed = diff_indices.len() == 1
            && current
                .iter()
                .filter(|v| v.as_slice() == current[diff_indices[0]].as_slice())
                .count()
                == 1;
        if can_in_place_fixed {
            let idx = diff_indices[0];
            let orig_str =
                require_lossless_utf8_config_value(&original_values[idx], key, &ctx.operation_id)?;
            let cur_str =
                require_lossless_utf8_config_value(&current[idx], key, &ctx.operation_id)?;
            // W4A-R1-P1-06：多条配置单槽位且当前值唯一，使用 `--fixed-value` 精准原位逆向替换，严格保持与 include 的相对顺序并保真其余非 UTF-8 槽位
            let fixed_args = [
                OsString::from("config"),
                OsString::from("--local"),
                OsString::from("--fixed-value"),
                OsString::from("--"),
                OsString::from(key),
                OsString::from(orig_str),
                OsString::from(cur_str),
            ];
            run_local_remote_compensation_git(
                handle,
                session_token,
                runner,
                ctx,
                &fixed_args,
                extra_envs,
                "git config --local --fixed-value (in-place rollback)",
                false,
            )
            .await?;
        } else {
            // 整体重建前先确保全部原值均可无损写回，绝不先清空后发现非 UTF-8 原始字节
            let orig_strs: Vec<&str> = original_values
                .iter()
                .map(|v| require_lossless_utf8_config_value(v, key, &ctx.operation_id))
                .collect::<Result<Vec<_>, _>>()?;
            let unset_args = [
                OsString::from("config"),
                OsString::from("--local"),
                OsString::from("--unset-all"),
                OsString::from("--"),
                OsString::from(key),
            ];
            run_local_remote_compensation_git(
                handle,
                session_token,
                runner,
                ctx,
                &unset_args,
                extra_envs,
                "git config --local --unset-all (rollback)",
                true,
            )
            .await?;
            for val in orig_strs {
                let add_args = [
                    OsString::from("config"),
                    OsString::from("--local"),
                    OsString::from("--add"),
                    OsString::from("--"),
                    OsString::from(key),
                    OsString::from(val),
                ];
                run_local_remote_compensation_git(
                    handle,
                    session_token,
                    runner,
                    ctx,
                    &add_args,
                    extra_envs,
                    "git config --local --add (rollback)",
                    false,
                )
                .await?;
            }
        }
    } else {
        let orig_strs: Vec<&str> = original_values
            .iter()
            .map(|v| require_lossless_utf8_config_value(v, key, &ctx.operation_id))
            .collect::<Result<Vec<_>, _>>()?;
        let unset_args = [
            OsString::from("config"),
            OsString::from("--local"),
            OsString::from("--unset-all"),
            OsString::from("--"),
            OsString::from(key),
        ];
        run_local_remote_compensation_git(
            handle,
            session_token,
            runner,
            ctx,
            &unset_args,
            extra_envs,
            "git config --local --unset-all (rollback)",
            true,
        )
        .await?;
        for val in orig_strs {
            let add_args = [
                OsString::from("config"),
                OsString::from("--local"),
                OsString::from("--add"),
                OsString::from("--"),
                OsString::from(key),
                OsString::from(val),
            ];
            run_local_remote_compensation_git(
                handle,
                session_token,
                runner,
                ctx,
                &add_args,
                extra_envs,
                "git config --local --add (rollback)",
                false,
            )
            .await?;
        }
    }

    // 补偿后强制按无损原始字节复核主 `.git/config` 物理数组（包含空值重置条目与精确顺序）
    let after =
        read_local_only_config_values_in_write_lock(runner, ctx, key, extra_envs, true).await?;
    if after != original_values {
        return Err(AppError::git_error(
            format!("补偿回滚后复核本地配置 '{key}' 未能完全恢复至写前原值（含空值槽位与原始字节）"),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}

/// 补偿回滚完成后的全源有效配置与完整 URL 原始字节序列终验（W4A-R1-P1-06）：
/// 不仅逐字节核对主 `.git/config` 物理数组，还重新读取带来源的完整槽位原始字节序列与 Git 实测有效 Fetch/Push URL 原始字节序列；
/// 一旦检测到跨配置来源顺序漂移（如 `[A, B]` 变成 `[B, A]`）或非 UTF-8 原始字节变化（如 `<E9>` 变成 `<EF BF BD>`），必须返回 `Err` 阻止谎报 `rollbackSucceeded=true`！
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_remote_url_state_fully_restored_after_rollback(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    url_key: &str,
    pushurl_key: &str,
    before_local_fetch_urls: &[Vec<u8>],
    before_local_push_urls: &[Vec<u8>],
    before_remote: &DetailedRemoteSnapshot,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let after_fetch =
        read_local_only_config_values_in_write_lock(runner, ctx, url_key, extra_envs, true).await?;
    let after_push =
        read_local_only_config_values_in_write_lock(runner, ctx, pushurl_key, extra_envs, true)
            .await?;
    if after_fetch != before_local_fetch_urls || after_push != before_local_push_urls {
        return Err(AppError::git_error(
            format!("远端 '{remote_name}' 补偿后全字段复核发现主配置 Fetch 或 Push 物理原始字节列表未完全恢复"),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }

    let binding = GitRepoBinding::from_write_context(ctx);
    let after_detailed = read_detailed_remotes_snapshot_readonly_for_binding(runner, &binding)
        .await
        .map_err(|err| {
            AppError::git_error(
                format!(
                    "远端 '{remote_name}' 补偿后复读全源有效配置失败，无法证明地址顺序与原始字节已完全恢复：{}",
                    sanitize_diagnostic(&err.message)
                ),
                None,
                None,
                Some(ctx.operation_id.clone()),
                None,
                None,
            )
        })?;
    let Some(after_remote) = after_detailed
        .remotes
        .iter()
        .find(|r| r.entry.name == remote_name)
    else {
        return Err(AppError::git_error(
            format!("远端 '{remote_name}' 补偿后复读未能在有效远端列表中找到目标远端，无法确认恢复成功"),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    };

    if after_remote.all_fetch_url_slots != before_remote.all_fetch_url_slots {
        return Err(AppError::git_error(
            format!(
                "远端 '{remote_name}' 补偿后带来源的 Fetch URL 槽位顺序或原始字节发生漂移，未能完全恢复"
            ),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    if after_remote.all_push_url_slots != before_remote.all_push_url_slots {
        return Err(AppError::git_error(
            format!(
                "远端 '{remote_name}' 补偿后带来源的 Push URL 槽位顺序或原始字节发生漂移，未能完全恢复"
            ),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    if after_remote.raw_effective_fetch_url_bytes != before_remote.raw_effective_fetch_url_bytes {
        return Err(AppError::git_error(
            format!(
                "远端 '{remote_name}' 补偿后实际生效 Fetch URL 原始字节完整序列发生漂移（预期 {} 条，实测 {} 条或顺序/字节已变化），未能完全恢复",
                before_remote.raw_effective_fetch_url_bytes.len(),
                after_remote.raw_effective_fetch_url_bytes.len()
            ),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    if after_remote.raw_effective_push_url_bytes != before_remote.raw_effective_push_url_bytes
        || after_remote.entry.push_url_inherited != before_remote.entry.push_url_inherited
    {
        return Err(AppError::git_error(
            format!(
                "远端 '{remote_name}' 补偿后实际生效 Push URL 原始字节完整序列或继承态发生漂移（预期 {} 条，实测 {} 条或顺序/字节已变化），未能完全恢复",
                before_remote.raw_effective_push_url_bytes.len(),
                after_remote.raw_effective_push_url_bytes.len()
            ),
            None,
            None,
            Some(ctx.operation_id.clone()),
            None,
            None,
        ));
    }
    Ok(())
}

/// 写后完整有效地址原始字节序列与带来源槽位顺序核验（W4A-R1-P1-04 / P1-06）：
/// - 严格使用**写前确认的 `before_url_rewrite_rules`** 及预期配置变化建立独立预期（绝不拿写后规则算预期放过规则漂移或条件 `includeIf` 变更）；
/// - 继承态多 Fetch URL 按 Git `remote.c` 集合级 `pushInsteadOf` 规则核算（部分命中时仅采用命中集合，不拼接未命中 Fetch URL）；
/// - 单独核验 `after_url_rewrite_rules` 相对写前是否存在新增、删除或变更的有效重写规则。
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_post_write_effective_url_sequences(
    remote_name: &str,
    before_remote: &DetailedRemoteSnapshot,
    after_remote: &DetailedRemoteSnapshot,
    before_url_rewrite_rules: &[RawUrlRewriteRule],
    after_url_rewrite_rules: &[RawUrlRewriteRule],
    fetch_edit: Option<(usize, &str)>,
    push_edit: Option<(Option<usize>, &str)>,
    reset_push_inherited: bool,
) -> Vec<String> {
    let mut notes: Vec<String> = Vec::new();

    // 0. 单独核验写后生效的 URL 重写规则集合（insteadOf / pushInsteadOf）是否相对写前发生漂移或被条件 includeIf 改变
    if after_url_rewrite_rules != before_url_rewrite_rules {
        notes.push(format!(
            "写后核对检测到生效的 Git URL 重写规则（insteadOf / pushInsteadOf）相对写前发生变化（写前 {} 条，写后 {} 条，可能因外部配置漂移或条件 includeIf 触发），请核对远端 '{remote_name}' 实际拉取与推送目的地",
            before_url_rewrite_rules.len(),
            after_url_rewrite_rules.len()
        ));
    }

    // 1. Fetch URL 全源槽位、生效条目与实测有效地址完整原始字节序列比对（含写前 insteadOf 精确核算）
    let expected_fetch_raw_entries: Vec<Vec<u8>> = match fetch_edit {
        Some((phys_idx, new_fetch)) => {
            let new_fetch_bytes = new_fetch.as_bytes().to_vec();
            let mut expected_slots = before_remote.all_fetch_url_slots.clone();
            for slot in &mut expected_slots {
                if slot.editable && slot.local_physical_index == Some(phys_idx) {
                    slot.raw_value = new_fetch.to_string();
                    slot.raw_bytes = new_fetch_bytes.clone();
                    slot.is_empty_reset = new_fetch_bytes.is_empty();
                }
            }
            if after_remote.all_fetch_url_slots != expected_slots {
                notes.push(format!(
                    "写后核对远端 '{remote_name}' 带来源的 Fetch URL 全源槽位序列（含外部 include 顺序、空值槽位与原始字节）与预期不一致"
                ));
            }

            let mut expected_entry_tuples: Vec<(bool, String, Vec<u8>)> =
                Vec::with_capacity(before_remote.fetch_url_entries.len());
            for e in &before_remote.fetch_url_entries {
                if e.editable && e.local_physical_index == Some(phys_idx) {
                    expected_entry_tuples.push((
                        e.editable,
                        e.source_scope.clone(),
                        new_fetch_bytes.clone(),
                    ));
                } else {
                    expected_entry_tuples.push((
                        e.editable,
                        e.source_scope.clone(),
                        e.raw_bytes.clone(),
                    ));
                }
            }
            let actual_entry_tuples: Vec<(bool, String, Vec<u8>)> = after_remote
                .fetch_url_entries
                .iter()
                .map(|e| (e.editable, e.source_scope.clone(), e.raw_bytes.clone()))
                .collect();
            if actual_entry_tuples != expected_entry_tuples {
                notes.push(format!(
                    "写后核对远端 '{remote_name}' 生效 Fetch URL 条目完整序列（数量、顺序或未选中条目原始字节）与预期不一致"
                ));
            }

            let expected_raws: Vec<Vec<u8>> = expected_entry_tuples
                .into_iter()
                .map(|(_, _, raw)| raw)
                .collect();
            let expected_effective_fetch: Vec<Vec<u8>> = expected_raws
                .iter()
                .map(|raw| apply_git_url_rewrite_bytes(raw, before_url_rewrite_rules, false))
                .collect();
            if after_remote.raw_effective_fetch_url_bytes != expected_effective_fetch {
                notes.push(format!(
                    "写后核对远端 '{remote_name}' 实际生效 Fetch URL 完整序列（含 insteadOf 重写、顺序与原始字节）与预期不一致（预期 {} 条，实测 {} 条）",
                    expected_effective_fetch.len(),
                    after_remote.raw_effective_fetch_url_bytes.len()
                ));
            }
            expected_raws
        }
        None => {
            if after_remote.all_fetch_url_slots != before_remote.all_fetch_url_slots
                || after_remote.raw_effective_fetch_url_bytes
                    != before_remote.raw_effective_fetch_url_bytes
            {
                notes.push(format!(
                    "未编辑 Fetch URL，但写后观测到远端 '{remote_name}' 实际生效 Fetch URL 序列或槽位顺序发生变化"
                ));
            }
            before_remote
                .fetch_url_entries
                .iter()
                .map(|e| e.raw_bytes.clone())
                .collect()
        }
    };

    // 2. Push URL 全源槽位、生效条目与实测有效地址完整原始字节序列比对（含集合级 pushInsteadOf / insteadOf 与继承语义精确核算）
    if reset_push_inherited {
        let expected_inherited_push = compute_expected_inherited_push_url_bytes(
            &expected_fetch_raw_entries,
            before_url_rewrite_rules,
        );
        if !after_remote.entry.push_url_inherited || !after_remote.push_url_entries.is_empty() {
            notes.push(format!(
                "已清除本地 remote.{remote_name}.pushurl，但存在外部/全局配置仍覆盖 Push URL"
            ));
        } else if after_remote.raw_effective_push_url_bytes != expected_inherited_push {
            notes.push(format!(
                "已恢复 Push URL 继承，但实测生效 Push URL 完整序列（含 pushInsteadOf/insteadOf 重写、顺序与原始字节）与预期不一致（预期 {} 条，实测 {} 条）",
                expected_inherited_push.len(),
                after_remote.raw_effective_push_url_bytes.len()
            ));
        }
    } else if let Some((phys_idx_opt, new_push)) = push_edit {
        let new_push_bytes = new_push.as_bytes().to_vec();
        match phys_idx_opt {
            Some(phys_idx) => {
                let mut expected_slots = before_remote.all_push_url_slots.clone();
                for slot in &mut expected_slots {
                    if slot.editable && slot.local_physical_index == Some(phys_idx) {
                        slot.raw_value = new_push.to_string();
                        slot.raw_bytes = new_push_bytes.clone();
                        slot.is_empty_reset = new_push_bytes.is_empty();
                    }
                }
                if after_remote.all_push_url_slots != expected_slots {
                    notes.push(format!(
                        "写后核对远端 '{remote_name}' 带来源的 Push URL 全源槽位序列（含外部 include 顺序、空值槽位与原始字节）与预期不一致"
                    ));
                }

                let mut expected_entry_tuples: Vec<(bool, String, Vec<u8>)> =
                    Vec::with_capacity(before_remote.push_url_entries.len());
                for e in &before_remote.push_url_entries {
                    if e.editable && e.local_physical_index == Some(phys_idx) {
                        expected_entry_tuples.push((
                            e.editable,
                            e.source_scope.clone(),
                            new_push_bytes.clone(),
                        ));
                    } else {
                        expected_entry_tuples.push((
                            e.editable,
                            e.source_scope.clone(),
                            e.raw_bytes.clone(),
                        ));
                    }
                }
                let actual_entry_tuples: Vec<(bool, String, Vec<u8>)> = after_remote
                    .push_url_entries
                    .iter()
                    .map(|e| (e.editable, e.source_scope.clone(), e.raw_bytes.clone()))
                    .collect();
                if actual_entry_tuples != expected_entry_tuples {
                    notes.push(format!(
                        "写后核对远端 '{remote_name}' 生效 Push URL 条目完整序列（数量、顺序或未选中条目原始字节）与预期不一致"
                    ));
                }

                // Git 对显式 `remote.<name>.pushurl` 仅应用 `insteadOf`（不应用 `pushInsteadOf`）
                let expected_effective_push: Vec<Vec<u8>> = expected_entry_tuples
                    .iter()
                    .map(|(_, _, raw)| {
                        apply_git_url_rewrite_bytes(raw, before_url_rewrite_rules, false)
                    })
                    .collect();
                if after_remote.raw_effective_push_url_bytes != expected_effective_push {
                    notes.push(format!(
                        "写后核对远端 '{remote_name}' 实际生效 Push URL 完整序列（含 insteadOf 重写、顺序与原始字节）与预期不一致（预期 {} 条，实测 {} 条）",
                        expected_effective_push.len(),
                        after_remote.raw_effective_push_url_bytes.len()
                    ));
                }
            }
            None => {
                // 继承态首次添加显式 pushurl：写后必须唯一生效 1 条且经 insteadOf 核算后的有效字节序列严格匹配
                let expected_effective_push = vec![apply_git_url_rewrite_bytes(
                    &new_push_bytes,
                    before_url_rewrite_rules,
                    false,
                )];
                let exact_one = after_remote.push_url_entries.len() == 1
                    && after_remote.push_url_entries[0].editable
                    && after_remote.push_url_entries[0].raw_bytes == new_push_bytes
                    && after_remote.raw_effective_push_url_bytes == expected_effective_push
                    && !after_remote.entry.push_url_inherited;
                if !exact_one {
                    notes.push(format!(
                        "写后核对远端 '{remote_name}' 首次设置的显式 Push URL 完整序列（含 insteadOf 重写与原始字节）与预期不一致（实测 {} 条）",
                        after_remote.raw_effective_push_url_bytes.len()
                    ));
                }
            }
        }
    } else if !before_remote.entry.push_url_inherited {
        if after_remote.all_push_url_slots != before_remote.all_push_url_slots
            || after_remote.raw_effective_push_url_bytes
                != before_remote.raw_effective_push_url_bytes
        {
            notes.push(format!(
                "未编辑显式 Push URL，但写后观测到远端 '{remote_name}' 实际生效 Push URL 序列或槽位顺序发生变化"
            ));
        }
    } else {
        let expected_inherited_push = compute_expected_inherited_push_url_bytes(
            &expected_fetch_raw_entries,
            before_url_rewrite_rules,
        );
        if !after_remote.entry.push_url_inherited
            || after_remote.raw_effective_push_url_bytes != expected_inherited_push
        {
            notes.push(format!(
                "未编辑继承态 Push URL，但写后观测到远端 '{remote_name}' Push URL 继承状态或有效地址完整序列与预期不一致（预期 {} 条，实测 {} 条）",
                expected_inherited_push.len(),
                after_remote.raw_effective_push_url_bytes.len()
            ));
        }
    }

    notes
}
