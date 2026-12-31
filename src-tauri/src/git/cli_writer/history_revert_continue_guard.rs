//! 多提交 Revert Continue 后续步骤保护与隔离对象库链式预演守卫（W3A-R4-P0-03）：
//! - Continue 前检查 `REVERT_HEAD` 与 `sequencer/todo`、`sequencer/opts`，精准识别是否存在待继续执行的后续步骤；
//! - 单提交 Revert 或已停在多提交最后一条时直接放行，零额外开销；
//! - 存在后续步骤时，在隔离临时 ODB + 隔离 Index 上链式预演后续每条 `revert` 的真实落点（含目录重命名派生路径与冲突路径），
//!   全面保护工作区未跟踪与被忽略文件并冻结全部预测落点供 `pre_spawn_check` 零 `.await` 复核；
//! - 遇到非标准 todo 指令、自定义合并策略/未知 sequencer 选项或任意预演失败时一律 fail-closed 拒绝继续，确保 HEAD/Index/ignored 文件保持原状。

use super::branch_ref_check::resolve_commit_oid_cancellable;
use super::stage_state::insert_parent_dir_prefixes;
use super::wave3a_merge_sim::{
    create_isolated_sim_commit_from_tree_readonly, find_protected_paths_matching_derived_family,
    project_conflict_derived_paths_readonly, RealMergeSideLabel, SimAuxFailure,
};
use super::wave3a_support::{
    build_isolated_odb_aux_git_command, capture_frozen_path_presences_sync,
    check_gitlink_and_nested_repo_transitions_sync, collect_protected_worktree_paths,
    expected_repo_oid_len, is_valid_hex_oid, read_index_gitlink_paths_readonly,
    read_tree_entries_with_types_readonly, FrozenPathPresence,
};
use super::write_support::{build_readonly_aux_git_command, path_for_git_env};
use super::AUX_GIT_TIMEOUT;
use crate::env_fix::ProcessRunner;
use crate::git::reader;
use crate::ipc::{sanitize_diagnostic, AppError};
use crate::platform::{self, ExclusiveTempDir};
use crate::repo_manager::WriteContext;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// 构造多提交 Revert Continue 存在无法可靠预演的后续步骤时的 fail-closed 拒写错误（W3A-R4-P0-03）
fn make_revert_continue_unverifiable_error(ctx: &WriteContext, detail: &str) -> AppError {
    AppError::repo_conflict(
        format!(
            "当前多提交 Revert 存在后续待执行步骤且无法可靠预演其写入路径（{detail}），为防止覆盖本地未跟踪或被忽略文件已拒绝继续执行"
        ),
        Some(ctx.operation_id.clone()),
        Some(ctx.base_state_version),
        Some(ctx.base_index_version),
    )
    .with_sanitized_details(serde_json::json!({
        "reason": "revert_continue_subsequent_steps_unverifiable",
        "detail": detail,
    }))
    .sanitize()
}

/// 去除字节切片首尾 ASCII 空白（仅用于解析 `sequencer/todo` 指令文本行，严禁用于 Git 路径字节）
fn trim_ascii_ws(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// 按原始字节解析 `sequencer/todo` 中的有效非空非注释指令行，仅接受标准 `revert <commit>` 指令（W3A-R7-P1-02）：
/// - 对齐 Git `sequencer.c:2628-2644`，按 ASCII 空白分隔提取动作动词与目标提交标识符，
///   仅对动词与提交标识符做字符集校验，保留描述/提交主题部分原始字节，兼容 `i18n.logOutputEncoding=ISO-8859-1` 等合法非 UTF-8 主题。
pub(super) fn parse_sequencer_todo_revert_specs(bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut specs = Vec::new();
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_ws(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let verb_end = line
            .iter()
            .position(|b| b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let verb = &line[..verb_end];
        if verb != b"revert" {
            return Err(format!(
                "sequencer/todo 包含非 revert 指令 '{}'",
                String::from_utf8_lossy(verb)
            ));
        }
        let mut rest = &line[verb_end..];
        while let Some((&first, tail)) = rest.split_first() {
            if first.is_ascii_whitespace() {
                rest = tail;
            } else {
                break;
            }
        }
        if rest.is_empty() {
            return Err("sequencer/todo 中的 revert 指令缺少目标提交哈希".to_string());
        }
        let spec_end = rest
            .iter()
            .position(|b| b.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let spec_bytes = &rest[..spec_end];
        let Ok(commit_spec) = std::str::from_utf8(spec_bytes) else {
            return Err("sequencer/todo 中的 revert 目标提交标识包含非 UTF-8 字节".to_string());
        };
        if commit_spec.starts_with('-') || commit_spec.starts_with('#') {
            return Err(format!(
                "sequencer/todo 包含不支持的 revert 选项或注释标记 '{commit_spec}'"
            ));
        }
        if commit_spec.chars().any(char::is_control) {
            return Err("sequencer/todo 中的 revert 目标提交标识包含非法控制字符".to_string());
        }
        specs.push(commit_spec.to_string());
    }
    Ok(specs)
}

/// 解析 `sequencer/opts`（如存在）：仅允许安全可控选项，提取可选 `mainline`；遇到自定义策略或未知选项一律 fail-closed 拒绝
async fn read_and_validate_sequencer_opts(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<Option<u32>, AppError> {
    let opts_path = ctx.git_dir.join("sequencer").join("opts");
    let opts_exists = match fs::symlink_metadata(&opts_path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(make_revert_continue_unverifiable_error(
                    ctx,
                    "sequencer/opts 不是常规文件",
                ));
            }
            true
        }
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(err) => {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!("读取 sequencer/opts 元数据失败: {err}"),
            ));
        }
    };
    if !opts_exists {
        return Ok(None);
    }

    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--file"),
        path_for_git_env(&opts_path),
        OsString::from("--list"),
        OsString::from("-z"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 Revert sequencer/opts 已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "解析 sequencer/opts 失败：{}",
                sanitize_diagnostic(out.stderr_lossy().trim())
            ),
        ));
    }

    let mut mainline: Option<u32> = None;
    for rec in out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let (key_b, val_b) = match rec.iter().position(|&b| b == b'\n') {
            Some(pos) => (&rec[..pos], Some(&rec[pos + 1..])),
            None => (rec, None),
        };
        let key = String::from_utf8_lossy(key_b).to_ascii_lowercase();
        let val = val_b
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(str::trim)
            .unwrap_or("");
        match key.as_str() {
            "options.mainline" => {
                let parsed = val.parse::<u32>().ok().filter(|&n| n >= 1).ok_or_else(|| {
                    make_revert_continue_unverifiable_error(
                        ctx,
                        &format!("sequencer/opts 包含非法 mainline 值 '{val}'"),
                    )
                })?;
                mainline = Some(parsed);
            }
            "options.signoff"
            | "options.edit"
            | "options.no-commit"
            | "options.record-origin"
            | "options.allow-empty"
            | "options.allow-empty-message"
            | "options.keep-redundant-commits"
            | "options.gpg-sign"
            | "options.rerere-autoupdate"
            | "options.allow-rerere-auto" => {}
            other => {
                return Err(make_revert_continue_unverifiable_error(
                    ctx,
                    &format!("sequencer/opts 包含不支持安全预演的选项 '{other}'"),
                ));
            }
        }
    }

    Ok(mainline)
}

