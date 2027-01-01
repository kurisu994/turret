//! Tags 远端推送/删除安全守卫、跨侧防误删校验、远端只读核验、在途取消对账与标签专属后置收口
//!
//! 覆盖：
//! - W4A-R1-P0-02：校验 `remote.<name>.fetch` 全部有效映射与符号引用链，阻止远端标签删除/推送经 `update_one_tracking_ref()` 同步删除或改写本地标签/分支；
//! - W4A-R1-P0-03：通过已锁定唯一推送端点执行只读 `ls-remote --tags` 核对远端标签对象 OID；
//! - W4A-R1-P1-10：在途取消/超时/进程退出未确认后保留已解析逐项 porcelain 结果、进程启动状态与有界 3 秒远端观测对账；
//!   以及标签专属写锁后置收口，会话换代时保留完整逐项 `refResults` 而绝不混入 `rejectedNonFastForward`。

use super::branch_remote_refspec::{
    extract_normalized_positive_fetch_dst, normalize_fetch_refspec_dst,
    refspec_dst_pattern_matches_ref, NormalizedFetchDst,
};
use super::remotes_guard::remote_names_overlap;
use super::sync_command::{build_sync_git_command, SyncGitExecOutcome};
use super::sync_error::{assemble_sync_diagnostic_output, classify_sync_error};
use super::sync_force_push_target::ForcePushConfigOverrides;
use super::sync_force_push_tracking::{
    probe_symref_one_hop_readonly, verify_tracking_ref_no_os_symlink_sync,
    MAX_SYMREF_CHAIN_DEPTH,
};
use super::sync_progress::SyncFrameEmitter;
use super::tags_porcelain::{
    is_explicit_rejection_summary, push_record_src_matches_expected, OwnedTagPorcelainRecord,
    TagPorcelainStreamParser, TagPorcelainStreamSummary,
};
use super::wave3a_support::{is_valid_hex_oid, merge_sanitized_error_details};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader::{self, read_detailed_remotes_snapshot_readonly_for_binding, GitRepoBinding};
use crate::ipc::{
    sanitize_diagnostic, AppError, ListRefsRequest, RefTreeSnapshot, RepoSnapshot, SyncAuthMode,
    TagPushRefResult,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::time::{Duration, Instant};

/// 在途取消/超时或异常回执后有界只读核验远端标签的超时上限（3 秒）
const POST_INTERRUPTION_TAG_RECONCILE_TIMEOUT: Duration = Duration::from_secs(3);

/// Windows `CreateProcessW` 命令行硬上限（含终止 NUL 字符的 UTF-16 码元总数，W4A-R2-P1-04）
pub(crate) const WINDOWS_CREATE_PROCESS_MAX_CHARS: usize = 32_767;

/// 全平台统一的安全 Git 命令行长度预算（UTF-16 码元），为 Windows `CreateProcessW` 32,767 上限预留充分余量（W4A-R2-P1-04）
pub(crate) const SAFE_GIT_COMMAND_LINE_BUDGET_UTF16: usize = 24_000;

/// 估算单条命令行参数经 Windows `CreateProcessW` 引号与反斜杠转义后的保守 UTF-16 码元开销（含参数间空格）
pub(crate) fn estimate_command_arg_utf16_len(arg: &str) -> usize {
    let utf16_units = arg.encode_utf16().count();
    let special_overhead = arg.chars().filter(|&ch| ch == '"' || ch == '\\').count();
    utf16_units.saturating_add(special_overhead).saturating_add(3)
}

/// 估算 Git 子命令固定前缀（含可执行文件路径保守估算 512 字符 + 全部固定参数 + 512 字符安全余量）的 UTF-16 码元开销
pub(crate) fn estimate_git_command_base_utf16_len(fixed_args: &[OsString]) -> usize {
    let mut total: usize = 1_024;
    for arg in fixed_args {
        total = total.saturating_add(estimate_command_arg_utf16_len(&arg.to_string_lossy()));
    }
    total
}

/// 按平台命令行长度预算将有序参数列表切分为确定性批次（W4A-R2-P1-04）：
/// - 严格保持输入顺序且绝不退回通配符；
/// - 每批 `base_utf16_len + sum(arg_len) <= effective_budget`（绝不超过 Windows 32,767 硬上限）；
/// - 若单项自身加上基础前缀即超 Windows 32,767 硬上限，明确报错拒绝。
pub(crate) fn partition_strings_by_command_line_budget(
    items: &[String],
    base_utf16_len: usize,
    max_budget_utf16: usize,
) -> Result<Vec<Vec<String>>, AppError> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let effective_budget = max_budget_utf16.min(WINDOWS_CREATE_PROCESS_MAX_CHARS.saturating_sub(1));
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_len = base_utf16_len;

    for item in items {
        let item_len = estimate_command_arg_utf16_len(item);
        if base_utf16_len.saturating_add(item_len) >= WINDOWS_CREATE_PROCESS_MAX_CHARS {
            return Err(AppError::invalid_input(format!(
                "单条标签同步参数超出平台命令行长度上限（{} 字符），无法安全启动 Git 进程",
                base_utf16_len.saturating_add(item_len)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "command_line_budget_exceeded",
            })));
        }
        if !current.is_empty() && current_len.saturating_add(item_len) > effective_budget {
            batches.push(std::mem::take(&mut current));
            current_len = base_utf16_len;
        }
        current.push(item.clone());
        current_len = current_len.saturating_add(item_len);
    }

    if !current.is_empty() {
        batches.push(current);
    }
    Ok(batches)
}

/// 按 Git 单 `*` refspec 规则将远端标签规范引用 `canonical_tag_ref`（形如 `refs/tags/<name>`）映射为规范化后的本地回写目标（W4A-R1-P0-02 / W4A-R2-P1-02 / W4A-R4-P0-01）
///
/// 严禁对原始 refspec 执行会裁掉 `U+00A0`（NBSP）等合法引用字符的 Rust `.trim()`；遇控制字符保守拒绝。
pub(crate) fn map_fetch_refspec_to_local_tracking_ref_for_tag(
    raw_spec: &str,
    canonical_tag_ref: &str,
) -> Result<Option<String>, AppError> {
    if raw_spec.is_empty() || raw_spec.starts_with('^') {
        return Ok(None);
    }
    if raw_spec.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "远端 fetch refspec '{}' 包含非法控制字符，无法无损核验本地追踪目标，已保守拒绝远端标签操作",
            sanitize_diagnostic(raw_spec)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_tag_tracking_refspec",
        })));
    }
    let no_plus = raw_spec.strip_prefix('+').unwrap_or(raw_spec);
    let Some((src, dst)) = no_plus.split_once(':') else {
        return Ok(None);
    };
    if src.is_empty() || dst.is_empty() {
        return Ok(None);
    }
    if dst.contains(':') {
        return Err(AppError::invalid_input(format!(
            "远端 fetch refspec '{}' 包含非法多冒号目标，已保守拒绝远端标签操作",
            sanitize_diagnostic(raw_spec)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_tag_tracking_refspec",
            "unsafeTarget": sanitize_diagnostic(dst),
        })));
    }

    let src_stars = src.matches('*').count();
    let dst_stars = dst.matches('*').count();
    if src_stars > 1 || dst_stars > 1 || src_stars != dst_stars {
        return Err(AppError::invalid_input(format!(
            "远端 fetch refspec '{}' 包含无法安全推导的通配符模式，已保守拒绝远端标签操作",
            sanitize_diagnostic(raw_spec)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_tag_tracking_refspec",
            "unsafeTarget": sanitize_diagnostic(dst),
        })));
    }
    // W4A-R2-P1-02：精确映射按 Git get_local_ref() 规范化，通配映射保留原始模式先行展开
    let normalized_dst = normalize_fetch_refspec_dst(src, dst);

    let short_tag = canonical_tag_ref.strip_prefix("refs/tags/");
    let without_refs = canonical_tag_ref.strip_prefix("refs/");

    if src_stars == 0 {
        let matched = src == canonical_tag_ref
            || without_refs.is_some_and(|r| src == r)
            || short_tag.is_some_and(|t| src == t);
        return Ok(matched.then_some(normalized_dst));
    }

    let (src_pre, src_suf) = src.split_once('*').expect("single star in src");
    let (dst_pre, dst_suf) = normalized_dst.split_once('*').expect("single star in dst");

    let candidates = [Some(canonical_tag_ref), without_refs, short_tag];
    for candidate in candidates.into_iter().flatten() {
        if let Some(after_pre) = candidate.strip_prefix(src_pre) {
            if let Some(matched_mid) = after_pre.strip_suffix(src_suf) {
                if src.starts_with("refs/") && candidate != canonical_tag_ref {
                    continue;
                }
                return Ok(Some(format!("{dst_pre}{matched_mid}{dst_suf}")));
            }
        }
    }
    Ok(None)
}

/// 已通过独占性校验的远端标签本地追踪映射集合（供写前与启动前复核使用，W4A-R2-P1-02 / W4A-R4-P0-01）
#[derive(Debug, Clone, Default)]
pub(super) struct SafeTagTrackingTargets {
    pub(super) mapped_tracking_refs: Vec<String>,
    pub(super) other_remote_prefixes: Vec<String>,
    /// 其他已配置远端的规范化有效 fetch refspec 目标模式 `(other_remote_name, normalized_dst_pattern)`
    pub(super) other_remote_dst_patterns: Vec<(String, NormalizedFetchDst)>,
}

