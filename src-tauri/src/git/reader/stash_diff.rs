//! Stash 单文件只读 Diff 预览：
//! - 按原始字节 old/new 路径与 `index <old_oid>..<new_oid>` 对象身份双重精确匹配区块（彻底防含空格、` b/`、换行和非 UTF-8 文件名污染，W3A-R2-P1-03）；
//! - 支持 TypeChange（如普通文件 `100644` ↔ 符号链接 `120000`）删除侧与新增侧双区块校验合并，空匹配或缺失父提交一律 fail-closed 报错（W3A-R3-P1-14）；
//! - 有界子进程 stdout 内存预算独立区分受控截断、自然失败与信号异常退出（W3A-R2-P1-04 / W3A-R3-P1-02）；
//! - 按最终返回的 UTF-8 文本重新计算字节阈值，确保绝不超出 512 KiB 安全上限（W3A-R2-P1-04）。

use super::diff_parse::{
    parse_diff_git_header_paths_raw, parse_minus_plus_path_bytes, split_diff_sections,
    unquote_git_diff_path_bytes,
};
use super::{
    build_readonly_git_command, decode_repo_path_bytes, normalize_raw_oid, read_git_object_size,
    GitRepoBinding, TrackedRawDiffEntry, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::ProcessRunner;
use crate::ipc::{
    AppError, DiffTruncatedReason, StashFileDiffPreview, StashFileEntry, StashFileSource,
};
use crate::platform;
use crate::thresholds;
use std::ffi::OsString;

/// Stash 单文件 Diff 子进程 stdout 硬捕获内存上限（1 MiB：完整容纳恰好 512 KiB 文本及 Diff 元数据，同时严防超大输出 OOM）
const MAX_STASH_DIFF_CAPTURE_BYTES: usize = 1024 * 1024;

/// 预检单侧 Git 对象体积超过此硬上限（4 MiB）时，直接跳过全量 `git diff` 并返回安全摘要
const MAX_STASH_DIFF_OBJECT_BYTES: u64 = 4 * 1024 * 1024;

/// 按 Unicode 标量值安全截断单行文本至不超过 `max_chars` 个标量（避免超长混淆/压缩单行卡死前端渲染）
fn truncate_line_to_max_chars(line: &str, max_chars: usize) -> String {
    const SUFFIX: &str = "…（单行超长已截断）";
    let suffix_chars = thresholds::count_line_chars(SUFFIX);
    if max_chars <= suffix_chars {
        return line.chars().take(max_chars).collect();
    }
    let keep = max_chars - suffix_chars;
    let mut out: String = line.chars().take(keep).collect();
    out.push_str(SUFFIX);
    out
}

/// 单个 `diff --git` 区块提取出的原始字节路径、文件模式与对象身份元数据
struct RawSectionIdentity {
    header_paths: Option<(Vec<u8>, Vec<u8>)>,
    explicit_old_path: Option<Vec<u8>>,
    explicit_new_path: Option<Vec<u8>>,
    saw_new_file_mode: bool,
    saw_deleted_file_mode: bool,
    new_file_mode: Option<String>,
    deleted_file_mode: Option<String>,
    old_oid: Option<String>,
    new_oid: Option<String>,
    has_index_line: bool,
    is_binary: bool,
}

fn inspect_diff_section_identity_raw(sec_lines: &[&[u8]]) -> RawSectionIdentity {
    let mut id = RawSectionIdentity {
        header_paths: None,
        explicit_old_path: None,
        explicit_new_path: None,
        saw_new_file_mode: false,
        saw_deleted_file_mode: false,
        new_file_mode: None,
        deleted_file_mode: None,
        old_oid: None,
        new_oid: None,
        has_index_line: false,
        is_binary: sec_lines.iter().any(|l| l.contains(&0)),
    };

    for &line in sec_lines {
        if line.starts_with(b"@@ -") {
            break;
        }
        if line.starts_with(b"diff --git ") {
            id.header_paths = parse_diff_git_header_paths_raw(line);
        } else if let Some(rest) = line.strip_prefix(b"new file mode ") {
            id.saw_new_file_mode = true;
            let mode = String::from_utf8_lossy(rest).trim().to_string();
            if !mode.is_empty() {
                id.new_file_mode = Some(mode);
            }
        } else if let Some(rest) = line.strip_prefix(b"deleted file mode ") {
            id.saw_deleted_file_mode = true;
            let mode = String::from_utf8_lossy(rest).trim().to_string();
            if !mode.is_empty() {
                id.deleted_file_mode = Some(mode);
            }
        } else if let Some(rest) = line.strip_prefix(b"rename from ") {
            id.explicit_old_path = Some(unquote_git_diff_path_bytes(rest));
        } else if let Some(rest) = line.strip_prefix(b"rename to ") {
            id.explicit_new_path = Some(unquote_git_diff_path_bytes(rest));
        } else if let Some(rest) = line.strip_prefix(b"copy from ") {
            id.explicit_old_path = Some(unquote_git_diff_path_bytes(rest));
        } else if let Some(rest) = line.strip_prefix(b"copy to ") {
            id.explicit_new_path = Some(unquote_git_diff_path_bytes(rest));
        } else if let Some(rest) = line.strip_prefix(b"--- ") {
            if id.explicit_old_path.is_none() {
                id.explicit_old_path = parse_minus_plus_path_bytes(rest, b"a/");
            }
        } else if let Some(rest) = line.strip_prefix(b"+++ ") {
            if id.explicit_new_path.is_none() {
                id.explicit_new_path = parse_minus_plus_path_bytes(rest, b"b/");
            }
        } else if let Some(rest) = line.strip_prefix(b"index ") {
            id.has_index_line = true;
            let rest_str = String::from_utf8_lossy(rest);
            if let Some(oids_tok) = rest_str.split_ascii_whitespace().next() {
                if let Some((left_oid, right_oid)) = oids_tok.split_once("..") {
                    id.old_oid = normalize_raw_oid(left_oid);
                    id.new_oid = normalize_raw_oid(right_oid);
                }
            }
        } else if (line.starts_with(b"Binary files ") && line.ends_with(b" differ"))
            || line == b"GIT binary patch"
        {
            id.is_binary = true;
        }
    }
    id
}

/// 比较短/长十六进制对象 OID（`index` 行常为缩写前缀，`matched_raw` 为完整 40/64 位 OID）
fn oid_prefix_matches(section_oid: Option<&str>, expected_full_oid: Option<&str>) -> bool {
    match (section_oid, expected_full_oid) {
        (None, None) => true,
        (Some(sec), Some(exp)) => {
            let s = sec.to_ascii_lowercase();
            let e = exp.to_ascii_lowercase();
            e.starts_with(&s) || s.starts_with(&e)
        }
        _ => false,
    }
}

/// 将单个区块的原始字节行列表序列化为 `\n` 分隔的字节缓冲区
fn join_section_lines(sec_lines: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in sec_lines {
        if !out.is_empty() {
            out.push(b'\n');
        }
        out.extend_from_slice(line);
    }
    out
}

/// 从 `git diff` 原始字节中严格按原始 old/new 路径、文件模式与对象身份筛选唯一属于目标文件的 `diff --git` 区块（W3A-R2-P1-03 / W3A-R3-P1-14）：
/// - 彻底免疫目录转换时 `item/x b/item` 等含空格、` b/`、换行与非 UTF-8 路径的二进制区块污染；
/// - 对 TypeChange（如普通文件 `100644` ↔ 符号链接 `120000`）分别校验删除侧（`deleted file mode <old_mode>`, `index <old>..0000000`）
///   与新增侧（`new file mode <new_mode>`, `index 0000000..<new>`），按删除侧 + `\n` + 新增侧合并输出；
/// - 匹配数为 0 或 TypeChange 在未限流时缺失任意一侧一律返回 `Err`，绝不静默返回空成功。
#[allow(clippy::too_many_arguments)]
pub(crate) fn extract_exact_target_diff_sections(
    raw_bytes: &[u8],
    target_raw_bytes: &[u8],
    expected_old_raw_bytes: Option<&[u8]>,
    expected_old_oid: Option<&str>,
    expected_new_oid: Option<&str>,
    is_type_change: bool,
    expected_old_mode: Option<&str>,
    expected_new_mode: Option<&str>,
    capture_limit_exceeded: bool,
) -> Result<(Vec<u8>, bool), AppError> {
    let target_display = String::from_utf8_lossy(target_raw_bytes);
    let sections = split_diff_sections(raw_bytes);
    if sections.is_empty() {
        return Err(AppError::git_error(
            format!("读取 Stash 文件 '{target_display}' Diff 预览未匹配到任何有效差异区块"),
            None,
            None,
            None,
            None,
            None,
        ));
    }

    let expected_old = expected_old_raw_bytes.unwrap_or(target_raw_bytes);

    if is_type_change {
        let mut deleted_section: Option<Vec<u8>> = None;
        let mut added_section: Option<Vec<u8>> = None;
        let mut any_binary = false;

        for sec_lines in sections {
            let id = inspect_diff_section_identity_raw(&sec_lines);
            let resolved_old = id
                .explicit_old_path
                .as_deref()
                .or_else(|| id.header_paths.as_ref().map(|(o, _)| o.as_slice()));
            let resolved_new = id
                .explicit_new_path
                .as_deref()
                .or_else(|| id.header_paths.as_ref().map(|(_, n)| n.as_slice()));

            if id.saw_deleted_file_mode && deleted_section.is_none() {
                let path_ok = resolved_old == Some(expected_old)
                    && id.header_paths.as_ref().is_none_or(|(o, n)| {
                        o.as_slice() == expected_old && n.as_slice() == expected_old
                    });
                let mode_ok = expected_old_mode
                    .is_none_or(|exp| id.deleted_file_mode.as_deref() == Some(exp));
                let oid_ok = if id.has_index_line && expected_old_oid.is_some() {
                    oid_prefix_matches(id.old_oid.as_deref(), expected_old_oid)
                        && id.new_oid.is_none()
                } else {
                    true
                };
                if path_ok && mode_ok && oid_ok {
                    if id.is_binary {
                        any_binary = true;
                    }
                    deleted_section = Some(join_section_lines(&sec_lines));
                }
            } else if id.saw_new_file_mode && added_section.is_none() {
                let path_ok = resolved_new == Some(target_raw_bytes)
                    && id.header_paths.as_ref().is_none_or(|(o, n)| {
                        o.as_slice() == target_raw_bytes && n.as_slice() == target_raw_bytes
                    });
                let mode_ok = expected_new_mode
                    .is_none_or(|exp| id.new_file_mode.as_deref() == Some(exp));
                let oid_ok = if id.has_index_line && expected_new_oid.is_some() {
                    id.old_oid.is_none()
                        && oid_prefix_matches(id.new_oid.as_deref(), expected_new_oid)
                } else {
                    true
                };
                if path_ok && mode_ok && oid_ok {
                    if id.is_binary {
                        any_binary = true;
                    }
                    added_section = Some(join_section_lines(&sec_lines));
                }
            }
        }

        let matched_sections =
            usize::from(deleted_section.is_some()) + usize::from(added_section.is_some());
        if matched_sections == 0 {
            return Err(AppError::git_error(
                format!(
                    "读取 Stash TypeChange 文件 '{target_display}' Diff 预览未匹配到有效区块（路径、模式或对象身份失配）"
                ),
                None,
                None,
                None,
                None,
                None,
            ));
        }
        if !capture_limit_exceeded && (deleted_section.is_none() || added_section.is_none()) {
            return Err(AppError::git_error(
                format!(
                    "读取 Stash TypeChange 文件 '{target_display}' Diff 预览不完整：缺少删除侧或新增侧差异区块"
                ),
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let mut merged = Vec::new();
        if let Some(del_bytes) = deleted_section {
            merged.extend_from_slice(&del_bytes);
        }
        if let Some(add_bytes) = added_section {
            if !merged.is_empty() {
                merged.push(b'\n');
            }
            merged.extend_from_slice(&add_bytes);
        }
        return Ok((merged, any_binary));
    }

    let mut matched_bytes = Vec::new();
    let mut matched_sections = 0usize;
    let mut any_binary = false;

    for sec_lines in sections {
        let id = inspect_diff_section_identity_raw(&sec_lines);

        // 1. 解析区块唯一确认的 (old_path_bytes, new_path_bytes)
        let resolved_old = id
            .explicit_old_path
            .as_deref()
            .or_else(|| id.header_paths.as_ref().map(|(o, _)| o.as_slice()));
        let resolved_new = id
            .explicit_new_path
            .as_deref()
            .or_else(|| id.header_paths.as_ref().map(|(_, n)| n.as_slice()));

        let path_verified = if id.saw_new_file_mode {
            // 新增文件：`old` 侧可缺失（/dev/null），`new` 侧必须精确等于目标原始字节，若头行已解析则双侧均为目标
            resolved_new == Some(target_raw_bytes)
                && id.header_paths.as_ref().is_none_or(|(o, n)| {
                    o.as_slice() == target_raw_bytes && n.as_slice() == target_raw_bytes
                })
        } else if id.saw_deleted_file_mode {
            // 删除文件：`new` 侧可缺失（/dev/null），`old` 侧必须精确等于预期旧路径（通常即目标路径）
            resolved_old == Some(expected_old)
                && id.header_paths.as_ref().is_none_or(|(o, n)| {
                    o.as_slice() == expected_old && n.as_slice() == expected_old
                })
        } else {
            // 修改 / 重命名 / 复制：必须同时唯一确认 old 与 new 原始字节
            resolved_old == Some(expected_old) && resolved_new == Some(target_raw_bytes)
        };

        if !path_verified {
            continue;
        }

        // 2. 若区块包含 `index <old>..<new>` 且调用方持有权威对象身份，核对对象身份前缀精确匹配
        if id.has_index_line && (expected_old_oid.is_some() || expected_new_oid.is_some()) {
            let oid_matches = oid_prefix_matches(id.old_oid.as_deref(), expected_old_oid)
                && oid_prefix_matches(id.new_oid.as_deref(), expected_new_oid);
            if !oid_matches {
                continue;
            }
        }

        matched_sections += 1;
        if id.is_binary {
            any_binary = true;
        }
        for line in sec_lines {
            if !matched_bytes.is_empty() {
                matched_bytes.push(b'\n');
            }
            matched_bytes.extend_from_slice(line);
        }
    }

    if matched_sections == 0 {
        return Err(AppError::git_error(
            format!(
                "读取 Stash 文件 '{target_display}' Diff 预览未匹配到目标差异区块（路径或对象身份不匹配）"
            ),
            None,
            None,
            None,
            None,
            None,
        ));
    }

    Ok((matched_bytes, any_binary))
}

/// 读取单个 Stash 文件的受三阈值保护且内存有界的 Unified Diff 预览（W3A-R2-P1-03 / W3A-R2-P1-04 / W3A-R3-P1-02 / W3A-R3-P1-14）
#[allow(clippy::too_many_arguments)]
pub(super) async fn read_stash_file_diff_preview_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_commit_oid: &str,
    stash_oid: &str,
    index_parent_oid: Option<&str>,
    untracked_parent_oid: Option<&str>,
    target_file: &StashFileEntry,
    matched_raw: Option<&TrackedRawDiffEntry>,
    empty_tree_oid: &str,
) -> Result<StashFileDiffPreview, AppError> {
    let (base_oid, target_oid) = match target_file.source {
        StashFileSource::Untracked => {
            let Some(third_parent) = untracked_parent_oid else {
                return Err(AppError::git_error(
                    format!(
                        "无法读取未跟踪文件 '{}' 的 Diff 预览：目标 Stash（OID {stash_oid}）缺少第 3 父提交",
                        target_file.display_path
                    ),
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            };
            (empty_tree_oid, third_parent)
        }
        StashFileSource::IndexOnly => {
            let Some(second_parent) = index_parent_oid else {
                return Err(AppError::git_error(
                    format!(
                        "无法读取独有暂存文件 '{}' 的 Diff 预览：目标 Stash（OID {stash_oid}）缺少第 2 父提交",
                        target_file.display_path
                    ),
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            };
            (base_commit_oid, second_parent)
        }
        StashFileSource::Worktree => (base_commit_oid, stash_oid),
    };

    // 预检：对新增/删除的大对象提前核查体积，超大对象跳过完整 diff 防止无谓内存与 CPU 消耗
    if let Some(raw_entry) = matched_raw {
        let mut oversized_blob_bytes: Option<u64> = None;
        for oid in [raw_entry.old_oid.as_deref(), raw_entry.new_oid.as_deref()]
            .into_iter()
            .flatten()
        {
            if !oid.bytes().all(|b| b == b'0') {
                if let Ok(Some(sz)) = read_git_object_size(runner, binding, oid, None).await {
                    if sz > MAX_STASH_DIFF_OBJECT_BYTES {
                        oversized_blob_bytes =
                            Some(oversized_blob_bytes.map_or(sz, |prev| prev.max(sz)));
                    }
                }
            }
        }
        if let Some(blob_bytes) = oversized_blob_bytes {
            return Ok(StashFileDiffPreview {
                repo_path: target_file.repo_path.clone(),
                display_path: target_file.display_path.clone(),
                source: target_file.source,
                is_untracked: target_file.is_untracked,
                is_index_only: target_file.is_index_only,
                is_binary: false,
                truncated: true,
                truncated_reasons: vec![DiffTruncatedReason::MaxBytes],
                diff_text: format!(
                    "文件内容过大（约 {} 字节，超出安全预览上限），已降级为摘要模式",
                    blob_bytes
                ),
                total_lines: 1,
            });
        }
    }

    let decoded_target = decode_repo_path_bytes(&target_file.repo_path)?;
    let target_raw_bytes = matched_raw
        .map(|r| r.new_path_bytes.as_slice())
        .unwrap_or(decoded_target.as_slice());
    let expected_old_raw_bytes = matched_raw.and_then(|r| {
        if matches!(r.status_code, b'R' | b'C') {
            Some(r.old_path_bytes.as_slice())
        } else {
            None
        }
    });
    let expected_old_oid = matched_raw.and_then(|r| r.old_oid.as_deref());
    let expected_new_oid = matched_raw.and_then(|r| r.new_oid.as_deref());
    let is_type_change = matched_raw.is_some_and(TrackedRawDiffEntry::is_type_change);
    let expected_old_mode = matched_raw.and_then(|r| r.old_mode.as_deref());
    let expected_new_mode = matched_raw.and_then(|r| r.new_mode.as_deref());

    let mut path_specs: Vec<OsString> = Vec::with_capacity(2);
    let mut detect_copies = false;
    if let Some(raw_entry) = matched_raw {
        if matches!(raw_entry.status_code, b'R' | b'C') {
            detect_copies = raw_entry.status_code == b'C';
            if let Ok(old_p) = platform::path_buf_from_raw_bytes(&raw_entry.old_path_bytes) {
                path_specs.push(old_p.into_os_string());
            }
        }
        if let Ok(new_p) = platform::path_buf_from_raw_bytes(&raw_entry.new_path_bytes) {
            path_specs.push(new_p.into_os_string());
        }
    }
    if path_specs.is_empty() {
        let path_buf =
            platform::path_buf_from_raw_bytes(&decoded_target).map_err(AppError::invalid_input)?;
        path_specs.push(path_buf.into_os_string());
    }

    let mut args = vec![
        OsString::from("diff"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--src-prefix=a/"),
        OsString::from("--dst-prefix=b/"),
        OsString::from(if detect_copies { "-C" } else { "-M" }),
        OsString::from(base_oid),
        OsString::from(target_oid),
        OsString::from("--"),
    ];
    args.extend(path_specs);

    let cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &[],
        &args,
    )?;
    let bounded = runner
        .run_command_with_stdout_limit(
            cmd,
            None,
            Some(READONLY_GIT_TIMEOUT),
            MAX_STASH_DIFF_CAPTURE_BYTES,
        )
        .await?;
    if bounded.output.cancelled {
        return Err(AppError::cancelled(
            None,
            "读取 Stash 文件 Diff 预览已取消",
            None,
            None,
        ));
    }
    if bounded.output.timed_out || bounded.output.stream_drain_timed_out {
        return Err(bounded.output.to_git_error(
            &format!(
                "读取 Stash 文件 '{}' Diff 预览超时",
                target_file.display_path
            ),
            None,
        ));
    }
    // W3A-R2-P1-04 / W3A-R3-P1-02：严禁将命令真实非零失败或信号异常退出掩盖为成功，仅在 `controlled_truncation == true` 时接受受控限流截断
    if !bounded.output.success && !bounded.controlled_truncation {
        return Err(bounded.output.to_git_error(
            &format!(
                "读取 Stash 文件 '{}' Diff 预览失败",
                target_file.display_path
            ),
            None,
        ));
    }
    let capture_limit_exceeded = bounded.stdout_limit_reached;

    // 精确筛选目标单文件区块，防止特殊路径（含空格、` b/`、换行、非 UTF-8）及目录转换混入子文件，同时完整支持 TypeChange 双侧合并
    let (filtered_bytes, section_is_binary) = extract_exact_target_diff_sections(
        &bounded.output.stdout,
        target_raw_bytes,
        expected_old_raw_bytes,
        expected_old_oid,
        expected_new_oid,
        is_type_change,
        expected_old_mode,
        expected_new_mode,
        capture_limit_exceeded,
    )?;

    if section_is_binary || filtered_bytes.contains(&0) {
        return Ok(StashFileDiffPreview {
            repo_path: target_file.repo_path.clone(),
            display_path: target_file.display_path.clone(),
            source: target_file.source,
            is_untracked: target_file.is_untracked,
            is_index_only: target_file.is_index_only,
            is_binary: true,
            truncated: false,
            truncated_reasons: Vec::new(),
            diff_text: format!("二进制文件变更（{}）", target_file.display_path),
            total_lines: 1,
        });
    }

    // W3A-R2-P1-04：必须按最终返回的 UTF-8 文本实际字节长度计算阈值（含非法 UTF-8 字节膨胀为 U+FFFD 后的真实字节数）
    let raw_text = String::from_utf8_lossy(&filtered_bytes);
    let total_utf8_bytes = raw_text.len();
    let mut total_lines = 0usize;
    let mut max_line_chars = 0usize;
    for line in raw_text.lines() {
        total_lines = total_lines.saturating_add(1);
        let chars_len = thresholds::count_line_chars(line);
        if chars_len > max_line_chars {
            max_line_chars = chars_len;
        }
    }

    let eval = thresholds::evaluate_diff_limits(total_lines, total_utf8_bytes, max_line_chars);
    let mut truncated_reasons = eval.reasons;
    if capture_limit_exceeded && !truncated_reasons.contains(&DiffTruncatedReason::MaxBytes) {
        truncated_reasons.push(DiffTruncatedReason::MaxBytes);
    }
    let truncated = capture_limit_exceeded || eval.summary_only;

    if !truncated {
        return Ok(StashFileDiffPreview {
            repo_path: target_file.repo_path.clone(),
            display_path: target_file.display_path.clone(),
            source: target_file.source,
            is_untracked: target_file.is_untracked,
            is_index_only: target_file.is_index_only,
            is_binary: false,
            truncated: false,
            truncated_reasons: Vec::new(),
            diff_text: raw_text.into_owned(),
            total_lines: u32::try_from(total_lines).unwrap_or(u32::MAX),
        });
    }

    // 超限时严格遵循全部三项阈值边界生成有界 UTF-8 预览（总行数、总 UTF-8 字节与单行 Unicode 标量数均受控）
    let limits = thresholds::current_diff_thresholds();
    let mut kept_lines: Vec<String> = Vec::new();
    let mut kept_bytes = 0usize;
    for line in raw_text.lines() {
        if kept_lines.len() >= limits.max_diff_lines {
            break;
        }
        let safe_line = if thresholds::count_line_chars(line) > limits.max_diff_line_chars {
            truncate_line_to_max_chars(line, limits.max_diff_line_chars)
        } else {
            line.to_string()
        };
        let extra_bytes = if kept_lines.is_empty() {
            safe_line.len()
        } else {
            safe_line.len().saturating_add(1)
        };
        if kept_bytes.saturating_add(extra_bytes) > limits.max_diff_bytes {
            break;
        }
        kept_bytes = kept_bytes.saturating_add(extra_bytes);
        kept_lines.push(safe_line);
    }

    let diff_text = if kept_lines.is_empty() {
        format!(
            "文件 '{}' 变更内容超出安全预览阈值，已降级为摘要模式",
            target_file.display_path
        )
    } else {
        kept_lines.join("\n")
    };

    Ok(StashFileDiffPreview {
        repo_path: target_file.repo_path.clone(),
        display_path: target_file.display_path.clone(),
        source: target_file.source,
        is_untracked: target_file.is_untracked,
        is_index_only: target_file.is_index_only,
        is_binary: false,
        truncated: true,
        truncated_reasons,
        diff_text,
        total_lines: u32::try_from(total_lines).unwrap_or(u32::MAX),
    })
}
