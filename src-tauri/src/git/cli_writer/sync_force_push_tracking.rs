//! 安全 Force-Push 的 fetch refspec 目标约束与本地 tracking 符号引用链递归校验（W3A-P0-08 / W3A-R2-P0-06）

use super::sync_command::build_sync_git_command;
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::ipc::{sanitize_diagnostic, AppError, SyncAuthMode};
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 符号引用链最大递归跳数上限（超过视作循环或恶意嵌套并保守拒绝）
pub(super) const MAX_SYMREF_CHAIN_DEPTH: usize = 16;

/// 校验 fetch refspec 的目标模式或展开后引用路径位于 `refs/remotes/` 下且无空段 / `.` / `..` / 反斜杠穿越
fn ensure_tracking_dst_namespace_safe(
    dst: &str,
    remote: &str,
    allow_single_wildcard: bool,
) -> Result<(), AppError> {
    if !dst.starts_with("refs/remotes/") {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 的 fetch refspec 存在危险目标映射（'{dst}'），安全强推禁止可能附带改写本地分支的配置"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_fetch_refspec",
            "remoteName": remote,
            "unsafeTarget": sanitize_diagnostic(dst),
        })));
    }
    let stars = dst.matches('*').count();
    if (!allow_single_wildcard && stars > 0) || stars > 1 {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote}' 的 fetch refspec 目标 '{dst}' 包含无法安全约束的通配符，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_fetch_refspec",
            "remoteName": remote,
            "unsafeTarget": sanitize_diagnostic(dst),
        })));
    }
    for seg in dst.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 fetch refspec 目标 '{dst}' 包含非法路径段，已拒绝安全强推"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_fetch_refspec",
                "remoteName": remote,
                "unsafeTarget": sanitize_diagnostic(dst),
            })));
        }
    }
    Ok(())
}

/// 按 Git 单 `*` refspec 规则将 `canonical_remote_ref`（形如 `refs/heads/<branch>`）映射为本地 tracking 引用名；
/// 兼容完整 `refs/heads/...` 与简写源名（`<branch>`、`heads/<branch>`），对无法可靠推导的非法多 `*`、控制字符或模糊通配模式保守报错，
/// 且严禁对原始 refspec 执行会裁掉 `U+00A0` 等合法引用字符的 Unicode `trim()`（W4A-R4-P0-01）。
pub(crate) fn map_fetch_refspec_to_local_tracking_ref(
    raw_spec: &str,
    canonical_remote_ref: &str,
) -> Result<Option<String>, AppError> {
    if raw_spec.is_empty() || raw_spec.starts_with('^') {
        return Ok(None);
    }
    if raw_spec.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "远端 fetch refspec '{}' 包含非法控制字符，无法无损推导目标引用，已保守拒绝安全强推",
            sanitize_diagnostic(raw_spec)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_fetch_refspec",
        })));
    }
    let no_plus = raw_spec.strip_prefix('+').unwrap_or(raw_spec);
    let Some((src, dst)) = no_plus.split_once(':') else {
        return Ok(None);
    };
    if src.is_empty() || dst.is_empty() {
        return Ok(None);
    }

    let src_stars = src.matches('*').count();
    let dst_stars = dst.matches('*').count();
    if src_stars > 1 || dst_stars > 1 || src_stars != dst_stars {
        return Err(AppError::invalid_input(format!(
            "远端 fetch refspec '{}' 包含无法安全推导的通配符模式，已保守拒绝安全强推",
            sanitize_diagnostic(raw_spec)
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unsafe_remote_fetch_refspec",
            "unsafeTarget": sanitize_diagnostic(dst),
        })));
    }

    let short_branch = canonical_remote_ref.strip_prefix("refs/heads/");
    let without_refs = canonical_remote_ref.strip_prefix("refs/");

    if src_stars == 0 {
        let matched = src == canonical_remote_ref
            || short_branch.is_some_and(|b| src == b)
            || without_refs.is_some_and(|r| src == r);
        return Ok(matched.then(|| dst.to_string()));
    }

    let (src_pre, src_suf) = src.split_once('*').expect("single star in src");
    let (dst_pre, dst_suf) = dst.split_once('*').expect("single star in dst");

    // 尝试按完整 `refs/heads/<branch>`、简写 `heads/<branch>` 与 `<branch>` 匹配单 `*` 通配模式
    let candidates = [Some(canonical_remote_ref), without_refs, short_branch];
    for candidate in candidates.into_iter().flatten() {
        if let Some(after_pre) = candidate.strip_prefix(src_pre) {
            if let Some(matched_mid) = after_pre.strip_suffix(src_suf) {
                // 仅当 src 明确带 `refs/` 前缀时允许全名匹配；无 `refs/` 前缀的简写通配若命中即返回对应目标接受递归链校验
                if src.starts_with("refs/") && candidate != canonical_remote_ref {
                    continue;
                }
                return Ok(Some(format!("{dst_pre}{matched_mid}{dst_suf}")));
            }
        }
    }
    Ok(None)
}