/// 经标准只读 Git CLI（`git --no-optional-locks symbolic-ref -q --no-recurse`，`GIT_OPTIONAL_LOCKS=0`）逐跳核验单个远端标签
/// tracking 引用及其完整符号引用链（天然兼容 `files` 与 `reftable` 双引用后端，W4A-R4-P0-01 / W4A-R2-P1-02）：
/// - 每一跳校验路径段合法与无 OS symlink 逃逸；
/// - 每一跳均证明严格位于 `refs/remotes/<remote>/` 下，无循环，且绝不侵入任何其他已配置远端的
///   `refs/remotes/<other>/` 命名空间或其他远端的规范化有效（精确/通配/不可证明）fetch refspec 目标映射；
/// - 无法证明引用归属安全时保守拒绝。
pub(super) async fn verify_tag_tracking_ref_exclusive_symref_chain_with_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    initial_tracking_ref: &str,
    remote: &str,
    other_remote_prefixes: &[String],
    other_remote_dst_patterns: &[(String, NormalizedFetchDst)],
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let own_prefix = format!("refs/remotes/{remote}/");
    let mut current_ref = initial_tracking_ref.to_string();
    let mut visited: HashSet<String> = HashSet::new();

    for _depth in 0..MAX_SYMREF_CHAIN_DEPTH {
        if !current_ref.starts_with(&own_prefix) {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的标签 tracking 符号引用链指向非本远端追踪命名空间（'{}'），可能同步修改其他远端或本地引用，已拒绝执行",
                sanitize_diagnostic(&current_ref)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tag_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                "resolvedTarget": sanitize_diagnostic(&current_ref),
            })));
        }
        if let Some(conflict_prefix) = other_remote_prefixes
            .iter()
            .find(|prefix| current_ref.starts_with(prefix.as_str()))
        {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的标签 tracking 符号引用链（'{}'）落入另一远端命名空间（'{conflict_prefix}*'），可能修改或删除另一远端的本地追踪引用，已拒绝执行",
                sanitize_diagnostic(&current_ref)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "overlapping_remote_tracking_namespace",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                "resolvedTarget": sanitize_diagnostic(&current_ref),
            })));
        }
        if let Some((other_remote, conflict_dst)) = other_remote_dst_patterns
            .iter()
            .find(|(_, dst_pat)| refspec_dst_pattern_matches_ref(dst_pat, &current_ref))
        {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的标签 tracking 符号引用链（'{}'）落入另一远端 '{other_remote}' 的自定义 fetch refspec 目标（'{}'），可能修改或删除另一远端的本地追踪引用，已拒绝执行",
                sanitize_diagnostic(&current_ref),
                sanitize_diagnostic(conflict_dst.as_str()),
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "overlapping_remote_fetch_refspec",
                "remoteName": remote,
                "conflictingRemoteName": other_remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                "resolvedTarget": sanitize_diagnostic(&current_ref),
            })));
        }
        if !visited.insert(current_ref.clone()) {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的标签 tracking 符号引用链存在循环引用（'{}'），无法证明独占性，已拒绝执行",
                sanitize_diagnostic(&current_ref)
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tag_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
            })));
        }

        verify_tracking_ref_no_os_symlink_sync(
            &ctx.git_dir,
            &ctx.common_dir,
            &current_ref,
            initial_tracking_ref,
            remote,
        )?;

        match probe_symref_one_hop_readonly(
            runner,
            ctx,
            &current_ref,
            initial_tracking_ref,
            remote,
            extra_envs,
        )
        .await?
        {
            Some(next) => current_ref = next,
            None => return Ok(()),
        }
    }

    Err(AppError::invalid_input(format!(
        "远端 '{remote}' 的标签 tracking 符号引用链超过安全深度上限，无法证明独占性，已拒绝执行"
    ))
    .with_sanitized_details(serde_json::json!({
        "reason": "unsafe_remote_tag_tracking_symref",
        "remoteName": remote,
        "trackingRef": sanitize_diagnostic(initial_tracking_ref),
    })))
}