/// 读取指定提交对象的全部父提交 OID（纯只读）
async fn read_commit_parents_for_continue_sim(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    commit_oid: &str,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=tformat:%P"),
        OsString::from(commit_oid),
        OsString::from("--"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取后续 Revert 提交父节点已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "读取后续提交 {commit_oid} 父提交失败：{}",
                sanitize_diagnostic(out.stderr_lossy().trim())
            ),
        ));
    }
    let parents: Vec<String> = out
        .stdout_lossy()
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .filter(|tok| is_valid_hex_oid(tok))
        .collect();
    Ok(parents)
}

/// 在隔离临时 ODB + 隔离 Index 副本中通过 `git write-tree` 计算当前已解决暂存区对应的起始树 OID（零修改真实 `.git/index`）
async fn compute_current_index_tree_in_isolated_odb(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    temp_index_path: &Path,
    extra_envs: &[(OsString, OsString)],
) -> Result<String, AppError> {
    let live_index_path = ctx.git_dir.join("index");
    let dst_index_path = temp_index_path.to_path_buf();
    let copy_res = tokio::task::spawn_blocking(move || match fs::read(&live_index_path) {
        Ok(bytes) => fs::write(&dst_index_path, bytes).map(|()| true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    })
    .await
    .map_err(|err| {
        make_revert_continue_unverifiable_error(ctx, &format!("等待复制隔离暂存区失败: {err}"))
    })?
    .map_err(|err| {
        make_revert_continue_unverifiable_error(ctx, &format!("复制当前暂存区至隔离文件失败: {err}"))
    })?;

    if !copy_res {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            "当前仓库缺少 .git/index，无法构造 Continue 起始树",
        ));
    }

    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("write-tree"),
    ];
    let mut cmd = build_isolated_odb_aux_git_command(runner, ctx, temp_odb_dir, &args, extra_envs)?;
    cmd.env("GIT_INDEX_FILE", path_for_git_env(temp_index_path));
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "构造 Revert Continue 起始树已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out || !out.success {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "git write-tree 构造 Continue 起始树失败：{}",
                sanitize_diagnostic(out.stderr_lossy().trim())
            ),
        ));
    }
    let tree_oid = out.stdout_lossy().trim().to_ascii_lowercase();
    if !is_valid_hex_oid(&tree_oid) {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            "git write-tree 未输出合法的 Continue 起始树 OID",
        ));
    }
    Ok(tree_oid)
}

/// 判定 Git 相对路径字节是否指向 `.gitattributes`（根目录或任意子目录，ASCII 大小写无关兼容不敏感卷）
/// 或指向仓库工作区内生效的 `core.attributesFile`（W3A-R6-P0-03）
fn is_gitattributes_or_monitored_attr_path(
    raw_path: &[u8],
    monitored_worktree_attr_paths: &HashSet<Vec<u8>>,
) -> bool {
    let base = match raw_path.iter().rposition(|&b| b == b'/') {
        Some(pos) => &raw_path[pos + 1..],
        None => raw_path,
    };
    if base.eq_ignore_ascii_case(b".gitattributes") {
        return true;
    }
    monitored_worktree_attr_paths.iter().any(|p| {
        p.as_slice() == raw_path
            || (p.len() == raw_path.len() && p.eq_ignore_ascii_case(raw_path))
    })
}

/// 最大允许的属性文件符号链接跳转深度（超限视为循环链接并 fail-closed 拒绝）
const MAX_ATTR_SYMLINK_HOPS: usize = 40;

/// 若给定路径位于 `worktree_root`（或其规范路径 `canon_wt`）内部，将其转换为 Git 相对字节路径并登记到监控集合
fn record_worktree_relative_path_if_inside(
    candidate: &Path,
    worktree_root: &Path,
    canon_wt: &Path,
    out_set: &mut HashSet<Vec<u8>>,
) {
    let rel = candidate
        .strip_prefix(canon_wt)
        .or_else(|_| candidate.strip_prefix(worktree_root));
    let Ok(rel) = rel else {
        return;
    };
    let mut git_rel = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                if !git_rel.is_empty() {
                    git_rel.push(b'/');
                }
                git_rel.extend_from_slice(seg.as_encoded_bytes());
            }
            Component::CurDir => {}
            _ => return,
        }
    }
    if !git_rel.is_empty() {
        out_set.insert(git_rel);
    }
}