/// 递归检查单个本地 tracking 引用（磁盘 loose ref 路径、OS 符号链接逃逸与 `ref:` 符号引用链）绝不会解引用到 `refs/remotes/` 之外（W3A-R2-P0-06）
pub(super) fn verify_tracking_ref_files_and_symref_chain_sync(
    git_dir: &Path,
    common_dir: &Path,
    initial_tracking_ref: &str,
    remote: &str,
) -> Result<(), AppError> {
    let mut current_ref = initial_tracking_ref.to_string();
    let mut visited: HashSet<String> = HashSet::new();

    for _depth in 0..MAX_SYMREF_CHAIN_DEPTH {
        if !current_ref.starts_with("refs/remotes/") {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 引用 '{initial_tracking_ref}' 经符号引用链指向非远端追踪命名空间（'{current_ref}'），可能附带改写本地分支，已拒绝安全强推"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                "resolvedTarget": sanitize_diagnostic(&current_ref),
            })));
        }
        if !visited.insert(current_ref.clone()) {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 引用 '{initial_tracking_ref}' 存在循环符号引用，已拒绝安全强推"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
            })));
        }

        let mut rel_segments: Vec<&str> = Vec::new();
        for seg in current_ref.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote}' 的 tracking 符号引用链包含非法路径段（'{current_ref}'），已拒绝安全强推"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_tracking_symref",
                    "remoteName": remote,
                    "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                    "resolvedTarget": sanitize_diagnostic(&current_ref),
                })));
            }
            rel_segments.push(seg);
        }

        let roots: Vec<&Path> = if git_dir != common_dir {
            vec![git_dir, common_dir]
        } else {
            vec![common_dir]
        };

        let mut next_symref: Option<String> = None;
        for root in roots {
            // 逐段核查 `refs/...` 任意父目录及叶文件均不得为 OS 符号链接（防止借文件系统 symlink 绕过前缀校验）
            let mut cursor = root.to_path_buf();
            for seg in &rel_segments {
                cursor.push(seg);
                match fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(AppError::invalid_input(format!(
                                "远端 '{remote}' 的 tracking 引用路径 '{}' 包含文件系统符号链接，可能附带改写其他引用，已拒绝安全强推",
                                sanitize_diagnostic(&current_ref)
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "unsafe_remote_tracking_symref",
                                "remoteName": remote,
                                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                                "resolvedTarget": sanitize_diagnostic(&current_ref),
                            })));
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => break,
                    Err(err) => {
                        return Err(AppError::io_error(format!(
                            "核验 tracking 引用路径 '{}' 元数据失败: {err}",
                            cursor.display()
                        )));
                    }
                }
            }

            if next_symref.is_some() {
                continue;
            }
            match fs::read(&cursor) {
                Ok(raw_bytes) => {
                    let raw_text = std::str::from_utf8(&raw_bytes).map_err(|_| {
                        AppError::invalid_input(format!(
                            "tracking 引用文件 '{}' 包含非 UTF-8 内容，无法确认符号引用目标，已拒绝安全强推",
                            sanitize_diagnostic(&current_ref)
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "unsafe_remote_tracking_symref",
                            "remoteName": remote,
                            "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                        }))
                    })?;
                    // W4A-R4-P0-01：对齐 Git `refs.c` `parse_loose_ref_contents()`，仅剥离 C locale ASCII 空白，
                    // 绝不调用 Rust `.trim()` 裁掉 `U+00A0`（NBSP）等合法引用字符
                    let ascii_trimmed = raw_text.trim_matches(|ch: char| ch.is_ascii_whitespace());
                    if let Some(after_ref) = ascii_trimmed.strip_prefix("ref:") {
                        let target = after_ref.trim_matches(|ch: char| ch.is_ascii_whitespace());
                        if target.is_empty() {
                            return Err(AppError::invalid_input(format!(
                                "tracking 符号引用 '{}' 目标为空，已拒绝安全强推",
                                sanitize_diagnostic(&current_ref)
                            ))
                            .with_sanitized_details(serde_json::json!({
                                "reason": "unsafe_remote_tracking_symref",
                                "remoteName": remote,
                                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                            })));
                        }
                        next_symref = Some(target.to_string());
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "读取 tracking 引用文件 '{}' 失败: {err}",
                        cursor.display()
                    )));
                }
            }
        }

        match next_symref {
            Some(next) => current_ref = next,
            None => return Ok(()),
        }
    }

    Err(AppError::invalid_input(format!(
        "远端 '{remote}' 的 tracking 引用 '{initial_tracking_ref}' 符号引用链超过最大深度（{MAX_SYMREF_CHAIN_DEPTH}），已拒绝安全强推"
    ))
    .with_sanitized_details(serde_json::json!({
        "reason": "unsafe_remote_tracking_symref",
        "remoteName": remote,
        "trackingRef": sanitize_diagnostic(initial_tracking_ref),
    })))
}