/// 校验远端标签推送或远端标签删除期间，Git `update_one_tracking_ref()` 绝不会同步删除或覆写本地标签、本地分支或**另一远端的本地追踪引用**（W4A-R1-P0-01 / W4A-R1-P0-02 / W4A-R2-P1-02）：
/// - 读取全仓远端列表与全部 `remote.<name>.fetch` 有效配置（严格保留空 fetch 前序映射，绝不按 URL 重置语义清空）；
/// - 凡任一非负 fetch refspec 将本次涉及的任意 `refs/tags/<name>` 映射到 `refs/remotes/<remote>/` 之外，或落入其他已配置远端命名空间（如 `origin` 与 `origin/tags` 共用 `refs/remotes/origin/tags/*`），或与其他远端的有效 fetch refspec 目标重叠，立即拒绝；
/// - 若存在安全且独占的映射路径，递归核验符号引用链与 OS symlink 并返回给临写前零 await 复核。
pub(super) async fn verify_remote_fetch_refspecs_safe_for_tag_sync(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote: &str,
    canonical_tag_refs: &[String],
    extra_envs: &[(OsString, OsString)],
) -> Result<SafeTagTrackingTargets, AppError> {
    let key = format!("remote.{remote}.fetch");
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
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
            "校验远端 fetch refspec 标签安全性已取消",
            None,
            None,
        ));
    }

    let mut effective_specs: Vec<String> = Vec::new();
    if out.success {
        // W4A-R4-P0-01：`config --null --get-all` 以 NUL 分隔每条值，仅剥离尾随单个终止 NUL 后原样保留配置值，
        // 严禁调用 `.trim()` 裁掉 `U+00A0`（NBSP）等 Git 合法引用字符；遇控制字符保守拒绝。
        let body = out.stdout.strip_suffix(b"\0").unwrap_or(&out.stdout);
        for raw_spec in body.split(|&b| b == 0) {
            if raw_spec.is_empty() {
                // W4A-R1-P0-01：Git 中空 `remote.<name>.fetch =` 绝不清空先前累积的 refspec！保留全部非空映射
                continue;
            }
            let spec_str = std::str::from_utf8(raw_spec).map_err(|_| {
                AppError::invalid_input(format!(
                    "远端 '{remote}' 的 fetch refspec 包含非 UTF-8 字节，无法证明不会同步修改或删除本地标签，已拒绝操作"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_tag_tracking_refspec",
                    "remoteName": remote,
                }))
            })?;
            if spec_str.chars().any(char::is_control) {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote}' 的 fetch refspec 包含非法控制字符，无法无损证明本地追踪映射安全，已拒绝操作"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_tag_tracking_refspec",
                    "remoteName": remote,
                })));
            }
            effective_specs.push(spec_str.to_string());
        }
    } else if !(out.status_code == Some(1) && out.stderr_lossy().trim().is_empty()) {
        return Err(AppError::invalid_input(format!(
            "无法读取远端 '{remote}' 的 fetch refspec 配置，无法证明本地标签与分支不受影响，已拒绝执行"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unreadable_remote_fetch_refspec",
            "remoteName": remote,
        })));
    }

    let safe_remote_prefix = format!("refs/remotes/{remote}/");
    let mut mapped_tracking_refs: BTreeSet<String> = BTreeSet::new();

    for spec in &effective_specs {
        if spec.starts_with('^') {
            continue;
        }
        // 首先从模式级别拦截任意映射到 `refs/tags/`、`refs/heads/`、非 `refs/remotes/` 或通配符畸形的危险回写目标（经精确/通配区分规则规范化，严禁 trim）
        let no_plus = spec.strip_prefix('+').unwrap_or(spec);
        if let Some((src, dst)) = no_plus.split_once(':') {
            if !dst.is_empty() {
                let src_stars = src.matches('*').count();
                let dst_stars = dst.matches('*').count();
                if dst.contains(':')
                    || src.is_empty()
                    || src_stars > 1
                    || dst_stars > 1
                    || src_stars != dst_stars
                {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{remote}' 配置了无法静态证明安全的 fetch refspec（'{}'），远端标签操作可能同步修改或删除本地引用，已保守拒绝执行",
                        sanitize_diagnostic(spec)
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "unsafe_remote_tag_tracking_refspec",
                        "remoteName": remote,
                        "refspec": sanitize_diagnostic(spec),
                        "unsafeTarget": sanitize_diagnostic(dst),
                    })));
                }
                let normalized_dst = normalize_fetch_refspec_dst(src, dst);
                if normalized_dst.starts_with("refs/tags/")
                    || normalized_dst == "refs/tags"
                    || normalized_dst.starts_with("refs/heads/")
                    || normalized_dst == "refs/heads"
                    || !normalized_dst.starts_with("refs/remotes/")
                {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{remote}' 配置了会回写本地命名空间的 fetch refspec（'{}'），远端标签操作可能同步修改或删除本地标签/分支，已拒绝执行",
                        sanitize_diagnostic(spec)
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "unsafe_remote_tag_tracking_refspec",
                        "remoteName": remote,
                        "refspec": sanitize_diagnostic(spec),
                        "unsafeTarget": sanitize_diagnostic(&normalized_dst),
                    })));
                }
            }
        }

        for canonical_tag_ref in canonical_tag_refs {
            if let Some(mapped_dst) =
                map_fetch_refspec_to_local_tracking_ref_for_tag(spec, canonical_tag_ref)?
            {
                if !mapped_dst.starts_with(&safe_remote_prefix)
                    || mapped_dst
                        .split('/')
                        .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\'))
                {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{remote}' 的 fetch refspec 会将 '{canonical_tag_ref}' 映射到非专属追踪路径（'{}'），可能同步删除或覆盖本地标签/其他远端引用，已拒绝执行",
                        sanitize_diagnostic(&mapped_dst)
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "unsafe_remote_tag_tracking_refspec",
                        "remoteName": remote,
                        "tagRef": canonical_tag_ref,
                        "unsafeTarget": sanitize_diagnostic(&mapped_dst),
                    })));
                }
                mapped_tracking_refs.insert(mapped_dst);
            }
        }
    }

    // W4A-R2-P1-02 / W4A-R4-P0-01：一旦存在将被 Git `update_one_tracking_ref()` 触碰的本地 tracking 路径，
    // 必须进一步核验该路径及其完整符号引用链由目标远端 `remote` 独占，绝不侵入任何其他已配置远端的命名空间或其他远端的规范化 fetch refspec 目标！
    let mut other_remote_prefixes: Vec<String> = Vec::new();
    let mut other_remote_dst_patterns: Vec<(String, NormalizedFetchDst)> = Vec::new();
    if !mapped_tracking_refs.is_empty() {
        let binding = GitRepoBinding::from_write_context(ctx);
        let detailed =
            read_detailed_remotes_snapshot_readonly_for_binding(runner, &binding).await?;

        for other in &detailed.remotes {
            if other.entry.name != remote {
                other_remote_prefixes.push(format!("refs/remotes/{}/", other.entry.name));
            }
        }

        for (other_remote, other_specs) in &detailed.fetch_refspecs_by_remote {
            if other_remote == remote {
                continue;
            }
            if detailed
                .has_non_utf8_fetch_refspec_by_remote
                .get(other_remote)
                .copied()
                .unwrap_or(false)
            {
                return Err(AppError::invalid_input(format!(
                    "其他远端 '{other_remote}' 包含非 UTF-8 fetch refspec，无法证明标签追踪映射不与其冲突，已保守拒绝执行"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "overlapping_remote_fetch_refspec",
                    "remoteName": remote,
                    "conflictingRemoteName": other_remote,
                })));
            }
            for other_spec in other_specs {
                if let Some(normalized_dst) = extract_normalized_positive_fetch_dst(other_spec) {
                    other_remote_dst_patterns.push((other_remote.clone(), normalized_dst));
                }
            }
        }

        for tracking_ref in &mapped_tracking_refs {
            for other in &detailed.remotes {
                if other.entry.name == remote {
                    continue;
                }
                let other_prefix = format!("refs/remotes/{}/", other.entry.name);
                if tracking_ref.starts_with(&other_prefix)
                    || (remote_names_overlap(remote, &other.entry.name)
                        && tracking_ref.starts_with(&other_prefix))
                {
                    return Err(AppError::invalid_input(format!(
                        "远端 '{remote}' 的标签追踪映射（'{}'）落入另一已配置远端 '{}' 的追踪命名空间（'{other_prefix}*'），标签同步可能同步改写或删除另一远端的本地追踪引用，已拒绝执行",
                        sanitize_diagnostic(tracking_ref),
                        other.entry.name
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "overlapping_remote_tracking_namespace",
                        "remoteName": remote,
                        "conflictingRemoteName": other.entry.name,
                        "unsafeTarget": sanitize_diagnostic(tracking_ref),
                    })));
                }
            }

            if let Some((other_remote, normalized_dst)) = other_remote_dst_patterns
                .iter()
                .find(|(_, dst_pat)| refspec_dst_pattern_matches_ref(dst_pat, tracking_ref))
            {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote}' 的标签追踪映射（'{}'）与其他远端 '{other_remote}' 的有效 fetch refspec 目标（'{}'）重叠，可能改写或删除另一远端的本地追踪引用，已拒绝执行",
                    sanitize_diagnostic(tracking_ref),
                    sanitize_diagnostic(normalized_dst.as_str()),
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "overlapping_remote_fetch_refspec",
                    "remoteName": remote,
                    "conflictingRemoteName": other_remote,
                    "unsafeTarget": sanitize_diagnostic(tracking_ref),
                })));
            }
        }
    }

    let tracking_list: Vec<String> = mapped_tracking_refs.into_iter().collect();
    for tracking_ref in &tracking_list {
        verify_tag_tracking_ref_exclusive_symref_chain_with_git(
            runner,
            ctx,
            tracking_ref,
            remote,
            &other_remote_prefixes,
            &other_remote_dst_patterns,
            extra_envs,
        )
        .await?;
    }

    Ok(SafeTagTrackingTargets {
        mapped_tracking_refs: tracking_list,
        other_remote_prefixes,
        other_remote_dst_patterns,
    })
}

/// 按命令行长度预算分批执行只读 `git ls-remote --tags -- <locked_push_url> <refs...>`（W4A-R2-P1-04 / W4A-R2-P1-05）：
/// 返回 `remote_ref -> (direct_object_oid, optional_peeled_target_oid)` 精确映射，全平台兼容 Windows 32,767 字符上限。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn read_remote_tags_with_peeled_via_ls_remote_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    locked_push_url: &str,
    canonical_tag_refs: &[String],
    auth_mode: SyncAuthMode,
    cancel: Option<&crate::env_fix::CancellationToken>,
    timeout: Duration,
    extra_envs: &[(OsString, OsString)],
    budget_override: Option<usize>,
) -> Result<BTreeMap<String, (String, Option<String>)>, AppError> {
    let base_fixed_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("ls-remote"),
        OsString::from("--tags"),
        OsString::from("--"),
        OsString::from(locked_push_url),
    ];
    let base_utf16_len = estimate_git_command_base_utf16_len(&base_fixed_args);
    let effective_budget = budget_override.unwrap_or(SAFE_GIT_COMMAND_LINE_BUDGET_UTF16);
    let batches = if canonical_tag_refs.is_empty() {
        vec![Vec::new()]
    } else {
        partition_strings_by_command_line_budget(
            canonical_tag_refs,
            base_utf16_len,
            effective_budget,
        )?
    };

    let deadline = Instant::now() + timeout;
    let mut direct_map: BTreeMap<String, String> = BTreeMap::new();
    let mut peeled_map: BTreeMap<String, String> = BTreeMap::new();

    for batch in batches {
        let now = Instant::now();
        if now >= deadline {
            return Err(AppError::git_error(
                "分批只读核验远端标签状态（git ls-remote --tags）超时",
                None,
                None,
                Some(ctx.operation_id.clone()),
                None,
                None,
            ));
        }
        let remaining = deadline.saturating_duration_since(now);
        let mut args = Vec::with_capacity(base_fixed_args.len() + batch.len());
        args.extend(base_fixed_args.iter().cloned());
        for r in &batch {
            args.push(OsString::from(r));
        }

        let mut cmd = build_sync_git_command(runner, ctx, &args, auth_mode, true, extra_envs)?;
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
        let out = runner.run_command(cmd, cancel, Some(remaining)).await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "只读核验远端标签状态已取消",
                None,
                None,
            ));
        }
        if !out.success {
            let clean_stderr = sanitize_diagnostic(out.stderr_lossy().trim());
            let lower = clean_stderr.to_ascii_lowercase();
            if lower.contains("authentication failed")
                || lower.contains("could not read username")
                || lower.contains("could not read password")
                || lower.contains("terminal prompts disabled")
                || lower.contains("permission denied (publickey")
            {
                return Err(AppError::auth_failed(
                    format!("查询远端标签状态认证失败：{clean_stderr}"),
                    Some(clean_stderr),
                ));
            }
            return Err(AppError::git_error(
                format!("查询远端标签状态（git ls-remote --tags）失败：{clean_stderr}"),
                out.status_code,
                Some(clean_stderr),
                Some(ctx.operation_id.clone()),
                None,
                None,
            ));
        }

        // W4A-R4-P0-01 / W4A-R5-P1-02：按原始字节精确切分 `<oid>\t<refname>`，
        // 严禁对 refname 做 Unicode `.trim()` 或经 `from_utf8_lossy` 混淆非 UTF-8 远端引用
        for raw_line in out.stdout.split(|&b| b == b'\n') {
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
            let Ok(ref_name) = std::str::from_utf8(ref_bytes) else {
                continue;
            };
            if let Some(base_ref) = ref_name.strip_suffix("^{}") {
                peeled_map.insert(base_ref.to_string(), oid);
            } else {
                direct_map.insert(ref_name.to_string(), oid);
            }
        }
    }

    let mut result = BTreeMap::new();
    for (ref_name, direct_oid) in direct_map {
        let peeled = peeled_map.remove(&ref_name);
        result.insert(ref_name, (direct_oid, peeled));
    }
    Ok(result)
}