/// 逐分量追踪属性文件路径（含 `core.attributesFile` 与 Git 实际生效的共享 `info/attributes`），
/// 同时保留配置中的原始路径、全部影响路径解析的符号链接/重解析点分量（含中间目录链接与多跳链接）及最终解析终点（W3A-R6-P0-03）；
/// 遇到符号链接循环、非常规属性文件（含目录）、无法归约的不存在父分量或其他 I/O 异常时 fail-closed 返回错误。
fn collect_monitored_worktree_paths_for_attr_file_sync(
    worktree_root: &Path,
    repo_meta_roots: &[&Path],
    raw_attr_path: &Path,
    out_set: &mut HashSet<Vec<u8>>,
) -> Result<(), String> {
    let canon_wt = fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let abs_start = if raw_attr_path.is_absolute() {
        raw_attr_path.to_path_buf()
    } else {
        worktree_root.join(raw_attr_path)
    };

    // 先按词法保留原始路径及其工作区内全部前缀分量（防止后续步骤修改原始链接或父目录）
    {
        let mut lex = PathBuf::new();
        let mut lex_valid = true;
        for comp in abs_start.components() {
            match comp {
                Component::Prefix(p) => lex.push(p.as_os_str()),
                Component::RootDir => lex.push(comp.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if !lex.pop() {
                        lex_valid = false;
                        break;
                    }
                }
                Component::Normal(seg) => {
                    lex.push(seg);
                    record_worktree_relative_path_if_inside(&lex, worktree_root, &canon_wt, out_set);
                }
            }
        }
        if lex_valid {
            record_worktree_relative_path_if_inside(&lex, worktree_root, &canon_wt, out_set);
        }
    }

    // 逐分量展开所有符号链接与目录重解析点（包括位于工作区外或共享 `.git/info` 中但指向工作区内的链接）
    let mut active_path = abs_start;
    let mut hops: usize = 0;
    loop {
        let mut cur = PathBuf::new();
        let pending: Vec<Component<'_>> = active_path.components().collect();
        let mut idx = 0usize;
        let mut restarted = false;

        while idx < pending.len() {
            match pending[idx] {
                Component::Prefix(p) => {
                    cur.push(p.as_os_str());
                    idx += 1;
                }
                Component::RootDir => {
                    cur.push(Component::RootDir.as_os_str());
                    idx += 1;
                }
                Component::CurDir => {
                    idx += 1;
                }
                Component::ParentDir => {
                    if !cur.pop() {
                        return Err(format!(
                            "属性文件路径 '{}' 包含无法归约的父目录分量，无法可靠确定属性上下文",
                            active_path.display()
                        ));
                    }
                    idx += 1;
                }
                Component::Normal(seg) => {
                    cur.push(seg);
                    idx += 1;
                    record_worktree_relative_path_if_inside(&cur, worktree_root, &canon_wt, out_set);

                    match fs::symlink_metadata(&cur) {
                        Ok(meta) => {
                            let is_symlink = meta.file_type().is_symlink();
                            let is_reparse = if is_symlink {
                                true
                            } else {
                                platform::is_symlink_or_reparse_point(&cur).map_err(|err| {
                                    format!(
                                        "检查属性路径分量 '{}' 重解析点状态失败: {err}",
                                        cur.display()
                                    )
                                })?
                            };
                            if is_reparse {
                                match fs::read_link(&cur) {
                                    Ok(link_target) => {
                                        hops += 1;
                                        if hops > MAX_ATTR_SYMLINK_HOPS {
                                            return Err(
                                                "属性文件路径存在符号链接循环或跳转深度超限，无法可靠确定属性上下文"
                                                    .to_string(),
                                            );
                                        }
                                        let mut next_path = if link_target.is_absolute() {
                                            link_target
                                        } else {
                                            cur.parent()
                                                .map(|p| p.join(&link_target))
                                                .unwrap_or(link_target)
                                        };
                                        for rest_comp in &pending[idx..] {
                                            next_path.push(rest_comp.as_os_str());
                                        }
                                        active_path = next_path;
                                        restarted = true;
                                        break;
                                    }
                                    Err(err) => {
                                        let inside_repo = cur.starts_with(&canon_wt)
                                            || cur.starts_with(worktree_root)
                                            || repo_meta_roots.iter().any(|r| cur.starts_with(r));
                                        if is_symlink || inside_repo || idx == pending.len() {
                                            return Err(format!(
                                                "读取属性文件符号链接或重解析点 '{}' 目标失败: {err}",
                                                cur.display()
                                            ));
                                        }
                                    }
                                }
                            }
                            if idx == pending.len() && !meta.is_file() {
                                return Err(format!(
                                    "属性文件路径 '{}' 解析为非常规文件，无法可靠确定属性上下文",
                                    cur.display()
                                ));
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            // 目标或悬空链接终点当前不存在：按词法登记工作区内剩余路径分量，若含无法归约 `..` 则 fail-closed
                            let mut tail_path = cur.clone();
                            for rest_comp in &pending[idx..] {
                                match rest_comp {
                                    Component::CurDir => {}
                                    Component::ParentDir => {
                                        return Err(format!(
                                            "不存在的属性文件路径 '{}' 在缺失分量后仍含 '..'，无法可靠确定属性上下文",
                                            active_path.display()
                                        ));
                                    }
                                    Component::Normal(s) => {
                                        tail_path.push(s);
                                        record_worktree_relative_path_if_inside(
                                            &tail_path,
                                            worktree_root,
                                            &canon_wt,
                                            out_set,
                                        );
                                    }
                                    Component::Prefix(_) | Component::RootDir => {
                                        return Err("属性文件路径包含非法的嵌套根分量".to_string());
                                    }
                                }
                            }
                            return Ok(());
                        }
                        Err(err) => {
                            return Err(format!(
                                "无法可靠解析属性文件路径 '{}': {err}",
                                cur.display()
                            ));
                        }
                    }
                }
            }
        }

        if !restarted {
            if let Ok(canon_final) = fs::canonicalize(&cur) {
                record_worktree_relative_path_if_inside(
                    &canon_final,
                    worktree_root,
                    &canon_wt,
                    out_set,
                );
            }
            return Ok(());
        }
    }
}

/// 读取仓库生效的 `core.attributesFile` 与 Git 实际共享 `info/attributes` 所涉及的全部工作区内部属性路径、
/// 符号链接分量与解析终点（W3A-R6-P0-03）；无法可靠确定属性上下文时一律 fail-closed 拒绝 Continue。
async fn collect_worktree_core_attributes_paths_readonly(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<HashSet<Vec<u8>>, AppError> {
    let args = [
        OsString::from("--no-optional-locks"),
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--path"),
        OsString::from("--null"),
        OsString::from("--get"),
        OsString::from("core.attributesFile"),
    ];
    let cmd = build_readonly_aux_git_command(runner, ctx, &args, extra_envs)?;
    let out = runner
        .run_command(cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查 core.attributesFile 配置已取消",
            None,
            None,
        ));
    }
    if out.timed_out || out.stream_drain_timed_out {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            "读取 core.attributesFile 配置超时",
        ));
    }

    let configured_attr_path: Option<PathBuf> = if out.success {
        // W3A-R6-P0-03：`--null` 输出仅剥离末尾单个 NUL 协议终止符，绝不裁剪 ASCII 空白，
        // 完整保留合法带前导/尾随空格的属性路径（如 `" rules"`、`"rules "`）
        let raw_path = out.stdout.strip_suffix(b"\0").ok_or_else(|| {
            make_revert_continue_unverifiable_error(
                ctx,
                "git config --path --null 输出缺少 NUL 协议终止符，无法可靠确定 core.attributesFile",
            )
        })?;
        if raw_path.contains(&0) {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                "git config --path --null 输出包含多余 NUL 字节，无法可靠确定 core.attributesFile",
            ));
        }
        if raw_path.is_empty() {
            None
        } else {
            let path_buf = platform::path_buf_from_raw_bytes(raw_path).map_err(|detail| {
                make_revert_continue_unverifiable_error(
                    ctx,
                    &format!("解析 core.attributesFile 原始路径失败：{detail}"),
                )
            })?;
            Some(path_buf)
        }
    } else if out.status_code == Some(1) {
        None
    } else {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "读取 core.attributesFile 配置失败：{}",
                sanitize_diagnostic(out.stderr_lossy().trim())
            ),
        ));
    };

    // W3A-R6-P0-03：向 Git 权威查询实际生效的共享 `info/attributes` 未展开路径（不加 `--path-format=absolute`，
    // 防止 Git 内部 realpath 吞掉中间目录符号链接分量；同时兼容主仓与 linked worktree 共享 common_dir）
    let info_path_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("rev-parse"),
        OsString::from("--git-path"),
        OsString::from("info/attributes"),
    ];
    let info_cmd = build_readonly_aux_git_command(runner, ctx, &info_path_args, extra_envs)?;
    let info_out = runner
        .run_command(info_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if info_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "查询共享 info/attributes 路径已取消",
            None,
            None,
        ));
    }
    if info_out.timed_out || info_out.stream_drain_timed_out || !info_out.success {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "查询 Git 实际生效的 info/attributes 路径失败：{}",
                sanitize_diagnostic(info_out.stderr_lossy().trim())
            ),
        ));
    }
    // 仅移除行协议终止符（`\r\n` 或 `\n`），绝不裁剪路径字节中的合法空白
    let raw_info_path = info_out
        .stdout
        .strip_suffix(b"\r\n")
        .or_else(|| info_out.stdout.strip_suffix(b"\n"))
        .ok_or_else(|| {
            make_revert_continue_unverifiable_error(
                ctx,
                "git rev-parse --git-path info/attributes 输出缺少行终止符，无法可靠确定共享属性路径",
            )
        })?;
    if raw_info_path.is_empty()
        || raw_info_path.contains(&0)
        || raw_info_path.contains(&b'\n')
    {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            "git rev-parse --git-path info/attributes 输出异常，无法可靠确定共享属性路径",
        ));
    }
    let resolved_info_attrs_path =
        platform::path_buf_from_raw_bytes(raw_info_path).map_err(|detail| {
            make_revert_continue_unverifiable_error(
                ctx,
                &format!("解析 Git 实际 info/attributes 路径失败：{detail}"),
            )
        })?;

    let wt_root = ctx.worktree_root.clone();
    let git_dir = ctx.git_dir.clone();
    let common_dir = ctx.common_dir.clone();
    let collected = tokio::task::spawn_blocking(move || -> Result<HashSet<Vec<u8>>, String> {
        let mut out_set = HashSet::new();
        let meta_roots: [&Path; 2] = [git_dir.as_path(), common_dir.as_path()];
        if let Some(attr_path) = configured_attr_path {
            collect_monitored_worktree_paths_for_attr_file_sync(
                &wt_root,
                &meta_roots,
                &attr_path,
                &mut out_set,
            )?;
        }
        // 对 Git 实际生效的共享 `info/attributes` 路径统一执行完整逐分量追踪，
        // 覆盖 `info` 为目录符号链接而 `attributes` 为普通文件或暂不存在的全部场景
        collect_monitored_worktree_paths_for_attr_file_sync(
            &wt_root,
            &meta_roots,
            &resolved_info_attrs_path,
            &mut out_set,
        )?;
        let common_info_attrs_path = common_dir.join("info").join("attributes");
        if common_info_attrs_path != resolved_info_attrs_path {
            collect_monitored_worktree_paths_for_attr_file_sync(
                &wt_root,
                &meta_roots,
                &common_info_attrs_path,
                &mut out_set,
            )?;
        }
        Ok(out_set)
    })
    .await
    .map_err(|err| {
        make_revert_continue_unverifiable_error(
            ctx,
            &format!("等待解析仓库属性文件路径失败: {err}"),
        )
    })?
    .map_err(|detail| make_revert_continue_unverifiable_error(ctx, &detail))?;

    Ok(collected)
}