/// 同步校验单个 tracking 引用路径段合法且在 `git_dir` / `common_dir` 下无 OS 符号链接逃逸（兼容 `files` 与 `reftable`：仅作文件系统 symlink 防护，不以松散文件不存在推断引用非符号引用，W4A-R4-P0-01）
pub(super) fn verify_tracking_ref_no_os_symlink_sync(
    git_dir: &Path,
    common_dir: &Path,
    current_ref: &str,
    initial_tracking_ref: &str,
    remote: &str,
) -> Result<(), AppError> {
    let mut rel_segments: Vec<&str> = Vec::new();
    for seg in current_ref.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 符号引用链包含非法路径段（'{current_ref}'），已拒绝执行"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                "resolvedTarget": sanitize_diagnostic(current_ref),
            })));
        }
        rel_segments.push(seg);
    }

    let roots: Vec<&Path> = if git_dir != common_dir {
        vec![git_dir, common_dir]
    } else {
        vec![common_dir]
    };

    for root in roots {
        let mut cursor = root.to_path_buf();
        for seg in &rel_segments {
            cursor.push(seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(AppError::invalid_input(format!(
                            "远端 '{remote}' 的 tracking 引用路径 '{}' 包含文件系统符号链接，可能附带改写其他引用，已拒绝执行",
                            sanitize_diagnostic(current_ref)
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "unsafe_remote_tracking_symref",
                            "remoteName": remote,
                            "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                            "resolvedTarget": sanitize_diagnostic(current_ref),
                        })));
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => break,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "核验 tracking 引用路径 '{}' 元数据失败: {err}",
                        cursor.display()
                    )));
                }
            }
        }
    }
    Ok(())
}

/// 经标准只读 `git --no-optional-locks symbolic-ref -q --no-recurse -- <current_ref>` 解析单跳符号引用目标（天然兼容 `files` 与 `reftable` 双引用后端，W4A-R4-P0-01）：
/// - 返回 `Ok(Some(next_ref))` 表示 `current_ref` 为符号引用且直接指向 `next_ref`（单跳绝不跳过中间跳）；
/// - 返回 `Ok(None)` 仅在退出码为 1 且 stderr 为空时确认 `current_ref` 非符号引用（直接引用或不存在）；
/// - 任何非 UTF-8、空目标、内嵌换行/NUL 或非预期退出均保守拒绝。
pub(super) async fn probe_symref_one_hop_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    current_ref: &str,
    initial_tracking_ref: &str,
    remote: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("--no-recurse"),
        OsString::from("--"),
        OsString::from(current_ref),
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
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    cmd.env("LANGUAGE", "C");
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "核验 tracking 符号引用链已取消",
            None,
            None,
        ));
    }
    if out.success {
        let raw_target = std::str::from_utf8(&out.stdout).map_err(|_| {
            AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 符号引用目标包含非 UTF-8 字节，无法确认归属安全，已拒绝执行"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
            }))
        })?;
        let next_target = raw_target
            .strip_suffix('\n')
            .unwrap_or(raw_target)
            .strip_suffix('\r')
            .unwrap_or(raw_target.strip_suffix('\n').unwrap_or(raw_target));
        if next_target.is_empty()
            || next_target.contains('\n')
            || next_target.contains('\r')
            || next_target.contains('\0')
        {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 符号引用 '{current_ref}' 返回异常目标，已拒绝执行"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
            })));
        }
        return Ok(Some(next_target.to_string()));
    }
    // `git symbolic-ref -q --no-recurse` 在非符号引用或引用不存在时稳定返回退出码 1 且 stderr 为空
    if out.status_code == Some(1) && out.stderr_lossy().trim().is_empty() {
        return Ok(None);
    }
    Err(AppError::invalid_input(format!(
        "无法可靠核验远端 '{remote}' 的 tracking 符号引用 '{current_ref}'，已保守拒绝执行"
    ))
    .with_sanitized_details(serde_json::json!({
        "reason": "unsafe_remote_tracking_symref",
        "remoteName": remote,
        "trackingRef": sanitize_diagnostic(initial_tracking_ref),
    })))
}