/// 写前按命令行长度预算分批只读查询已锁定推送端点上的目标标签及 Git `count_refspec_match()` 全部可能匹配的候选引用（W4A-R5-P0-01）：
/// - 不加 `--tags`，显式查询每个 `refs/tags/<name>`（`ls-remote` 尾匹配自动覆盖 `refs/heads/refs/tags/<name>`、`refs/remotes/refs/tags/<name>`、`refs/tags/refs/tags/<name>`、`refs/refs/tags/<name>` 及一切 `refs/<any>/refs/tags/<name>` 弱匹配）与 `refs/remotes/refs/tags/<name>/HEAD`；
/// - 只要远端存在任意非预期候选引用（即使 `refs/tags/<name>` 尚不存在或已存在），无法证明 Git 最终仅更新预期 `refs/tags/<name>` 时在写前明确拒绝，彻底防止轻量/附注标签推送意外快进远端分支或其他引用。
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_remote_tag_push_targets_unambiguous_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    locked_push_url: &str,
    canonical_tag_refs: &[String],
    auth_mode: SyncAuthMode,
    cancel: Option<&crate::env_fix::CancellationToken>,
    timeout: Duration,
    extra_envs: &[(OsString, OsString)],
    budget_override: Option<usize>,
) -> Result<(), AppError> {
    if canonical_tag_refs.is_empty() {
        return Ok(());
    }

    let mut query_patterns: Vec<String> = Vec::with_capacity(canonical_tag_refs.len() * 2);
    for canonical_ref in canonical_tag_refs {
        query_patterns.push(canonical_ref.clone());
        query_patterns.push(format!("refs/remotes/{canonical_ref}/HEAD"));
    }

    let base_fixed_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("ls-remote"),
        OsString::from("--"),
        OsString::from(locked_push_url),
    ];
    let base_utf16_len = estimate_git_command_base_utf16_len(&base_fixed_args);
    let effective_budget = budget_override.unwrap_or(SAFE_GIT_COMMAND_LINE_BUDGET_UTF16);
    let batches =
        partition_strings_by_command_line_budget(&query_patterns, base_utf16_len, effective_budget)?;

    let deadline = Instant::now() + timeout;
    let mut observed_remote_refs: BTreeSet<Vec<u8>> = BTreeSet::new();

    for batch in batches {
        let now = Instant::now();
        if now >= deadline {
            return Err(AppError::git_error(
                "推送标签前分批只读核验远端候选引用（git ls-remote）超时",
                None,
                None,
                Some(ctx.operation_id.clone()),
                None,
                None,
            ));
        }
        let remaining = deadline.saturating_duration_since(now);
        let mut args = Vec::with_capacity(base_fixed_args.len() + batch.len());
        args.extend(base_fixed_args.iter().cloned());
        for pat in &batch {
            args.push(OsString::from(pat));
        }

        let mut cmd = build_sync_git_command(runner, ctx, &args, auth_mode, true, extra_envs)?;
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
        cmd.env("GIT_NO_LAZY_FETCH", "1");
        let out = runner.run_command(cmd, cancel, Some(remaining)).await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "推送标签前核验远端候选引用已取消",
                None,
                None,
            ));
        }
        if !out.success {
            let clean_stderr = sanitize_diagnostic(out.stderr_lossy().trim());
            let lower = clean_stderr.to_ascii_lowercase();
            if lower.contains("authentication failed")
                || lower.contains("could not read username")
                || lower.contains("could not read password")
                || lower.contains("terminal prompts disabled")
                || lower.contains("permission denied (publickey")
            {
                return Err(AppError::auth_failed(
                    format!("推送前查询远端 '{remote_name}' 引用认证失败：{clean_stderr}"),
                    Some(clean_stderr),
                ));
            }
            return Err(AppError::git_error(
                format!(
                    "推送前查询远端 '{remote_name}' 候选引用（git ls-remote）失败：{clean_stderr}"
                ),
                out.status_code,
                Some(clean_stderr),
                Some(ctx.operation_id.clone()),
                None,
                None,
            ));
        }

        for raw_line in out.stdout.split(|&b| b == b'\n') {
            let clean = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            let Some(tab_pos) = clean.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let oid_bytes = &clean[..tab_pos];
            let ref_bytes = &clean[tab_pos + 1..];
            let Ok(oid_str) = std::str::from_utf8(oid_bytes) else {
                continue;
            };
            if !is_valid_hex_oid(&oid_str.trim().to_ascii_lowercase()) {
                continue;
            }
            if ref_bytes.ends_with(b"^{}") {
                continue;
            }
            observed_remote_refs.insert(ref_bytes.to_vec());
        }
    }

    for canonical_ref in canonical_tag_refs {
        let canonical_bytes = canonical_ref.as_bytes();
        let slash_suffix = format!("/{canonical_ref}");
        let slash_suffix_bytes = slash_suffix.as_bytes();
        let remotes_head = format!("refs/remotes/{canonical_ref}/HEAD");
        let remotes_head_bytes = remotes_head.as_bytes();

        let conflicts: Vec<String> = observed_remote_refs
            .iter()
            .filter(|obs| {
                obs.as_slice() != canonical_bytes
                    && (obs.ends_with(slash_suffix_bytes) || obs.as_slice() == remotes_head_bytes)
            })
            .map(|obs| sanitize_diagnostic(&String::from_utf8_lossy(obs)))
            .collect();

        if !conflicts.is_empty() {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 存在可被目标 '{canonical_ref}' 匹配的其他引用（{}），Git 推送可能意外更新远端分支或非目标引用而非标签 '{canonical_ref}'，已拒绝推送",
                conflicts.join("、")
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "ambiguous_remote_tag_push_target",
                "remoteName": remote_name,
                "targetTagRef": canonical_ref,
                "conflictingRemoteRefs": conflicts,
                "autoRetryAllowed": false,
            })));
        }
    }

    Ok(())
}

/// 推送侧无写预检 stdout 采集上限（4 MiB，单批命令行受 24 KiB 预算约束，远小于此上限）
const DRY_RUN_PORCELAIN_MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;

/// 校验 `git push --dry-run --porcelain` 原始输出是否以完整 `Done` 尾行结束（防半截输出或协议异常）
fn dry_run_porcelain_has_done_trailer(stdout: &[u8]) -> bool {
    for raw_line in stdout.split(|&b| b == b'\n').rev() {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        return line == b"Done";
    }
    false
}

/// 构造单个批次推送侧无写预检（`git push --dry-run --no-verify --porcelain`）固定参数前缀，
/// 供命令行长度预算计算与实际预检命令共用（W4A-R5-P0-01）
pub(super) fn build_dry_run_tag_push_fixed_args(
    remote_name: &str,
    config_overrides: &ForcePushConfigOverrides,
) -> Vec<OsString> {
    let mut args = Vec::with_capacity(config_overrides.cli_config_args.len() + 8);
    args.extend(config_overrides.cli_config_args.iter().cloned());
    args.push(OsString::from("push"));
    args.push(OsString::from("--dry-run"));
    args.push(OsString::from("--no-verify"));
    args.push(OsString::from("--no-follow-tags"));
    args.push(OsString::from("--no-recurse-submodules"));
    args.push(OsString::from("--porcelain"));
    args.push(OsString::from("--"));
    args.push(OsString::from(remote_name));
    args
}