/// 核查当前步（`HEAD -> cur_tree_oid`）或工作区未暂存改动是否修改了任意有效属性文件（W3A-R6-P0-03）：
/// 在多步 Continue 仍有后续步骤时，属性上下文与真实执行存在脱节风险，保守 fail-closed 拒绝。
async fn ensure_current_step_does_not_modify_attributes_before_subsequent_steps(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    temp_odb_dir: &Path,
    cur_tree_oid: &str,
    monitored_attr_paths: &HashSet<Vec<u8>>,
    extra_envs: &[(OsString, OsString)],
) -> Result<(), AppError> {
    // 1. 检查当前已解决待提交步（`HEAD` -> `cur_tree_oid`）是否触及任意属性文件
    let head_diff_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("--no-renames"),
        OsString::from("--no-commit-id"),
        OsString::from("--name-only"),
        OsString::from("-z"),
        OsString::from("HEAD"),
        OsString::from(cur_tree_oid),
    ];
    let head_diff_cmd = build_isolated_odb_aux_git_command(
        runner,
        ctx,
        temp_odb_dir,
        &head_diff_args,
        extra_envs,
    )?;
    let head_diff_out = runner
        .run_command(head_diff_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if head_diff_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查当前步属性文件变更已取消",
            None,
            None,
        ));
    }
    if head_diff_out.timed_out || head_diff_out.stream_drain_timed_out || !head_diff_out.success {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "比对当前步与 HEAD 的属性文件变更失败：{}",
                sanitize_diagnostic(head_diff_out.stderr_lossy().trim())
            ),
        ));
    }
    for raw in head_diff_out.stdout.split(|&b| b == 0) {
        if !raw.is_empty() && is_gitattributes_or_monitored_attr_path(raw, monitored_attr_paths) {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!(
                    "当前待提交步骤修改了属性文件 '{}' 且后续仍有待执行提交，合并属性上下文可能与真实执行不一致",
                    String::from_utf8_lossy(raw)
                ),
            ));
        }
    }

    // 2. 检查工作区是否存在未暂存的属性文件修改（会导致模拟与真实检出属性上下文偏离）
    let st_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uno"),
    ];
    let st_cmd = build_readonly_aux_git_command(runner, ctx, &st_args, extra_envs)?;
    let st_out = runner
        .run_command(st_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
        .await?;
    if st_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "检查工作区属性文件修改已取消",
            None,
            None,
        ));
    }
    if st_out.timed_out || st_out.stream_drain_timed_out || !st_out.success {
        return Err(make_revert_continue_unverifiable_error(
            ctx,
            &format!(
                "检查工作区属性文件状态失败：{}",
                sanitize_diagnostic(st_out.stderr_lossy().trim())
            ),
        ));
    }
    let mut records = st_out.stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let raw_path = &rec[3..];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _orig = records.next();
        }
        if y != b' '
            && y != b'?'
            && y != b'!'
            && is_gitattributes_or_monitored_attr_path(raw_path, monitored_attr_paths)
        {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!(
                    "工作区存在未暂存的属性文件修改 '{}'，后续步骤合并属性上下文可能与真实执行不一致",
                    String::from_utf8_lossy(raw_path)
                ),
            ));
        }
    }

    Ok(())
}