/// 经只读 `git --no-optional-locks symbolic-ref -q --no-recurse` 逐跳递归核验 tracking 符号引用链（兼容 `files` 与 `reftable` 双引用后端，W3A-R2-P0-06 / W4A-R4-P0-01）
async fn verify_tracking_ref_symref_chain_with_git(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    initial_tracking_ref: &str,
    remote: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    let mut current_ref = initial_tracking_ref.to_string();
    let mut visited: HashSet<String> = HashSet::new();

    for _depth in 0..MAX_SYMREF_CHAIN_DEPTH {
        if !current_ref.starts_with("refs/remotes/") {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 引用 '{initial_tracking_ref}' 经符号引用链指向非远端追踪命名空间（'{current_ref}'），可能附带改写本地分支，已拒绝安全强推"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
                "remoteName": remote,
                "trackingRef": sanitize_diagnostic(initial_tracking_ref),
                "resolvedTarget": sanitize_diagnostic(&current_ref),
            })));
        }
        if !visited.insert(current_ref.clone()) {
            return Err(AppError::invalid_input(format!(
                "远端 '{remote}' 的 tracking 引用 '{initial_tracking_ref}' 存在循环符号引用，已拒绝安全强推"
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "unsafe_remote_tracking_symref",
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
            Some(next_target) => current_ref = next_target,
            None => return Ok(()),
        }
    }

    Err(AppError::invalid_input(format!(
        "远端 '{remote}' 的 tracking 引用 '{initial_tracking_ref}' 符号引用链超过最大深度（{MAX_SYMREF_CHAIN_DEPTH}），已拒绝安全强推"
    ))
    .with_sanitized_details(serde_json::json!({
        "reason": "unsafe_remote_tracking_symref",
        "remoteName": remote,
        "trackingRef": sanitize_diagnostic(initial_tracking_ref),
    })))
}

/// 强推前全面校验 `remote.<remote>.fetch` 全部非负 refspec 与本次目标映射出的本地 tracking 符号引用链，
/// 并返回全部已核验的本地 tracking 引用列表以供临写前零 await 复核（W3A-P0-08 / W3A-R2-P0-06）。
pub(super) async fn verify_remote_fetch_refspecs_and_symrefs_safe_for_force_push(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    remote: &str,
    canonical_remote_ref: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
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
            "校验远端 fetch refspec 安全性已取消",
            None,
            None,
        ));
    }
    let mut mapped_tracking_refs: BTreeSet<String> = BTreeSet::new();

    if out.success {
        let body = out.stdout.strip_suffix(b"\0").unwrap_or(&out.stdout);
        for raw_spec in body.split(|&b| b == 0) {
            if raw_spec.is_empty() {
                continue;
            }
            let spec = std::str::from_utf8(raw_spec).map_err(|_| {
                AppError::invalid_input(format!(
                    "远端 '{remote}' 的 fetch refspec 包含非 UTF-8 字节，无法确认不会附带改写本地分支，已拒绝安全强推"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_fetch_refspec",
                    "remoteName": remote,
                }))
            })?;
            if spec.chars().any(char::is_control) {
                return Err(AppError::invalid_input(format!(
                    "远端 '{remote}' 的 fetch refspec 包含非法控制字符，无法无损核验安全边界，已拒绝安全强推"
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "unsafe_remote_fetch_refspec",
                    "remoteName": remote,
                })));
            }
            if spec.is_empty() || spec.starts_with('^') {
                continue;
            }
            if let Some((_, dst)) = spec.split_once(':') {
                if !dst.is_empty() {
                    ensure_tracking_dst_namespace_safe(dst, remote, true)?;
                }
            }
            if let Some(mapped) = map_fetch_refspec_to_local_tracking_ref(spec, canonical_remote_ref)?
            {
                ensure_tracking_dst_namespace_safe(&mapped, remote, false)?;
                mapped_tracking_refs.insert(mapped);
            }
        }
    } else if !(out.status_code == Some(1) && out.stderr_lossy().trim().is_empty()) {
        return Err(AppError::invalid_input(format!(
            "无法读取远端 '{remote}' 的 fetch refspec 配置，无法确认不会附带改写本地分支，已拒绝安全强推"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "unreadable_remote_fetch_refspec",
            "remoteName": remote,
        })));
    }

    // 同时将标准约定 tracking 路径纳入兜底核验，确保无显式 fetch refspec 时的同名 tracking 符号引用也能被识别
    if let Some(short_branch) = canonical_remote_ref.strip_prefix("refs/heads/") {
        mapped_tracking_refs.insert(format!("refs/remotes/{remote}/{short_branch}"));
    }

    let tracking_list: Vec<String> = mapped_tracking_refs.into_iter().collect();
    for tracking_ref in &tracking_list {
        verify_tracking_ref_files_and_symref_chain_sync(
            &ctx.git_dir,
            &ctx.common_dir,
            tracking_ref,
            remote,
        )?;
        verify_tracking_ref_symref_chain_with_git(runner, ctx, tracking_ref, remote, extra_envs)
            .await?;
    }

    Ok(tracking_list)
}