/// 在每个实际推送批次启动前，使用与正式推送完全相同的锁定推送端点覆盖与冻结 refspec，
/// 通过推送侧无写预检（`git push --dry-run --no-verify --no-follow-tags --no-recurse-submodules --porcelain`）
/// 严格核对 Git 在 `receive-pack` 侧解析出的完整目的引用集合（W4A-R5-P0-01）：
/// - 覆盖 `uploadpack.hideRefs` 仅影响读取侧而推送侧仍暴露冲突分支/候选引用的可见性差异；
/// - 覆盖多批次推送中批次间远端候选引用变化；
/// - 要求输出流完整且以 `Done` 收尾、无任何预期外目的引用、每个预期 `refs/tags/<name>` 恰好解析 1 条匹配源对象的记录；
/// - 合法远端已存在拒绝（`!` + `[rejected]` 精确指向预期 `refs/tags/<name>`）放行给正式推送以保留逐 ref 局部拒绝回执；
/// - 任何目标偏移、多匹配歧义或无法确认目标的情形均拒绝启动该批次。
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_batch_tag_push_targets_via_dry_run_porcelain(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    batch_refspecs: &[String],
    batch_expected_targets: &BTreeMap<String, (String, String, String)>,
    config_overrides: &ForcePushConfigOverrides,
    auth_mode: SyncAuthMode,
    cancel: Option<&crate::env_fix::CancellationToken>,
    timeout: Duration,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    if batch_expected_targets.is_empty() {
        return Ok(());
    }

    let mut args = build_dry_run_tag_push_fixed_args(remote_name, config_overrides);
    for spec in batch_refspecs {
        args.push(OsString::from(spec));
    }

    let mut cmd = build_sync_git_command(runner, ctx, &args, auth_mode, true, extra_envs)?;
    config_overrides.apply_envs_to_command(&mut cmd);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_NO_LAZY_FETCH", "1");

    let bounded = runner
        .run_command_with_stdout_limit(cmd, cancel, Some(timeout), DRY_RUN_PORCELAIN_MAX_STDOUT_BYTES)
        .await?;
    let out = &bounded.output;

    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "推送标签批次前干跑目标核验已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out || out.status_code.is_none() {
        let clean_stderr = sanitize_diagnostic(out.stderr_lossy().trim());
        return Err(AppError::git_error(
            format!(
                "推送批次前干跑核验远端 '{remote_name}' 推送目标超时或异常终止，无法确认推送目标，已拒绝启动该批次"
            ),
            out.status_code,
            (!clean_stderr.is_empty()).then_some(clean_stderr),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dry_run_target_unconfirmed",
            "remoteName": remote_name,
            "verificationSource": "push_dry_run_porcelain",
            "autoRetryAllowed": false,
        })));
    }

    let mut parser =
        TagPorcelainStreamParser::with_max_records(batch_expected_targets.len().saturating_add(128));
    parser.push_bytes(&out.stdout);
    let summary = parser.finish();
    let clean_stderr = sanitize_diagnostic(out.stderr_lossy().trim());
    let lower_stderr = clean_stderr.to_ascii_lowercase();

    if summary.is_protocol_incomplete(bounded.stdout_limit_reached) {
        return Err(AppError::git_error(
            format!(
                "推送批次前干跑核验远端 '{remote_name}' 返回了不完整或异常的 porcelain 输出，无法确认推送目标，已拒绝启动该批次"
            ),
            out.status_code,
            (!clean_stderr.is_empty()).then_some(clean_stderr),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dry_run_target_unconfirmed",
            "remoteName": remote_name,
            "verificationSource": "push_dry_run_porcelain",
            "autoRetryAllowed": false,
        })));
    }

    if summary.records.is_empty() {
        if lower_stderr.contains("authentication failed")
            || lower_stderr.contains("could not read username")
            || lower_stderr.contains("could not read password")
            || lower_stderr.contains("terminal prompts disabled")
            || lower_stderr.contains("permission denied (publickey")
        {
            return Err(AppError::auth_failed(
                format!("推送批次前干跑核验远端 '{remote_name}' 认证失败：{clean_stderr}"),
                Some(clean_stderr),
            ));
        }
        if lower_stderr.contains("matches more than one")
            || lower_stderr.contains("dst refspec")
            || lower_stderr.contains("ambiguous")
        {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote_name}' 在推送侧存在歧义目标引用（{clean_stderr}），无法确认仅更新预期标签，已拒绝启动该批次"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "ambiguous_remote_tag_push_target",
                "remoteName": remote_name,
                "verificationSource": "push_dry_run_porcelain",
                "autoRetryAllowed": false,
            })));
        }
        return Err(AppError::git_error(
            format!(
                "推送批次前干跑核验远端 '{remote_name}' 未返回任何目标引用回执，无法确认推送目标，已拒绝启动该批次：{clean_stderr}"
            ),
            out.status_code,
            (!clean_stderr.is_empty()).then_some(clean_stderr),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dry_run_target_unconfirmed",
            "remoteName": remote_name,
            "verificationSource": "push_dry_run_porcelain",
            "autoRetryAllowed": false,
        })));
    }

    if !dry_run_porcelain_has_done_trailer(&out.stdout) {
        return Err(AppError::git_error(
            format!(
                "推送批次前干跑核验远端 '{remote_name}' 缺少完整 Done 结束标记，无法确认完整目的引用集合，已拒绝启动该批次"
            ),
            out.status_code,
            (!clean_stderr.is_empty()).then_some(clean_stderr),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dry_run_target_unconfirmed",
            "remoteName": remote_name,
            "verificationSource": "push_dry_run_porcelain",
            "autoRetryAllowed": false,
        })));
    }

    let mut matched_by_dst: BTreeMap<String, Vec<&OwnedTagPorcelainRecord>> = BTreeMap::new();
    let mut unexpected_dsts: BTreeSet<String> = BTreeSet::new();
    for rec in &summary.records {
        if batch_expected_targets.contains_key(&rec.dst) {
            matched_by_dst.entry(rec.dst.clone()).or_default().push(rec);
        } else {
            unexpected_dsts.insert(sanitize_diagnostic(&rec.dst));
        }
    }

    if !unexpected_dsts.is_empty() {
        let conflicts: Vec<String> = unexpected_dsts.into_iter().collect();
        let expected_refs: Vec<String> = batch_expected_targets.keys().cloned().collect();
        return Err(AppError::invalid_input(format!(
            "推送侧无写预检发现远端 '{remote_name}' 将本次标签推送解析到了非预期目的引用（{}），Git 可能意外更新远端分支或其他引用而非预期标签，已拒绝启动该批次",
            conflicts.join("、")
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "ambiguous_remote_tag_push_target",
            "remoteName": remote_name,
            "expectedTagRefs": expected_refs,
            "conflictingRemoteRefs": conflicts,
            "verificationSource": "push_dry_run_porcelain",
            "autoRetryAllowed": false,
        })));
    }

    let mut saw_explicit_rejection = false;
    for (expected_ref, (_tag_name, expected_oid, expected_type)) in batch_expected_targets {
        match matched_by_dst.get(expected_ref).map(Vec::as_slice) {
            Some([rec]) => {
                if !push_record_src_matches_expected(&rec.src, expected_oid, expected_type) {
                    return Err(AppError::git_error(
                        format!(
                            "推送批次前干跑核验发现目标 '{expected_ref}' 的源对象表达式（'{}'）与冻结快照不匹配，已拒绝启动该批次",
                            sanitize_diagnostic(&rec.src)
                        ),
                        out.status_code,
                        None,
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "dry_run_target_unconfirmed",
                        "remoteName": remote_name,
                        "targetTagRef": expected_ref,
                        "verificationSource": "push_dry_run_porcelain",
                        "autoRetryAllowed": false,
                    })));
                }
                match rec.flag.as_str() {
                    "*" | " " | "+" | "=" => {}
                    "!" if is_explicit_rejection_summary(&rec.summary) => {
                        saw_explicit_rejection = true;
                    }
                    other => {
                        return Err(AppError::git_error(
                            format!(
                                "推送批次前干跑核验发现目标 '{expected_ref}' 返回非预期状态标记 '{}'（{}），无法确认安全推送，已拒绝启动该批次",
                                sanitize_diagnostic(other),
                                sanitize_diagnostic(rec.summary.trim())
                            ),
                            out.status_code,
                            (!clean_stderr.is_empty()).then_some(clean_stderr),
                            Some(ctx.operation_id.clone()),
                            None,
                            None,
                        )
                        .with_sanitized_details(serde_json::json!({
                            "reason": "dry_run_target_unconfirmed",
                            "remoteName": remote_name,
                            "targetTagRef": expected_ref,
                            "verificationSource": "push_dry_run_porcelain",
                            "autoRetryAllowed": false,
                        })));
                    }
                }
            }
            Some(dups) => {
                return Err(AppError::invalid_input(format!(
                    "推送批次前干跑核验发现目标 '{expected_ref}' 出现 {} 条重复解析记录，存在多目标歧义，已拒绝启动该批次",
                    dups.len()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "ambiguous_remote_tag_push_target",
                    "remoteName": remote_name,
                    "targetTagRef": expected_ref,
                    "verificationSource": "push_dry_run_porcelain",
                    "autoRetryAllowed": false,
                })));
            }
            None => {
                let is_ambiguous = lower_stderr.contains("matches more than one")
                    || lower_stderr.contains("dst refspec")
                    || lower_stderr.contains("ambiguous");
                let err = if is_ambiguous {
                    AppError::invalid_input(format!(
                        "推送批次前干跑核验缺失预期目标 '{expected_ref}' 且检测到推送侧歧义，已拒绝启动该批次"
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "ambiguous_remote_tag_push_target",
                        "remoteName": remote_name,
                        "targetTagRef": expected_ref,
                        "verificationSource": "push_dry_run_porcelain",
                        "autoRetryAllowed": false,
                    }))
                } else {
                    AppError::git_error(
                        format!(
                            "推送批次前干跑核验缺失预期目标 '{expected_ref}'，无法确认推送目的引用集合，已拒绝启动该批次"
                        ),
                        out.status_code,
                        (!clean_stderr.is_empty()).then_some(clean_stderr),
                        Some(ctx.operation_id.clone()),
                        None,
                        None,
                    )
                    .with_sanitized_details(serde_json::json!({
                        "reason": "dry_run_target_unconfirmed",
                        "remoteName": remote_name,
                        "targetTagRef": expected_ref,
                        "verificationSource": "push_dry_run_porcelain",
                        "autoRetryAllowed": false,
                    }))
                };
                return Err(err);
            }
        }
    }

    if !out.success && !saw_explicit_rejection {
        return Err(AppError::git_error(
            format!(
                "推送批次前干跑核验远端 '{remote_name}' 非零退出但未对应已知标签拒绝状态，无法确认安全推送，已拒绝启动该批次：{clean_stderr}"
            ),
            out.status_code,
            (!clean_stderr.is_empty()).then_some(clean_stderr),
            Some(ctx.operation_id.clone()),
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "dry_run_target_unconfirmed",
            "remoteName": remote_name,
            "verificationSource": "push_dry_run_porcelain",
            "autoRetryAllowed": false,
        })));
    }

    Ok(())
}
/// 返回 `remote_ref -> direct_object_oid` 精确映射（严格排除 `^{}` 解引用尾行，保留标签引用直接指向的对象 OID）
#[allow(clippy::too_many_arguments)]
pub(super) async fn read_remote_tags_via_ls_remote_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    locked_push_url: &str,
    canonical_tag_refs: &[String],
    auth_mode: SyncAuthMode,
    cancel: Option<&crate::env_fix::CancellationToken>,
    timeout: Duration,
    extra_envs: &[(OsString, OsString)],
) -> Result<BTreeMap<String, String>, AppError> {
    let with_peeled = read_remote_tags_with_peeled_via_ls_remote_readonly(
        runner,
        ctx,
        locked_push_url,
        canonical_tag_refs,
        auth_mode,
        cancel,
        timeout,
        extra_envs,
        None,
    )
    .await?;
    Ok(with_peeled
        .into_iter()
        .map(|(k, (direct, _))| (k, direct))
        .collect())
}