/// 核验多提交 Revert Continue 的全部后续步骤不会覆盖工作区未跟踪或被忽略文件，并冻结全部预测写入落点（W3A-R4-P0-03）
pub(super) async fn ensure_revert_continue_does_not_overwrite_untracked_or_ignored(
    runner: &ProcessRunner,
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
) -> Result<Vec<(Vec<u8>, FrozenPathPresence)>, AppError> {
    let todo_path = ctx.git_dir.join("sequencer").join("todo");
    let todo_bytes = match fs::read(&todo_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            // 单提交 Revert 仅存在 REVERT_HEAD，无后续 sequencer/todo 步骤
            return Ok(Vec::new());
        }
        Err(err) => {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!("读取 sequencer/todo 失败: {err}"),
            ));
        }
    };

    let todo_specs = parse_sequencer_todo_revert_specs(&todo_bytes)
        .map_err(|detail| make_revert_continue_unverifiable_error(ctx, &detail))?;
    if todo_specs.is_empty() {
        return Ok(Vec::new());
    }

    // 解析 todo 中全部待执行提交 OID
    let mut todo_oids = Vec::with_capacity(todo_specs.len());
    for spec in &todo_specs {
        let resolved = resolve_commit_oid_cancellable(runner, ctx, spec, extra_envs)
            .await?
            .ok_or_else(|| {
                make_revert_continue_unverifiable_error(
                    ctx,
                    &format!("无法解析 sequencer/todo 中的提交 '{spec}'"),
                )
            })?;
        todo_oids.push(resolved);
    }

    let revert_head_path = ctx.git_dir.join("REVERT_HEAD");
    let revert_head_oid = match fs::read_to_string(&revert_head_path) {
        Ok(raw) => {
            let trimmed = raw.trim().to_ascii_lowercase();
            if !is_valid_hex_oid(&trimmed) {
                return Err(make_revert_continue_unverifiable_error(
                    ctx,
                    "REVERT_HEAD 内容不是合法提交 OID",
                ));
            }
            Some(trimmed)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!("读取 REVERT_HEAD 失败: {err}"),
            ));
        }
    };

    // 精确界定本次 `git revert --continue` 即将继续应用的后续提交序列
    let remaining_commits: Vec<String> = match revert_head_oid {
        Some(ref rh_oid) => {
            if todo_oids.first() != Some(rh_oid) {
                return Err(make_revert_continue_unverifiable_error(
                    ctx,
                    "sequencer/todo 首条指令与当前 REVERT_HEAD 不一致，无法可靠确定后续步骤",
                ));
            }
            if todo_oids.len() <= 1 {
                // 当前冲突条目即多提交序列的最后一条，Continue 仅提交已解决的当前步
                return Ok(Vec::new());
            }
            todo_oids[1..].to_vec()
        }
        None => {
            if todo_oids.len() >= 2 {
                // 用户手工提交当前步后，Git sequencer_continue 会跳过首条并继续执行第 2..N 条
                todo_oids[1..].to_vec()
            } else {
                // 仅剩 1 条且无 REVERT_HEAD，保守纳入该条目预演保护
                todo_oids
            }
        }
    };

    // 严格核验 sequencer/opts（遇自定义合并策略或未知选项直接 fail-closed 拒绝）
    let seq_mainline = read_and_validate_sequencer_opts(runner, ctx, extra_envs).await?;

    // W3A-R6-P0-01：采集当前 Index 全部 stage 中的 160000 gitlink，供多步 Continue 共享嵌套仓库边界保护使用
    let mut existing_gitlinks = read_index_gitlink_paths_readonly(runner, ctx, extra_envs).await?;

    let mut protected =
        collect_protected_worktree_paths(runner, ctx, true, true, extra_envs).await?;
    if protected.has_unverifiable_paths() {
        let blocking: Vec<String> = protected.unverifiable_paths().iter().cloned().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "工作区存在无法可靠核验身份的未跟踪或被忽略路径（{preview}），已拒绝继续多提交 Revert 以保护本地文件"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_continue_would_overwrite_untracked_or_ignored",
            "conflictingPaths": blocking,
        })));
    }
    if !protected.is_empty() {
        protected
            .populate_replaceable_tracked_non_dirs_from_index(runner, ctx, extra_envs)
            .await?;
    }

    let empty_tree = if expected_repo_oid_len(&ctx.git_dir, &ctx.common_dir) == 64 {
        "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"
    } else {
        reader::EMPTY_TREE_OID
    };

    let temp_root = ExclusiveTempDir::new("turret-revert-continue-sim").map_err(|err| {
        make_revert_continue_unverifiable_error(
            ctx,
            &format!("创建隔离对象库临时目录失败: {err}"),
        )
    })?;
    let temp_odb_dir = temp_root.path().join("odb");
    let temp_index_path = temp_root.path().join("sim.index");
    let odb_to_create = temp_odb_dir.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&odb_to_create))
        .await
        .map_err(|err| {
            make_revert_continue_unverifiable_error(
                ctx,
                &format!("等待创建隔离对象库目录失败: {err}"),
            )
        })?
        .map_err(|err| {
            make_revert_continue_unverifiable_error(
                ctx,
                &format!("创建隔离对象库目录失败: {err}"),
            )
        })?;

    let mut cur_tree_oid = compute_current_index_tree_in_isolated_odb(
        runner,
        ctx,
        &temp_odb_dir,
        &temp_index_path,
        extra_envs,
    )
    .await?;
    let monitored_attr_paths =
        collect_worktree_core_attributes_paths_readonly(runner, ctx, extra_envs).await?;
    // W3A-R6-P0-03：存在后续步骤时，若当前待提交步或工作区未暂存改动触及有效属性文件，保守拒绝 Continue
    ensure_current_step_does_not_modify_attributes_before_subsequent_steps(
        runner,
        ctx,
        &temp_odb_dir,
        &cur_tree_oid,
        &monitored_attr_paths,
        extra_envs,
    )
    .await?;
    let mut cached_empty_commit_oid: Option<String> = None;

    let mut freeze_targets: HashSet<Vec<u8>> = HashSet::new();
    let mut conflicts: BTreeSet<String> = BTreeSet::new();

    for (step_idx, target_oid) in remaining_commits.iter().enumerate() {
        let has_subsequent_steps = step_idx + 1 < remaining_commits.len();
        let parents =
            read_commit_parents_for_continue_sim(runner, ctx, target_oid, extra_envs).await?;
        // W3A-R6-P1-01：严格对齐 Git `sequencer.c:2169-2195` 主线选择逻辑，
        // 按实际父提交数量校验 `mainline`（允许普通单父提交在混合序列中使用 `mainline=1`）
        let compare_base = if let Some(m) = seq_mainline {
            let idx = usize::try_from(m).unwrap_or(usize::MAX);
            if parents.is_empty() || idx == 0 || idx > parents.len() {
                return Err(make_revert_continue_unverifiable_error(
                    ctx,
                    &format!(
                        "后续提交 {target_oid} 的 mainline={m} 超出实际父提交数量（{}）",
                        parents.len()
                    ),
                ));
            }
            parents[idx - 1].as_str()
        } else if parents.len() > 1 {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!("后续合并提交 {target_oid} 缺少有效的 mainline 配置"),
            ));
        } else {
            parents.first().map(String::as_str).unwrap_or(empty_tree)
        };

        // 1. 收集该步 diff-tree 原始变更路径
        let diff_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("diff-tree"),
            OsString::from("-r"),
            OsString::from("--no-renames"),
            OsString::from("--no-commit-id"),
            OsString::from("--name-only"),
            OsString::from("-z"),
            OsString::from(compare_base),
            OsString::from(target_oid),
        ];
        let diff_cmd =
            build_isolated_odb_aux_git_command(runner, ctx, &temp_odb_dir, &diff_args, extra_envs)?;
        let diff_out = runner
            .run_command(diff_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if diff_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "检查后续 Revert 步骤路径碰撞已取消",
                None,
                None,
            ));
        }
        if diff_out.timed_out || diff_out.stream_drain_timed_out || !diff_out.success {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!(
                    "git diff-tree 分析后续提交 {target_oid} 失败：{}",
                    sanitize_diagnostic(diff_out.stderr_lossy().trim())
                ),
            ));
        }
        let mut diff_parents: HashSet<Vec<u8>> = HashSet::new();
        let mut modified_attr_path: Option<Vec<u8>> = None;
        for raw in diff_out.stdout.split(|&b| b == 0) {
            if raw.is_empty() {
                continue;
            }
            if modified_attr_path.is_none()
                && is_gitattributes_or_monitored_attr_path(raw, &monitored_attr_paths)
            {
                modified_attr_path = Some(raw.to_vec());
            }
            freeze_targets.insert(raw.to_vec());
            if !protected.is_empty() {
                if protected.conflicts_with_target_file(&ctx.worktree_root, raw) {
                    conflicts.insert(String::from_utf8_lossy(raw).into_owned());
                }
                insert_parent_dir_prefixes(raw, &mut diff_parents);
            }
        }
        if !protected.is_empty() {
            for dir in diff_parents {
                if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
                    conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
                }
            }
        }

        // 2. 在隔离 ODB 中为当前模拟树（及无父根提交的空树）构造临时提交对象以兼容 Git 2.44 及更早版本（W3A-R5-P1-01），
        //    再用 `merge-tree --write-tree` 链式推演该步真实落点与目录重命名派生路径
        let cur_commit_oid = match create_isolated_sim_commit_from_tree_readonly(
            runner,
            ctx,
            &temp_odb_dir,
            &cur_tree_oid,
            extra_envs,
        )
        .await
        {
            Ok(oid) => oid,
            Err(SimAuxFailure::Cancelled) => {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id.clone()),
                    "构造后续 Revert 隔离基准提交已取消",
                    None,
                    None,
                ));
            }
            Err(SimAuxFailure::Failed(detail)) => {
                return Err(make_revert_continue_unverifiable_error(ctx, &detail));
            }
        };
        let sim_side2_commit_oid = if parents.is_empty() {
            if let Some(ref existing) = cached_empty_commit_oid {
                existing.clone()
            } else {
                let created = match create_isolated_sim_commit_from_tree_readonly(
                    runner,
                    ctx,
                    &temp_odb_dir,
                    empty_tree,
                    extra_envs,
                )
                .await
                {
                    Ok(oid) => oid,
                    Err(SimAuxFailure::Cancelled) => {
                        return Err(AppError::cancelled(
                            Some(ctx.operation_id.clone()),
                            "构造后续 Revert 根提交隔离空提交已取消",
                            None,
                            None,
                        ));
                    }
                    Err(SimAuxFailure::Failed(detail)) => {
                        return Err(make_revert_continue_unverifiable_error(ctx, &detail));
                    }
                };
                cached_empty_commit_oid = Some(created.clone());
                created
            }
        } else {
            compare_base.to_string()
        };

        let merge_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("merge-tree"),
            OsString::from("--write-tree"),
            OsString::from("--no-messages"),
            OsString::from("--name-only"),
            OsString::from("-z"),
            OsString::from(format!("--merge-base={target_oid}")),
            OsString::from(&cur_commit_oid),
            OsString::from(&sim_side2_commit_oid),
        ];
        let merge_cmd = build_isolated_odb_aux_git_command(
            runner,
            ctx,
            &temp_odb_dir,
            &merge_args,
            extra_envs,
        )?;
        let merge_out = runner
            .run_command(merge_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if merge_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "推演后续 Revert 步骤合并树已取消",
                None,
                None,
            ));
        }
        if merge_out.timed_out || merge_out.stream_drain_timed_out {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                "推演后续步骤 git merge-tree 执行超时",
            ));
        }
        if !matches!(merge_out.status_code, Some(0 | 1)) {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!(
                    "推演后续步骤 git merge-tree 异常退出（{:?}）：{}",
                    merge_out.status_code,
                    sanitize_diagnostic(merge_out.stderr_lossy().trim())
                ),
            ));
        }

        let mut segments = merge_out.stdout.split(|&b| b == 0);
        let raw_tree_oid = segments.next().unwrap_or_default();
        let result_tree_oid = std::str::from_utf8(raw_tree_oid)
            .ok()
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !is_valid_hex_oid(&result_tree_oid) {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                "推演后续步骤 git merge-tree 未输出合法的结果树 OID",
            ));
        }

        let raw_conflict_paths: Vec<Vec<u8>> = segments
            .filter(|path| !path.is_empty())
            .map(|path| path.to_vec())
            .collect();

        // 3. 比对 `cur_tree_oid -> result_tree_oid` 捕获全部实际变更与目录重命名落点
        let sim_diff_args = [
            OsString::from("--no-optional-locks"),
            OsString::from("-c"),
            OsString::from("core.quotePath=false"),
            OsString::from("diff-tree"),
            OsString::from("-r"),
            OsString::from("--no-renames"),
            OsString::from("--no-commit-id"),
            OsString::from("--name-only"),
            OsString::from("-z"),
            OsString::from(&cur_tree_oid),
            OsString::from(&result_tree_oid),
        ];
        let sim_diff_cmd = build_isolated_odb_aux_git_command(
            runner,
            ctx,
            &temp_odb_dir,
            &sim_diff_args,
            extra_envs,
        )?;
        let sim_diff_out = runner
            .run_command(sim_diff_cmd, ctx.cancel.as_ref(), Some(AUX_GIT_TIMEOUT))
            .await?;
        if sim_diff_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "收集后续 Revert 真实落点已取消",
                None,
                None,
            ));
        }
        if sim_diff_out.timed_out || sim_diff_out.stream_drain_timed_out || !sim_diff_out.success {
            return Err(make_revert_continue_unverifiable_error(
                ctx,
                &format!(
                    "git diff-tree 比对后续步骤模拟树失败：{}",
                    sanitize_diagnostic(sim_diff_out.stderr_lossy().trim())
                ),
            ));
        }
        let raw_sim_diff_paths: Vec<Vec<u8>> = sim_diff_out
            .stdout
            .split(|&b| b == 0)
            .filter(|raw| !raw.is_empty())
            .map(|raw| raw.to_vec())
            .collect();

        // 4. W3A-R5-P0-02：将冲突时 `merge-ort` 按模拟提交 OID 合成的 `unique_path` 派生文件名精准投影为
        //    真实 Sequencer 合并侧名称（`HEAD` 与 `parent of <short_oid> (<subject>)` 及递增后缀），
        //    无法可靠重建侧名称或冲突落点时一律 fail-closed 拒绝 Continue
        let projected = match project_conflict_derived_paths_readonly(
            runner,
            ctx,
            &temp_odb_dir,
            merge_out.status_code == Some(1),
            target_oid,
            &cur_commit_oid,
            &sim_side2_commit_oid,
            &result_tree_oid,
            &cur_commit_oid,
            &sim_side2_commit_oid,
            &raw_conflict_paths,
            &raw_sim_diff_paths,
            RealMergeSideLabel::literal("HEAD"),
            None,
            Some(target_oid),
            extra_envs,
        )
        .await
        {
            Ok(p) => p,
            Err(SimAuxFailure::Cancelled) => {
                return Err(AppError::cancelled(
                    Some(ctx.operation_id.clone()),
                    "投影后续 Revert 冲突派生路径已取消",
                    None,
                    None,
                ));
            }
            Err(SimAuxFailure::Failed(detail)) => {
                return Err(make_revert_continue_unverifiable_error(ctx, &detail));
            }
        };

        let mut conflict_parents: HashSet<Vec<u8>> = HashSet::new();
        for raw in &raw_conflict_paths {
            let path = projected
                .sim_to_real
                .get(raw)
                .map(Vec::as_slice)
                .unwrap_or(raw.as_slice());
            freeze_targets.insert(path.to_vec());
            if !protected.is_empty() {
                if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
                    conflicts.insert(String::from_utf8_lossy(path).into_owned());
                }
                insert_parent_dir_prefixes(path, &mut conflict_parents);
            }
        }
        if !protected.is_empty() {
            for dir in conflict_parents {
                if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
                    conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
                }
            }
            for family in &projected.derived_families {
                conflicts.extend(find_protected_paths_matching_derived_family(
                    &protected, family,
                ));
            }
        }

        let mut sim_parents: HashSet<Vec<u8>> = HashSet::new();
        for raw in &raw_sim_diff_paths {
            let path = projected
                .sim_to_real
                .get(raw)
                .map(Vec::as_slice)
                .unwrap_or(raw.as_slice());
            freeze_targets.insert(path.to_vec());
            if !protected.is_empty() {
                if protected.conflicts_with_target_file(&ctx.worktree_root, path) {
                    conflicts.insert(String::from_utf8_lossy(path).into_owned());
                }
                insert_parent_dir_prefixes(path, &mut sim_parents);
            }
        }
        if !protected.is_empty() {
            for dir in sim_parents {
                if protected.conflicts_with_target_dir(&ctx.worktree_root, &dir) {
                    conflicts.insert(String::from_utf8_lossy(&dir).into_owned());
                }
            }
        }

        // 4b. W3A-R6-P0-01：在隔离 ODB 内枚举本步模拟结果树，复用共享 gitlink 与嵌套仓库边界保护检查目标、祖先与后代关系
        let step_raw_tree = read_tree_entries_with_types_readonly(
            runner,
            ctx,
            &result_tree_oid,
            Some(&temp_odb_dir),
            extra_envs,
        )
        .await
        .map_err(|err| {
            if err.code == crate::ipc::AppErrorCode::Cancelled {
                err
            } else {
                make_revert_continue_unverifiable_error(
                    ctx,
                    &format!("扫描后续步骤模拟结果树失败：{}", err.message),
                )
            }
        })?;
        let mut step_projected_entries: Vec<(String, String, Vec<u8>)> =
            Vec::with_capacity(step_raw_tree.len() + raw_conflict_paths.len());
        let mut step_seen_paths: HashSet<Vec<u8>> = HashSet::with_capacity(step_raw_tree.len());
        let mut step_new_gitlinks: Vec<Vec<u8>> = Vec::new();
        for (mode, obj_type, raw_path) in step_raw_tree {
            if raw_path.is_empty() {
                continue;
            }
            let path = projected
                .sim_to_real
                .get(&raw_path)
                .cloned()
                .unwrap_or(raw_path);
            if mode == "160000" {
                step_new_gitlinks.push(path.clone());
            }
            step_seen_paths.insert(path.clone());
            step_projected_entries.push((mode, obj_type, path));
        }
        for raw in &raw_conflict_paths {
            let path = projected
                .sim_to_real
                .get(raw)
                .cloned()
                .unwrap_or_else(|| raw.clone());
            if !path.is_empty() && step_seen_paths.insert(path.clone()) {
                step_projected_entries.push(("100644".to_string(), "blob".to_string(), path));
            }
        }
        let wt_for_gitlink = ctx.worktree_root.clone();
        let gitlinks_for_step = existing_gitlinks.clone();
        let op_id_g = ctx.operation_id.clone();
        let base_s_g = ctx.base_state_version;
        let base_i_g = ctx.base_index_version;
        let (step_protected_nested, _step_gitlink_frozen) =
            tokio::task::spawn_blocking(move || {
                check_gitlink_and_nested_repo_transitions_sync(
                    &wt_for_gitlink,
                    &gitlinks_for_step,
                    &step_projected_entries,
                    &op_id_g,
                    base_s_g,
                    base_i_g,
                    "继续 Revert",
                    "revert_continue_gitlink_or_nested_repo_blocked",
                )
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("校验 Revert Continue 嵌套仓库边界失败: {err}"))
            })??;
        freeze_targets.extend(step_protected_nested);
        existing_gitlinks.extend(step_new_gitlinks);

        // W3A-R6-P0-03：若本步触及任意 `.gitattributes`（或工作区内 `core.attributesFile`）且仍有后续步骤，
        // 因预演使用的 `GIT_WORK_TREE` 仍停留在操作开始前的属性快照，无法保证后续步骤的合并驱动/冲突判定
        // （如 `merge=union` vs `merge=text`）与真实执行一致，保守 fail-closed 拒绝 Continue（避免误判提前 break 漏检覆盖）
        if has_subsequent_steps {
            let attr_hit = modified_attr_path
                .as_deref()
                .or_else(|| {
                    raw_sim_diff_paths
                        .iter()
                        .chain(raw_conflict_paths.iter())
                        .chain(projected.sim_to_real.values())
                        .find(|p| {
                            is_gitattributes_or_monitored_attr_path(
                                p.as_slice(),
                                &monitored_attr_paths,
                            )
                        })
                        .map(Vec::as_slice)
                });
            if let Some(attr_path) = attr_hit {
                return Err(make_revert_continue_unverifiable_error(
                    ctx,
                    &format!(
                        "后续步骤 {target_oid} 修改了属性文件 '{}' 且其后仍有未执行提交，合并属性上下文可能与真实执行不一致",
                        String::from_utf8_lossy(attr_path)
                    ),
                ));
            }
        }

        // 若该步骤本身将产生合并冲突暂停，Git sequencer 会在此停下，无需继续推演其后未执行步骤
        if merge_out.status_code == Some(1) {
            break;
        }
        cur_tree_oid = result_tree_oid;
    }

    if !conflicts.is_empty() {
        let blocking: Vec<String> = conflicts.into_iter().collect();
        let preview = blocking.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
        return Err(AppError::repo_conflict(
            format!(
                "继续多提交 Revert 的后续步骤将覆盖工作区中的未跟踪或被忽略本地路径（{preview}），已拒绝继续以保护本地文件"
            ),
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "revert_continue_would_overwrite_untracked_or_ignored",
            "conflictingPaths": blocking,
        })));
    }

    let wt_root = ctx.worktree_root.clone();
    tokio::task::spawn_blocking(move || capture_frozen_path_presences_sync(&wt_root, &freeze_targets))
        .await
        .map_err(|err| {
            AppError::internal_error(format!("采集 Revert Continue 后续落点冻结基线失败: {err}"))
        })?
}