/// 写前核验远端已锁定推送端点上的目标标签 `refs/tags/<name>` 当前直接对象 OID 严格等于 `expected_remote_object_oid`（W4A-R1-P0-03）
#[allow(clippy::too_many_arguments)]
pub(super) async fn verify_remote_tag_object_oid_matches_expected(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote_name: &str,
    locked_push_url: &str,
    canonical_tag_ref: &str,
    expected_remote_oid_lower: &str,
    auth_mode: SyncAuthMode,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let target_list = vec![canonical_tag_ref.to_string()];
    let observed = read_remote_tags_via_ls_remote_readonly(
        runner,
        ctx,
        locked_push_url,
        &target_list,
        auth_mode,
        ctx.cancel.as_ref(),
        AUX_GIT_TIMEOUT,
        extra_envs,
    )
    .await?;

    match observed.get(canonical_tag_ref) {
        Some(actual_oid) if actual_oid.eq_ignore_ascii_case(expected_remote_oid_lower) => Ok(()),
        Some(actual_oid) => Err(AppError::stale_state(
            format!(
                "远端 '{remote_name}' 上的标签 '{canonical_tag_ref}' 指向的对象在确认后已发生变化（预期 {expected_remote_oid_lower}，实际 {actual_oid}），已拒绝删除以防误删新标签"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_tag_object_oid_drifted",
            "remoteName": remote_name,
            "remoteRef": canonical_tag_ref,
            "expectedRemoteObjectOid": expected_remote_oid_lower,
            "actualRemoteObjectOid": actual_oid,
            "autoRetryAllowed": false,
        }))),
        None => Err(AppError::stale_state(
            format!(
                "远端 '{remote_name}' 上已不存在标签 '{canonical_tag_ref}'（与确认快照 {expected_remote_oid_lower} 不符），已拒绝删除，请刷新远端标签列表"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_tag_missing_or_drifted",
            "remoteName": remote_name,
            "remoteRef": canonical_tag_ref,
            "expectedRemoteObjectOid": expected_remote_oid_lower,
            "autoRetryAllowed": false,
        }))),
    }
}

/// 当标签推送/远端删除子进程已启动后发生取消、超时、普通断线（非零退出且无回执）或进程树退出未确认时，
/// 统一保留前序已完成批次与当前已解析的逐项 porcelain 结果，并对已确认端点执行有界 3 秒分批只读 `ls-remote` 对账（W4A-R1-P1-10 / W4A-R2-P1-04）
#[allow(clippy::too_many_arguments)]
pub(super) async fn reconcile_in_flight_tag_sync_interruption(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    exec: &SyncGitExecOutcome,
    parser_summary: &TagPorcelainStreamSummary,
    locked_push_url: &str,
    started_targets: &BTreeMap<String, (String, String)>, // 已启动批次涉及的全部目标：remote_ref -> (tag_name, expected_oid_lower)
    prior_completed_results: &[TagPushRefResult],
    not_started_targets: &BTreeMap<String, (String, String)>,
    is_delete: bool,
    extra_envs: &[(OsString, OsString)],
    ls_remote_budget_override: Option<usize>,
    #[cfg(test)] inject_probe_error: Option<String>,
) -> AppError {
    let context_label = if is_delete {
        "git push :refs/tags/<name>"
    } else {
        "git push tags"
    };
    let mut base_err = classify_sync_error(exec, &ctx.git_dir, &ctx.operation_id, context_label);
    let mut partial_ref_results: Vec<TagPushRefResult> = prior_completed_results.to_vec();
    partial_ref_results.extend(parser_summary.to_partial_ref_results());
    let raw_stderr = exec.output.stderr_lossy();
    let raw_stdout = exec.output.stdout_lossy();
    let clean_diag = assemble_sync_diagnostic_output(&raw_stderr, &raw_stdout);

    let any_process_spawned = exec.spawned || !prior_completed_results.is_empty();
    if !any_process_spawned {
        let mut extra = serde_json::Map::new();
        extra.insert(
            "clientProcessState".to_string(),
            serde_json::Value::String("not_started".to_string()),
        );
        extra.insert("processSpawned".to_string(), serde_json::Value::Bool(false));
        extra.insert(
            "remoteWritePossible".to_string(),
            serde_json::Value::Bool(false),
        );
        extra.insert(
            "writeAttribution".to_string(),
            serde_json::Value::String("none".to_string()),
        );
        extra.insert(
            "autoRetryAllowed".to_string(),
            serde_json::Value::Bool(false),
        );
        extra.insert(
            "partialRefResults".to_string(),
            serde_json::json!(partial_ref_results),
        );
        extra.insert(
            "remoteProbeSucceeded".to_string(),
            serde_json::Value::Bool(false),
        );
        base_err.details = Some(merge_sanitized_error_details(base_err.details.take(), extra));
        return base_err;
    }

    // 进程已启动（含前序批次已完成或本次普通断线无回执）：在非交互、不传已取消令牌、3 秒有界超时下分批只读核验已确认端点
    let target_refs: Vec<String> = started_targets.keys().cloned().collect();
    #[cfg(test)]
    let probe_result = if let Some(msg) = inject_probe_error {
        Err(AppError::io_error(msg))
    } else {
        read_remote_tags_with_peeled_via_ls_remote_readonly(
            runner,
            ctx,
            locked_push_url,
            &target_refs,
            SyncAuthMode::NonInteractive,
            None,
            POST_INTERRUPTION_TAG_RECONCILE_TIMEOUT,
            extra_envs,
            ls_remote_budget_override,
        )
        .await
    };
    #[cfg(not(test))]
    let probe_result = read_remote_tags_with_peeled_via_ls_remote_readonly(
        runner,
        ctx,
        locked_push_url,
        &target_refs,
        SyncAuthMode::NonInteractive,
        None,
        POST_INTERRUPTION_TAG_RECONCILE_TIMEOUT,
        extra_envs,
        ls_remote_budget_override,
    )
    .await;

    let (remote_probe_succeeded, observed_map, probe_err_msg) = match probe_result {
        Ok(map) => (
            true,
            Some(
                map.into_iter()
                    .map(|(k, (direct, _))| (k, direct))
                    .collect::<BTreeMap<String, String>>(),
            ),
            None,
        ),
        Err(e) => (false, None, Some(sanitize_diagnostic(&e.message))),
    };

    let mut porcelain_by_ref: BTreeMap<String, TagPushRefResult> = BTreeMap::new();
    for item in &partial_ref_results {
        porcelain_by_ref
            .entry(item.remote_ref.clone())
            .or_insert_with(|| item.clone());
    }

    let mut reconciled_targets =
        Vec::with_capacity(started_targets.len().saturating_add(not_started_targets.len()));
    for (remote_ref, (tag_name, expected_oid)) in started_targets {
        let porcelain_status = porcelain_by_ref
            .get(remote_ref)
            .map(|r| format!("{:?}", r.status));
        let observed_oid = observed_map
            .as_ref()
            .and_then(|m| m.get(remote_ref))
            .cloned();
        let obs = classify_remote_tag_reconcile_observation(
            expected_oid,
            observed_oid.as_deref(),
            is_delete,
            if remote_probe_succeeded {
                None
            } else {
                Some(probe_err_msg.as_deref().unwrap_or("remote probe failed"))
            },
        );
        let outcome_status =
            remote_tag_reconcile_outcome_status(&obs, porcelain_status.is_some(), is_delete);

        reconciled_targets.push(serde_json::json!({
            "tagName": tag_name,
            "remoteRef": remote_ref,
            "expectedOid": expected_oid,
            "porcelainStatus": porcelain_status,
            "observedRemoteOid": observed_oid,
            "outcomeStatus": outcome_status,
        }));
    }
    for (remote_ref, (tag_name, expected_oid)) in not_started_targets {
        reconciled_targets.push(serde_json::json!({
            "tagName": tag_name,
            "remoteRef": remote_ref,
            "expectedOid": expected_oid,
            "porcelainStatus": serde_json::Value::Null,
            "observedRemoteOid": serde_json::Value::Null,
            "outcomeStatus": "not_started",
        }));
    }

    let cleanup_unconfirmed = exec.cleanup_outcome.is_unconfirmed();
    let client_process_state = if cleanup_unconfirmed {
        "exit_unconfirmed"
    } else if !exec.spawned && !prior_completed_results.is_empty() {
        "prior_batches_completed_next_not_started"
    } else {
        "exited_confirmed"
    };
    let action_label = if is_delete {
        "远端标签删除"
    } else {
        "标签推送"
    };

    // W4A-R1-P1-10：所有分支（含退出未确认、取消、超时与普通断线）均严格按 `remote_probe_succeeded` 生成诚实文案，绝不在探针失败时谎称已完成对账
    if cleanup_unconfirmed {
        let prev_msg = base_err.message.trim();
        let probe_clause = if remote_probe_succeeded {
            "并已完成已确认端点的只读远端对账"
        } else {
            "，但已确认端点的只读远端对账失败、远端最终状态未知"
        };
        base_err.message = sanitize_diagnostic(&format!(
            "{prev_msg}；{action_label}已保留已收到的逐项回执{probe_clause}（远端结果可能已部分生效），禁止自动重试"
        ));
    } else {
        let stop_label = if exec.output.timed_out {
            format!("{action_label}在途超时终止")
        } else if exec.output.cancelled {
            format!("{action_label}在途已取消并确认客户端进程树退出")
        } else {
            format!("{action_label}连接中断或非零退出且缺少完整回执")
        };
        let probe_hint = if remote_probe_succeeded {
            "已完成已确认端点的只读状态对账"
        } else {
            "未能完成远端只读状态对账，结果未知"
        };
        base_err.message = sanitize_diagnostic(&format!(
            "{stop_label}（已收到 {} 条逐项回执，{probe_hint}），远端可能已部分写入，请核对后手动处理，禁止自动重试",
            partial_ref_results.len()
        ));
    }

    let mut extra = serde_json::Map::new();
    extra.insert(
        "clientProcessState".to_string(),
        serde_json::Value::String(client_process_state.to_string()),
    );
    extra.insert("processSpawned".to_string(), serde_json::Value::Bool(true));
    extra.insert(
        "remoteWritePossible".to_string(),
        serde_json::Value::Bool(true),
    );
    extra.insert(
        "autoRetryAllowed".to_string(),
        serde_json::Value::Bool(false),
    );
    extra.insert(
        "cancelled".to_string(),
        serde_json::Value::Bool(exec.output.cancelled),
    );
    extra.insert(
        "timedOut".to_string(),
        serde_json::Value::Bool(exec.output.timed_out),
    );
    extra.insert(
        "remoteProbeSucceeded".to_string(),
        serde_json::Value::Bool(remote_probe_succeeded),
    );
    if let Some(p_err) = probe_err_msg {
        extra.insert(
            "remoteProbeError".to_string(),
            serde_json::Value::String(p_err),
        );
    }
    extra.insert(
        "partialRefResults".to_string(),
        serde_json::json!(partial_ref_results),
    );
    extra.insert(
        "reconciledRemoteTargets".to_string(),
        serde_json::Value::Array(reconciled_targets),
    );
    if !clean_diag.is_empty() {
        extra.insert(
            "diagnosticOutput".to_string(),
            serde_json::Value::String(clean_diag),
        );
    }

    base_err.retryable = false;
    base_err.details = Some(merge_sanitized_error_details(base_err.details.take(), extra));
    base_err
}

/// 单条远端标签在只读复查（`ls-remote`）后的统一比对结论（供普通部分成功路径与中断路径共用，W4A-R1-P1-10）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RemoteTagReconcileObservation {
    /// 远端观测状态与本次预期完全一致（推送：存在且指向预期 OID；删除：远端已不存在）
    Matched { observed_oid: Option<String> },
    /// 远端存在该标签但指向与预期不一致的对象（如 `post-receive` 自动化改写或并发改指）
    Drifted {
        expected_oid: String,
        observed_oid: String,
    },
    /// 推送预期存在但远端当前缺失
    Absent { expected_oid: String },
    /// 删除场景下远端仍保留原预期对象
    StillPresentExpected { observed_oid: String },
    /// 远端只读复查失败，远端最终状态未确认
    Unconfirmed { probe_error: String },
}

/// 统一按预期对象 OID 与远端只读复查实测结果分类单条标签的对账结论（W4A-R1-P1-10）
pub(crate) fn classify_remote_tag_reconcile_observation(
    expected_oid: &str,
    observed_oid: Option<&str>,
    is_delete: bool,
    probe_error: Option<&str>,
) -> RemoteTagReconcileObservation {
    if let Some(err_msg) = probe_error {
        return RemoteTagReconcileObservation::Unconfirmed {
            probe_error: err_msg.to_string(),
        };
    }
    if is_delete {
        match observed_oid {
            None => RemoteTagReconcileObservation::Matched { observed_oid: None },
            Some(obs) if obs.eq_ignore_ascii_case(expected_oid) => {
                RemoteTagReconcileObservation::StillPresentExpected {
                    observed_oid: obs.to_string(),
                }
            }
            Some(obs) => RemoteTagReconcileObservation::Drifted {
                expected_oid: expected_oid.to_string(),
                observed_oid: obs.to_string(),
            },
        }
    } else {
        match observed_oid {
            Some(obs) if obs.eq_ignore_ascii_case(expected_oid) => {
                RemoteTagReconcileObservation::Matched {
                    observed_oid: Some(obs.to_string()),
                }
            }
            Some(obs) => RemoteTagReconcileObservation::Drifted {
                expected_oid: expected_oid.to_string(),
                observed_oid: obs.to_string(),
            },
            None => RemoteTagReconcileObservation::Absent {
                expected_oid: expected_oid.to_string(),
            },
        }
    }
}

/// 将统一对账结论映射为结构化 `outcomeStatus` 枚举串（供中断对账与普通部分成功路径统一语义，W4A-R1-P1-10）
pub(crate) fn remote_tag_reconcile_outcome_status(
    obs: &RemoteTagReconcileObservation,
    has_porcelain: bool,
    is_delete: bool,
) -> &'static str {
    match obs {
        RemoteTagReconcileObservation::Unconfirmed { .. } => {
            if has_porcelain {
                "porcelain_received_remote_unprobed"
            } else {
                "unknown"
            }
        }
        RemoteTagReconcileObservation::Matched { observed_oid: None } => {
            "observed_deleted_on_remote"
        }
        RemoteTagReconcileObservation::Matched {
            observed_oid: Some(_),
        } => "observed_present_matching_expected_oid",
        RemoteTagReconcileObservation::StillPresentExpected { .. } => {
            "observed_still_present_expected_oid"
        }
        RemoteTagReconcileObservation::Drifted { .. } => {
            if is_delete {
                "observed_different_oid"
            } else {
                "observed_present_different_oid"
            }
        }
        RemoteTagReconcileObservation::Absent { .. } => "observed_absent_on_remote",
    }
}

/// 格式化单条远端标签的只读复查中文说明（明确呈现匹配 / 漂移 / 缺失 / 未确认并标注禁止自动重试，W4A-R1-P1-10）
pub(crate) fn format_remote_tag_reconcile_hint(
    obs: &RemoteTagReconcileObservation,
    is_delete: bool,
    keep_unknown_on_absent_delete: bool,
) -> String {
    fn short_oid(oid: &str) -> &str {
        &oid[..oid.len().min(12)]
    }
    match obs {
        RemoteTagReconcileObservation::Matched {
            observed_oid: Some(obs_oid),
        } => format!(
            "远端复查匹配：当前指向 {}（与预期一致），禁止自动重试",
            short_oid(obs_oid)
        ),
        RemoteTagReconcileObservation::Matched { observed_oid: None } => {
            if is_delete && keep_unknown_on_absent_delete {
                "远端复查缺失：当前未观测到该标签（因缺少有效 porcelain 回执仍保持 Unknown），禁止自动重试"
                    .to_string()
            } else {
                "远端复查缺失：当前未观测到该标签，禁止自动重试".to_string()
            }
        }
        RemoteTagReconcileObservation::StillPresentExpected { observed_oid } => format!(
            "远端复查仍存在：当前指向原预期对象 {}，禁止自动重试",
            short_oid(observed_oid)
        ),
        RemoteTagReconcileObservation::Drifted {
            expected_oid,
            observed_oid,
        } => format!(
            "远端复查漂移：预期 {}，远端当前实际指向 {}，禁止自动重试",
            short_oid(expected_oid),
            short_oid(observed_oid)
        ),
        RemoteTagReconcileObservation::Absent { expected_oid } => format!(
            "远端复查缺失：预期 {}，远端当前不存在该标签，禁止自动重试",
            short_oid(expected_oid)
        ),
        RemoteTagReconcileObservation::Unconfirmed { probe_error } => format!(
            "远端只读核实失败：{}，复查状态未确认且禁止自动重试",
            sanitize_diagnostic(probe_error)
        ),
    }
}

/// 将单条复查提示附加到已有 porcelain 回执原因后（保留原始 porcelain 回执，不覆盖原文）
pub(crate) fn append_reconcile_hint_to_reason(
    prev_reason: Option<String>,
    hint: String,
) -> Option<String> {
    Some(match prev_reason {
        Some(prev) if !prev.trim().is_empty() => format!("{prev}（{hint}）"),
        _ => hint,
    })
}

/// 构造同版本兜底引用树（当写入已成功但引用树刷新失败时维持与 snapshot 同版本号）
fn build_fallback_ref_tree_for_snapshot(snapshot: &RepoSnapshot) -> RefTreeSnapshot {
    RefTreeSnapshot {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        head_ref: snapshot
            .head_branch
            .as_deref()
            .map(|branch| format!("refs/heads/{branch}")),
        head_oid: snapshot.head_oid.clone(),
        dirty: !snapshot.files.is_empty(),
        last_fetch_timestamp_ms: None,
        local_branches: Vec::new(),
        remote_branches: Vec::new(),
        tags: Vec::new(),
    }
}

/// 标签同步在收尾交付前若发生会话关闭或换代，返回专属 `StaleState` 并完整保留逐项标签写入结果，
/// 绝不借用 `rejectedNonFastForward` 误将部分成功描述为整体非快进拒推（W4A-R1-P1-10）
#[allow(clippy::too_many_arguments)]
fn build_session_superseded_after_tag_sync_error(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    operation_id: &str,
    action_name: &str,
    remote_name: &str,
    snapshot: &RepoSnapshot,
    snapshot_rescan_error: Option<&AppError>,
    ref_results: &[TagPushRefResult],
    all_succeeded: bool,
    has_rejected: bool,
    has_unknown: bool,
    diagnostic_output: &str,
) -> AppError {
    let (cur_state, cur_index) = handle.current_versions();
    let clean_diag = sanitize_diagnostic(diagnostic_output);
    let mut details = serde_json::json!({
        "reason": "session_superseded_after_tag_sync",
        "action": action_name,
        "remoteName": remote_name,
        "sessionGeneration": session_token.session_generation(),
        "writeOutcomeConfirmed": !has_unknown,
        "allSucceeded": all_succeeded,
        "hasRejected": has_rejected,
        "hasUnknown": has_unknown,
        "refResults": ref_results,
        "refreshFailed": true,
        "autoRetryAllowed": false,
        "knownOutcome": {
            "operationId": operation_id,
            "remoteName": remote_name,
            "allSucceeded": all_succeeded,
            "hasRejected": has_rejected,
            "hasUnknown": has_unknown,
            "refResults": ref_results,
            "snapshotStateVersion": snapshot.state_version,
            "snapshotIndexVersion": snapshot.index_version,
            "diagnosticOutput": clean_diag,
            "snapshotRescanFailed": snapshot_rescan_error.is_some(),
        }
    });
    if let Some(rescan_err) = snapshot_rescan_error {
        if let Some(obj) = details.as_object_mut() {
            obj.insert(
                "rescanError".to_string(),
                serde_json::Value::String(sanitize_diagnostic(&rescan_err.message)),
            );
        }
    }

    let summary_desc = if all_succeeded {
        "目标远端标签同步已全部完成"
    } else if has_unknown {
        "远端标签同步已执行但存在结果未知项"
    } else if has_rejected {
        "远端标签同步已执行并包含部分或全部拒绝项"
    } else {
        "远端标签同步已执行完成"
    };

    AppError::stale_state(
        format!(
            "仓库 '{}' 原会话（代次 {}）在标签同步收尾前已关闭或被新会话替代，已中止交付新代次引用树并完整保留逐项标签同步结论（{summary_desc}），禁止自动重试",
            handle.repo_id(),
            session_token.session_generation()
        ),
        Some(operation_id.to_string()),
        Some(cur_state),
        Some(cur_index),
    )
    .with_sanitized_details(details)
}

/// 标签同步专用写锁内后置收口（返回 `(aligned_snapshot, refs, refresh_failed, refresh_error)`）：
/// - 全程贯穿不可变 `session_token`，会话关闭或换代时返回携带完整 `refResults` 的 `StaleState`；
/// - 写后重扫或引用树刷新失败时保留已知写入结论并置 `refresh_failed = true`。
#[allow(clippy::too_many_arguments)]
pub(super) async fn assemble_tag_sync_post_publish_in_write_lock(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    operation_id: &str,
    action_name: &str,
    remote_name: &str,
    initial_snapshot: RepoSnapshot,
    snapshot_rescan_error: Option<AppError>,
    ref_results: &[TagPushRefResult],
    all_succeeded: bool,
    has_rejected: bool,
    has_unknown: bool,
    diagnostic_output: &str,
    emitter: &SyncFrameEmitter,
) -> Result<(RepoSnapshot, RefTreeSnapshot, bool, Option<String>), AppError> {
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return Err(build_session_superseded_after_tag_sync_error(
            handle,
            session_token,
            operation_id,
            action_name,
            remote_name,
            &initial_snapshot,
            snapshot_rescan_error.as_ref(),
            ref_results,
            all_succeeded,
            has_rejected,
            has_unknown,
            diagnostic_output,
        ));
    }

    if let Some(rescan_err) = snapshot_rescan_error {
        let clean_err = sanitize_diagnostic(&rescan_err.message);
        let fallback_refs = build_fallback_ref_tree_for_snapshot(&initial_snapshot);
        if !session_token.is_active() || !handle.is_session_token_current(session_token) {
            return Err(build_session_superseded_after_tag_sync_error(
                handle,
                session_token,
                operation_id,
                action_name,
                remote_name,
                &initial_snapshot,
                Some(&rescan_err),
                ref_results,
                all_succeeded,
                has_rejected,
                has_unknown,
                diagnostic_output,
            ));
        }
        emitter.emit_completed(initial_snapshot.state_version);
        let err_msg = if clean_err.trim().is_empty() {
            "远端标签同步已执行，但写后仓库快照刷新失败".to_string()
        } else {
            clean_err
        };
        return Ok((initial_snapshot, fallback_refs, true, Some(err_msg)));
    }

    let mut aligned_snapshot = initial_snapshot;
    let mut refresh_result: Result<RefTreeSnapshot, String> = Err(String::new());

    for _attempt in 0..2 {
        if !session_token.is_active() || !handle.is_session_token_current(session_token) {
            return Err(build_session_superseded_after_tag_sync_error(
                handle,
                session_token,
                operation_id,
                action_name,
                remote_name,
                &aligned_snapshot,
                None,
                ref_results,
                all_succeeded,
                has_rejected,
                has_unknown,
                diagnostic_output,
            ));
        }
        match reader::list_refs_for_session_with_env(
            handle,
            session_token,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            handle.env_state(),
        )
        .await
        {
            Ok(refs) => {
                if !session_token.is_active() || !handle.is_session_token_current(session_token) {
                    return Err(build_session_superseded_after_tag_sync_error(
                        handle,
                        session_token,
                        operation_id,
                        action_name,
                        remote_name,
                        &aligned_snapshot,
                        None,
                        ref_results,
                        all_succeeded,
                        has_rejected,
                        has_unknown,
                        diagnostic_output,
                    ));
                }
                if refs.state_version == aligned_snapshot.state_version {
                    refresh_result = Ok(refs);
                    break;
                }
                let latest = handle.latest_snapshot();
                if latest.state_version == refs.state_version {
                    aligned_snapshot = latest;
                    refresh_result = Ok(refs);
                    break;
                }
                aligned_snapshot = latest;
                refresh_result = Err(format!(
                    "标签同步引用树版本（{}）与仓库快照版本（{}）未能在写锁内对齐",
                    refs.state_version, aligned_snapshot.state_version
                ));
            }
            Err(err) => {
                if !session_token.is_active() || !handle.is_session_token_current(session_token) {
                    return Err(build_session_superseded_after_tag_sync_error(
                        handle,
                        session_token,
                        operation_id,
                        action_name,
                        remote_name,
                        &aligned_snapshot,
                        None,
                        ref_results,
                        all_succeeded,
                        has_rejected,
                        has_unknown,
                        diagnostic_output,
                    ));
                }
                let clean = sanitize_diagnostic(&err.message);
                refresh_result = Err(if clean.trim().is_empty() {
                    "远端标签同步已执行，但后续引用树刷新失败".to_string()
                } else {
                    clean
                });
                break;
            }
        }
    }

    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return Err(build_session_superseded_after_tag_sync_error(
            handle,
            session_token,
            operation_id,
            action_name,
            remote_name,
            &aligned_snapshot,
            None,
            ref_results,
            all_succeeded,
            has_rejected,
            has_unknown,
            diagnostic_output,
        ));
    }

    let (refs, refresh_failed, refresh_error) = match refresh_result {
        Ok(refs) => (refs, false, None),
        Err(err_msg) => (
            build_fallback_ref_tree_for_snapshot(&aligned_snapshot),
            true,
            Some(err_msg),
        ),
    };

    emitter.emit_completed(aligned_snapshot.state_version);
    Ok((aligned_snapshot, refs, refresh_failed, refresh_error))
}
