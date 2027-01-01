//! 字节级原始 Unified Diff 切片、路径转义与单 Hunk 校验实现（100% 保留 LF/CRLF 与无末尾换行标记）

use super::{git_apply_args_for_action, BuiltHunkPatch, HunkDiscardUnselectedSpec};
use crate::git::reader::Sha256;
use crate::ipc::{AppError, HunkAction};

/// 按 `\n` 切分原始字节，完整保留每一行的原始 `\r` 与 `\n` 结尾字节
fn split_lines_keep_ending(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            lines.push(&bytes[start..=idx]);
            start = idx + 1;
        }
    }
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }
    lines
}

/// 仅用于解析 Diff 元数据头行（非正文内容）时剥离末尾 `\n` 与可选 `\r`
fn strip_meta_eol(line: &[u8]) -> &[u8] {
    let without_lf = line.strip_suffix(b"\n").unwrap_or(line);
    without_lf.strip_suffix(b"\r").unwrap_or(without_lf)
}

/// 将原始字节路径格式化为 `git apply` 可无损解析的补丁路径（必要时按 Git C-style 规则转义）
pub fn format_git_patch_path(prefix: &[u8], raw_path_bytes: &[u8]) -> Vec<u8> {
    let needs_quote = raw_path_bytes.is_empty()
        || raw_path_bytes.first() == Some(&b' ')
        || raw_path_bytes.last() == Some(&b' ')
        || raw_path_bytes
            .iter()
            .any(|&b| b == b'"' || b == b'\\' || b < 0x20 || b == 0x7f)
        || std::str::from_utf8(raw_path_bytes).is_err();

    if !needs_quote {
        let mut out = Vec::with_capacity(prefix.len() + raw_path_bytes.len());
        out.extend_from_slice(prefix);
        out.extend_from_slice(raw_path_bytes);
        return out;
    }

    let mut out = Vec::with_capacity(prefix.len() + raw_path_bytes.len() + 8);
    out.push(b'"');
    for &b in prefix.iter().chain(raw_path_bytes.iter()) {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'"' => out.extend_from_slice(b"\\\""),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            0x07 => out.extend_from_slice(b"\\a"),
            0x08 => out.extend_from_slice(b"\\b"),
            0x0c => out.extend_from_slice(b"\\f"),
            0x0b => out.extend_from_slice(b"\\v"),
            b if !(0x20..0x7f).contains(&b) => {
                out.push(b'\\');
                out.push(b'0' + ((b >> 6) & 7));
                out.push(b'0' + ((b >> 3) & 7));
                out.push(b'0' + (b & 7));
            }
            _ => out.push(b),
        }
    }
    out.push(b'"');
    out
}

/// 为未跟踪普通文本文件无损构造标准 Unified Diff 字节（完整保留 LF/CRLF、特殊路径与无末尾换行标记）
pub fn build_untracked_file_unified_diff(
    raw_path_bytes: &[u8],
    mode: u32,
    file_bytes: &[u8],
) -> Vec<u8> {
    let a_path = format_git_patch_path(b"a/", raw_path_bytes);
    let b_path = format_git_patch_path(b"b/", raw_path_bytes);

    let mut out = Vec::with_capacity(file_bytes.len().saturating_add(256));
    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&a_path);
    out.push(b' ');
    out.extend_from_slice(&b_path);
    out.push(b'\n');
    out.extend_from_slice(format!("new file mode {mode:06o}\n").as_bytes());
    out.extend_from_slice(b"--- /dev/null\n");
    out.extend_from_slice(b"+++ ");
    out.extend_from_slice(&b_path);
    out.push(b'\n');

    if file_bytes.is_empty() {
        return out;
    }

    let lines = split_lines_keep_ending(file_bytes);
    let has_trailing_newline = file_bytes.ends_with(b"\n");
    let count = lines.len();
    let range = if count == 1 {
        "1".to_string()
    } else {
        format!("1,{count}")
    };
    out.extend_from_slice(format!("@@ -0,0 +{range} @@\n").as_bytes());

    for line in lines {
        out.push(b'+');
        out.extend_from_slice(line);
    }
    if !has_trailing_newline {
        out.extend_from_slice(b"\n\\ No newline at end of file\n");
    }
    out
}

/// 无损反解 Git C-style 引号路径字节为原始路径字节序列
fn unquote_git_path_bytes(raw: &[u8]) -> Vec<u8> {
    if raw.len() < 2 || raw[0] != b'"' || raw[raw.len() - 1] != b'"' {
        return raw.to_vec();
    }
    let inner = &raw[1..raw.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0usize;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            i += 1;
            match inner[i] {
                b'\\' => {
                    out.push(b'\\');
                    i += 1;
                }
                b'"' => {
                    out.push(b'"');
                    i += 1;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 1;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 1;
                }
                b't' => {
                    out.push(b'\t');
                    i += 1;
                }
                b'a' => {
                    out.push(0x07);
                    i += 1;
                }
                b'b' => {
                    out.push(0x08);
                    i += 1;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 1;
                }
                b'v' => {
                    out.push(0x0b);
                    i += 1;
                }
                b'0'..=b'3'
                    if i + 2 < inner.len()
                        && (b'0'..=b'7').contains(&inner[i + 1])
                        && (b'0'..=b'7').contains(&inner[i + 2]) =>
                {
                    let val = ((inner[i] - b'0') << 6)
                        | ((inner[i + 1] - b'0') << 3)
                        | (inner[i + 2] - b'0');
                    out.push(val);
                    i += 3;
                }
                other => {
                    out.push(other);
                    i += 1;
                }
            }
        } else {
            out.push(inner[i]);
            i += 1;
        }
    }
    out
}

/// 解析 `--- ` / `+++ ` 路径字节（剥离尾随 `\t` 时间戳定界与 `a/` / `b/` 前缀，`/dev/null` 返回 `None`）
fn parse_header_path_bytes(raw: &[u8], expected_prefix: &[u8]) -> Option<Vec<u8>> {
    let token = raw.split(|&b| b == b'\t').next().unwrap_or(raw);
    if token == b"/dev/null" {
        return None;
    }
    let unquoted = unquote_git_path_bytes(token);
    if unquoted == b"/dev/null" {
        return None;
    }
    Some(
        unquoted
            .strip_prefix(expected_prefix)
            .unwrap_or(&unquoted)
            .to_vec(),
    )
}

/// 判定 `diff --git ...` 头行是否命中目标原始字节路径
fn diff_git_header_matches_target(header_meta: &[u8], target_raw_bytes: &[u8]) -> bool {
    let mut suffix = Vec::with_capacity(3 + target_raw_bytes.len());
    suffix.extend_from_slice(b" b/");
    suffix.extend_from_slice(target_raw_bytes);
    if header_meta.ends_with(&suffix) {
        return true;
    }
    let quoted_b = format_git_patch_path(b"b/", target_raw_bytes);
    let mut quoted_suffix = Vec::with_capacity(1 + quoted_b.len());
    quoted_suffix.push(b' ');
    quoted_suffix.extend_from_slice(&quoted_b);
    if header_meta.ends_with(&quoted_suffix) {
        return true;
    }
    if let Some(pos) = header_meta.windows(2).rposition(|w| w == b" \"") {
        let candidate = unquote_git_path_bytes(&header_meta[pos + 1..]);
        if candidate.strip_prefix(b"b/") == Some(target_raw_bytes) {
            return true;
        }
    }
    false
}

/// 解析 `@@ -old_start[,old_count] +new_start[,new_count] @@<suffix>` 完整坐标与尾缀（含原始行尾字节）
fn parse_hunk_header_full(raw_line: &[u8]) -> Option<(u32, u32, u32, u32, &[u8])> {
    let rest = raw_line.strip_prefix(b"@@ -")?;
    let end_idx = rest.windows(3).position(|w| w == b" @@")?;
    let range_str = std::str::from_utf8(&rest[..end_idx]).ok()?;
    let (old_part, new_with_plus) = range_str.split_once(' ')?;
    let new_part = new_with_plus.strip_prefix('+')?;
    let (os, oc) = parse_range_pair(old_part)?;
    let (ns, nc) = parse_range_pair(new_part)?;
    let suffix = &rest[end_idx + 3..];
    Some((os, oc, ns, nc, suffix))
}

fn parse_range_pair(part: &str) -> Option<(u32, u32)> {
    if let Some((s, c)) = part.split_once(',') {
        Some((s.parse::<u32>().ok()?, c.parse::<u32>().ok()?))
    } else {
        Some((part.parse::<u32>().ok()?, 1))
    }
}

/// 按 Unified Diff 规范格式化单侧范围（count == 1 省略 `,1`，count == 0 或 >1 显式输出 `{start},{count}`）
fn format_hunk_range(start: u32, count: u32) -> String {
    if count == 1 {
        start.to_string()
    } else {
        format!("{start},{count}")
    }
}

/// 将单块起始行号按前序未选块净行数变化做有界重算（防止下溢/溢出导致错位补丁）
fn adjust_hunk_start(base_start: u32, delta: i64) -> Result<u32, AppError> {
    let adjusted = i64::from(base_start) + delta;
    if adjusted < 0 || adjusted > i64::from(u32::MAX) {
        return Err(AppError::invalid_input(format!(
            "单块补丁坐标重算越界（base={base_start}, delta={delta}），原始 Diff 可能已损坏，已拒绝写入"
        )));
    }
    Ok(adjusted as u32)
}

/// 构造校正起始坐标后的单块 `@@ -old +new @@<suffix>` 头行字节（保留原始函数上下文尾缀与行尾字节）
fn build_adjusted_hunk_header(
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    suffix: &[u8],
) -> Vec<u8> {
    let old_range = format_hunk_range(old_start, old_count);
    let new_range = format_hunk_range(new_start, new_count);
    let mut header = Vec::with_capacity(old_range.len() + new_range.len() + suffix.len() + 12);
    header.extend_from_slice(b"@@ -");
    header.extend_from_slice(old_range.as_bytes());
    header.extend_from_slice(b" +");
    header.extend_from_slice(new_range.as_bytes());
    header.extend_from_slice(b" @@");
    header.extend_from_slice(suffix);
    if !header.ends_with(b"\n") {
        header.push(b'\n');
    }
    header
}

/// 检查文件模式是否属于不支持文本 Hunk 的非普通文件（符号链接 `120000` 或子模块 `160000`）
fn is_non_regular_mode(mode_bytes: &[u8]) -> bool {
    let trimmed = std::str::from_utf8(mode_bytes).map(str::trim).unwrap_or("");
    matches!(trimmed, "120000" | "160000")
}

struct RawHunkBlock<'a> {
    header_line: &'a [u8],
    header_suffix: &'a [u8],
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    body_lines: Vec<&'a [u8]>,
}

struct RawFileSection<'a> {
    diff_git_line: Option<&'a [u8]>,
    new_file_mode_line: Option<&'a [u8]>,
    deleted_file_mode_line: Option<&'a [u8]>,
    old_mode: Option<Vec<u8>>,
    new_mode: Option<Vec<u8>>,
    minus_line: Option<&'a [u8]>,
    plus_line: Option<&'a [u8]>,
    old_path: Option<Vec<u8>>,
    new_path: Option<Vec<u8>>,
    diff_header_matches_target: bool,
    is_binary: bool,
    is_rename_or_copy: bool,
    is_non_regular_mode: bool,
    hunks: Vec<RawHunkBlock<'a>>,
}

/// 将原始 Diff 字节按 `diff --git ` 切分为单文件区块列表
fn split_raw_sections(raw_diff_bytes: &[u8]) -> Vec<Vec<&[u8]>> {
    let lines = split_lines_keep_ending(raw_diff_bytes);
    if lines.is_empty() {
        return Vec::new();
    }
    let mut sections: Vec<Vec<&[u8]>> = Vec::new();
    for line in lines {
        if line.starts_with(b"diff --git ") {
            sections.push(vec![line]);
        } else if let Some(last) = sections.last_mut() {
            last.push(line);
        } else {
            sections.push(vec![line]);
        }
    }
    sections
}

fn parse_raw_section<'a>(
    lines: &[&'a [u8]],
    target_raw_bytes: &[u8],
) -> Result<RawFileSection<'a>, AppError> {
    let contains_nul = lines.iter().any(|line| line.contains(&0));
    let mut section = RawFileSection {
        diff_git_line: None,
        new_file_mode_line: None,
        deleted_file_mode_line: None,
        old_mode: None,
        new_mode: None,
        minus_line: None,
        plus_line: None,
        old_path: None,
        new_path: None,
        diff_header_matches_target: false,
        is_binary: contains_nul,
        is_rename_or_copy: false,
        is_non_regular_mode: false,
        hunks: Vec::new(),
    };

    let mut in_hunk = false;
    let mut current_hunk: Option<RawHunkBlock<'a>> = None;

    for &raw_line in lines {
        if !in_hunk {
            if let Some((os, oc, ns, nc, suffix)) = parse_hunk_header_full(raw_line) {
                in_hunk = true;
                current_hunk = Some(RawHunkBlock {
                    header_line: raw_line,
                    header_suffix: suffix,
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    body_lines: Vec::new(),
                });
                continue;
            }
            let meta = strip_meta_eol(raw_line);

            if meta.starts_with(b"diff --git ") {
                section.diff_git_line = Some(raw_line);
                if diff_git_header_matches_target(meta, target_raw_bytes) {
                    section.diff_header_matches_target = true;
                }
            } else if let Some(mode) = meta.strip_prefix(b"new file mode ") {
                section.new_file_mode_line = Some(raw_line);
                section.new_mode = Some(mode.to_vec());
                if is_non_regular_mode(mode) {
                    section.is_non_regular_mode = true;
                }
            } else if let Some(mode) = meta.strip_prefix(b"deleted file mode ") {
                section.deleted_file_mode_line = Some(raw_line);
                section.old_mode = Some(mode.to_vec());
                if is_non_regular_mode(mode) {
                    section.is_non_regular_mode = true;
                }
            } else if let Some(mode) = meta.strip_prefix(b"old mode ") {
                section.old_mode = Some(mode.to_vec());
                if is_non_regular_mode(mode) {
                    section.is_non_regular_mode = true;
                }
            } else if let Some(mode) = meta.strip_prefix(b"new mode ") {
                section.new_mode = Some(mode.to_vec());
                if is_non_regular_mode(mode) {
                    section.is_non_regular_mode = true;
                }
            } else if let Some(rest) = meta.strip_prefix(b"index ") {
                let mut parts = rest.split(|&b| b == b' ').filter(|p| !p.is_empty());
                let _oids = parts.next();
                if let Some(mode) = parts.next() {
                    if is_non_regular_mode(mode) {
                        section.is_non_regular_mode = true;
                    }
                }
            } else if meta.starts_with(b"rename from ")
                || meta.starts_with(b"rename to ")
                || meta.starts_with(b"copy from ")
                || meta.starts_with(b"copy to ")
            {
                section.is_rename_or_copy = true;
            } else if let Some(path) = meta.strip_prefix(b"--- ") {
                section.minus_line = Some(raw_line);
                section.old_path = parse_header_path_bytes(path, b"a/");
            } else if let Some(path) = meta.strip_prefix(b"+++ ") {
                section.plus_line = Some(raw_line);
                section.new_path = parse_header_path_bytes(path, b"b/");
            } else if (meta.starts_with(b"Binary files ") && meta.ends_with(b" differ"))
                || meta == b"GIT binary patch"
            {
                section.is_binary = true;
            }
            continue;
        }

        // 已在 Hunk 内：遇到下一个合法 Hunk 头则切入新 Hunk
        if raw_line.starts_with(b"@@ -") {
            if let Some((os, oc, ns, nc, suffix)) = parse_hunk_header_full(raw_line) {
                if let Some(done) = current_hunk.take() {
                    section.hunks.push(done);
                }
                current_hunk = Some(RawHunkBlock {
                    header_line: raw_line,
                    header_suffix: suffix,
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    body_lines: Vec::new(),
                });
                continue;
            }
        }

        if let Some(hunk) = current_hunk.as_mut() {
            hunk.body_lines.push(raw_line);
        }
    }

    if let Some(done) = current_hunk {
        section.hunks.push(done);
    }

    Ok(section)
}

/// 单个 Hunk 体统计计数（用于校验 Unified Diff 行数不变量与可靠定位锚点）
struct ValidatedHunkStats {
    context_lines: u32,
    deleted_lines: u32,
    added_lines: u32,
}

/// 校验单个 Hunk 体是否满足 Unified Diff 行数与无末尾换行标记不变量
fn validate_raw_hunk_block(hunk: &RawHunkBlock<'_>) -> Result<ValidatedHunkStats, AppError> {
    if !hunk.header_line.ends_with(b"\n") {
        return Err(AppError::invalid_input(
            "原始 Diff 的 Hunk 头行缺少换行符，已拒绝构造补丁",
        ));
    }

    let mut counted_old = 0u32;
    let mut counted_new = 0u32;
    let mut context_lines = 0u32;
    let mut deleted_lines = 0u32;
    let mut added_lines = 0u32;
    let mut last_was_content_line = false;

    for &line in &hunk.body_lines {
        if line.contains(&0) {
            return Err(AppError::invalid_input(
                "Hunk 内容包含 NUL 字节，已按二进制文件拒绝文本局部写入",
            ));
        }
        let Some(&prefix) = line.first() else {
            return Err(AppError::invalid_input(
                "原始 Diff 的 Hunk 体中存在空行前缀异常，已拒绝构造补丁",
            ));
        };
        match prefix {
            b' ' => {
                if !line.ends_with(b"\n") {
                    return Err(AppError::invalid_input(
                        "原始 Diff 上下文行缺少换行终止符，已拒绝构造补丁",
                    ));
                }
                counted_old = counted_old.saturating_add(1);
                counted_new = counted_new.saturating_add(1);
                context_lines = context_lines.saturating_add(1);
                last_was_content_line = true;
            }
            b'-' => {
                if !line.ends_with(b"\n") {
                    return Err(AppError::invalid_input(
                        "原始 Diff 删除行缺少换行终止符，已拒绝构造补丁",
                    ));
                }
                counted_old = counted_old.saturating_add(1);
                deleted_lines = deleted_lines.saturating_add(1);
                last_was_content_line = true;
            }
            b'+' => {
                if !line.ends_with(b"\n") {
                    return Err(AppError::invalid_input(
                        "原始 Diff 新增行缺少换行终止符，已拒绝构造补丁",
                    ));
                }
                counted_new = counted_new.saturating_add(1);
                added_lines = added_lines.saturating_add(1);
                last_was_content_line = true;
            }
            b'\\' => {
                if !last_was_content_line {
                    return Err(AppError::invalid_input(
                        "原始 Diff 中“无末尾换行”标记位置非法，已拒绝构造补丁",
                    ));
                }
                let meta = strip_meta_eol(line);
                if !meta.starts_with(b"\\ ") {
                    return Err(AppError::invalid_input(
                        "原始 Diff 中存在无法识别的反斜杠元行，已拒绝构造补丁",
                    ));
                }
                last_was_content_line = false;
            }
            _ => {
                return Err(AppError::invalid_input(
                    "原始 Diff Hunk 体包含非法行前缀，已拒绝构造补丁",
                ));
            }
        }
    }

    if counted_old != hunk.old_count || counted_new != hunk.new_count {
        return Err(AppError::invalid_input(format!(
            "原始 Diff Hunk 行数计数与头声明不一致（期望 -{},+{}，实际 -{},+{}），已拒绝构造补丁",
            hunk.old_count, hunk.new_count, counted_old, counted_new
        )));
    }

    Ok(ValidatedHunkStats {
        context_lines,
        deleted_lines,
        added_lines,
    })
}

/// 校验并提取指定目标路径的第 `hunk_index` 个 Hunk，拼装标准无损 Unified Patch 字节
pub(super) fn extract_single_hunk_patch_bytes(
    raw_diff_bytes: &[u8],
    target_raw_bytes: &[u8],
    action: HunkAction,
    hunk_index: u32,
    hunk_id: String,
) -> Result<BuiltHunkPatch, AppError> {
    let raw_sections = split_raw_sections(raw_diff_bytes);
    if raw_sections.is_empty() {
        return Err(AppError::invalid_input(
            "目标文件在当前基准下没有可应用的文本差异",
        ));
    }

    let mut parsed_sections = Vec::with_capacity(raw_sections.len());
    for sec in &raw_sections {
        parsed_sections.push(parse_raw_section(sec, target_raw_bytes)?);
    }

    // 同路径出现删除+新增双区段表示 TypeChange（如普通文件与符号链接互换），严禁文本 Hunk 局部写入
    if parsed_sections.len() > 1 {
        let has_del_for_target = parsed_sections.iter().any(|s| {
            s.deleted_file_mode_line.is_some()
                && !s.is_rename_or_copy
                && (s.old_path.as_deref() == Some(target_raw_bytes) || s.diff_header_matches_target)
        });
        let has_new_for_target = parsed_sections.iter().any(|s| {
            s.new_file_mode_line.is_some()
                && !s.is_rename_or_copy
                && (s.new_path.as_deref() == Some(target_raw_bytes) || s.diff_header_matches_target)
        });
        if has_del_for_target && has_new_for_target {
            return Err(AppError::invalid_input(
                "文件类型变更（如普通文件与符号链接互换）不支持单块 Hunk 局部写入，请改用文件级操作",
            ));
        }
    }

    let chosen_idx = parsed_sections
        .iter()
        .position(|s| s.new_path.as_deref() == Some(target_raw_bytes))
        .or_else(|| {
            parsed_sections
                .iter()
                .position(|s| s.diff_header_matches_target)
        })
        .or_else(|| {
            parsed_sections
                .iter()
                .position(|s| s.old_path.as_deref() == Some(target_raw_bytes))
        })
        .ok_or_else(|| {
            AppError::invalid_input("原始 Diff 中未找到与目标路径匹配的差异区块，已拒绝写入")
        })?;

    let section = &parsed_sections[chosen_idx];

    if section.is_binary {
        return Err(AppError::invalid_input(
            "二进制文件不支持文本 Hunk 局部写入，请改用文件级操作",
        ));
    }
    if section.is_rename_or_copy {
        return Err(AppError::invalid_input(
            "重命名或复制文件暂不支持单块 Hunk 局部写入，请改用文件级操作",
        ));
    }
    if section.is_non_regular_mode {
        return Err(AppError::invalid_input(
            "符号链接或子模块条目不支持文本 Hunk 局部写入，请改用文件级操作",
        ));
    }
    if section.hunks.is_empty() {
        let mode_only = section.old_mode.is_some()
            && section.new_mode.is_some()
            && section.old_mode != section.new_mode;
        if mode_only {
            return Err(AppError::invalid_input(
                "纯文件权限变更不包含文本 Hunk，不支持块级写入，请改用文件级操作",
            ));
        }
        return Err(AppError::invalid_input(
            "该文件差异不包含可局部应用的文本 Hunk，请改用文件级操作",
        ));
    }

    // P0-02：原始侧为 /dev/null（或声明 new file mode）的整文件新增补丁，反向应用会永久删除工作区唯一副本并绕过废纸篓，一律拒绝 Discard
    if action == HunkAction::Discard
        && (section.old_path.is_none() || section.new_file_mode_line.is_some())
    {
        return Err(AppError::invalid_input(
            "原始侧为 /dev/null 的整文件新增差异（含未跟踪或 git add -N 意图新增文件）禁止执行块级 Discard，以防反向应用绕过废纸篓永久删除工作区唯一副本",
        ));
    }

    let total_hunks = u32::try_from(section.hunks.len()).unwrap_or(u32::MAX);
    let target_idx = hunk_index as usize;
    let target_hunk = section.hunks.get(target_idx).ok_or_else(|| {
        AppError::invalid_input(format!(
            "请求的 Hunk 索引 {hunk_index} 超出范围（当前文件共 {total_hunks} 个 Hunk）"
        ))
    })?;

    // P0-01：逐块核验前序未选 Hunk 计数合法性并累计其净行数变化（new_count - old_count）
    let mut prior_delta: i64 = 0;
    for prev_hunk in &section.hunks[..target_idx] {
        let _ = validate_raw_hunk_block(prev_hunk)?;
        prior_delta = prior_delta
            .checked_add(i64::from(prev_hunk.new_count) - i64::from(prev_hunk.old_count))
            .ok_or_else(|| {
                AppError::invalid_input("前序 Hunk 行数偏移累计溢出，已拒绝构造补丁")
            })?;
    }

    let target_stats = validate_raw_hunk_block(target_hunk)?;
    if target_stats.added_lines == 0 && target_stats.deleted_lines == 0 {
        return Err(AppError::invalid_input(
            "目标 Hunk 不包含任何增删行，已拒绝构造空补丁",
        ));
    }

    // P1-01：拒绝零上下文且无删除锚点的非空文件纯插入补丁（防止 `diff.context=0` 时定位漂移到文件末尾）
    if section.old_path.is_some()
        && target_hunk.old_start > 0
        && target_stats.context_lines == 0
        && target_stats.deleted_lines == 0
    {
        return Err(AppError::invalid_input(
            "目标 Hunk 缺少上下文行与原始定位锚点（零上下文纯插入），无法可靠定位补丁位置，已拒绝局部写入",
        ));
    }
    // 反向应用（Unstage / Discard）同样需要新侧定位锚点，拒绝零上下文纯删除且非整文件清空
    if matches!(action, HunkAction::Unstage | HunkAction::Discard)
        && section.new_path.is_some()
        && target_hunk.new_start > 0
        && target_stats.context_lines == 0
        && target_stats.added_lines == 0
    {
        return Err(AppError::invalid_input(
            "目标 Hunk 缺少上下文行与目标侧定位锚点（零上下文纯删除），无法可靠定位反向补丁位置，已拒绝局部写入",
        ));
    }

    // P0-01：参考 Git add-patch.c 按正反向操作重算单块补丁起始坐标，彻底消除重复上下文错位命中未选块
    // - 正向 Stage 应用于旧侧文件（未应用前序块）：old_start 不变，new_start 扣除 prior_delta；
    // - 反向 Unstage/Discard 应用于新侧文件（包含前序块）：new_start 不变，old_start 加上 prior_delta。
    let (adj_old_start, adj_new_start) = match action {
        HunkAction::Stage => (
            target_hunk.old_start,
            adjust_hunk_start(target_hunk.new_start, -prior_delta)?,
        ),
        HunkAction::Unstage | HunkAction::Discard => (
            adjust_hunk_start(target_hunk.old_start, prior_delta)?,
            target_hunk.new_start,
        ),
    };
    let adjusted_header = build_adjusted_hunk_header(
        adj_old_start,
        target_hunk.old_count,
        adj_new_start,
        target_hunk.new_count,
        target_hunk.header_suffix,
    );

    let diff_git_line = section.diff_git_line.ok_or_else(|| {
        AppError::invalid_input("原始 Diff 缺少标准 `diff --git` 头行，已拒绝构造补丁")
    })?;
    let minus_line = section.minus_line.ok_or_else(|| {
        AppError::invalid_input("原始 Diff 缺少标准 `---` 源路径头行，已拒绝构造补丁")
    })?;
    let plus_line = section.plus_line.ok_or_else(|| {
        AppError::invalid_input("原始 Diff 缺少标准 `+++` 目标路径头行，已拒绝构造补丁")
    })?;

    let mut patch_bytes = Vec::with_capacity(
        diff_git_line.len()
            + minus_line.len()
            + plus_line.len()
            + adjusted_header.len()
            + target_hunk
                .body_lines
                .iter()
                .map(|line| line.len())
                .sum::<usize>()
            + 64,
    );

    patch_bytes.extend_from_slice(diff_git_line);
    if !patch_bytes.ends_with(b"\n") {
        patch_bytes.push(b'\n');
    }

    // 仅在整文件新增或整文件删除时保留 mode 元数据；普通多 Hunk 修改不挟带权限变更
    if let Some(new_mode_line) = section.new_file_mode_line {
        patch_bytes.extend_from_slice(new_mode_line);
        if !patch_bytes.ends_with(b"\n") {
            patch_bytes.push(b'\n');
        }
    } else if let Some(del_mode_line) = section.deleted_file_mode_line {
        patch_bytes.extend_from_slice(del_mode_line);
        if !patch_bytes.ends_with(b"\n") {
            patch_bytes.push(b'\n');
        }
    }

    patch_bytes.extend_from_slice(minus_line);
    if !patch_bytes.ends_with(b"\n") {
        patch_bytes.push(b'\n');
    }
    patch_bytes.extend_from_slice(plus_line);
    if !patch_bytes.ends_with(b"\n") {
        patch_bytes.push(b'\n');
    }

    let mut hunk_hasher = Sha256::new();
    patch_bytes.extend_from_slice(&adjusted_header);
    hunk_hasher.update(target_hunk.header_line);

    for &line in &target_hunk.body_lines {
        patch_bytes.extend_from_slice(line);
        hunk_hasher.update(line);
        if line.starts_with(b"\\") && !line.ends_with(b"\n") {
            patch_bytes.push(b'\n');
        }
    }

    let is_deleted_file_recreation = action == HunkAction::Discard
        && section.new_path.is_none()
        && section.old_path.is_some();

    // P0-R6-01 / P0-R6-02：为常规已跟踪文件的单块 Discard 计算精确未选区域行区间规格（前缀、后缀与夹心上下文行）
    let discard_unselected_spec = if action == HunkAction::Discard && !is_deleted_file_recreation {
        let mut ops: Vec<(u8, bool)> = Vec::with_capacity(target_hunk.body_lines.len());
        for &line in &target_hunk.body_lines {
            if line.starts_with(b"\\") {
                if let Some(last) = ops.last_mut() {
                    last.1 = true;
                }
            } else if let Some(&tag) = line.first() {
                if matches!(tag, b' ' | b'-' | b'+') {
                    ops.push((tag, false));
                }
            }
        }
        let leading_ctx = ops
            .iter()
            .take_while(|&&(tag, no_nl)| tag == b' ' && !no_nl)
            .count();
        let trailing_ctx = ops[leading_ctx..]
            .iter()
            .rev()
            .take_while(|&&(tag, _)| tag == b' ')
            .count();
        let core_end = ops.len().saturating_sub(trailing_ctx);
        let core = &ops[leading_ctx..core_end];

        let mut changed_new_lines = 0u64;
        let mut changed_old_lines = 0u64;
        let mut orig_inner_ctx_offsets = Vec::new();
        let mut result_inner_ctx_offsets = Vec::new();
        for &(tag, no_nl) in core {
            match tag {
                b' ' => {
                    if !no_nl {
                        orig_inner_ctx_offsets.push(changed_new_lines);
                        result_inner_ctx_offsets.push(changed_old_lines);
                    }
                    changed_new_lines = changed_new_lines.saturating_add(1);
                    changed_old_lines = changed_old_lines.saturating_add(1);
                }
                b'+' => {
                    changed_new_lines = changed_new_lines.saturating_add(1);
                }
                b'-' => {
                    changed_old_lines = changed_old_lines.saturating_add(1);
                }
                _ => {}
            }
        }

        let prefix_lines = if target_hunk.new_count == 0 {
            u64::from(adj_new_start)
        } else {
            u64::from(adj_new_start.saturating_sub(1)).saturating_add(leading_ctx as u64)
        };

        Some(HunkDiscardUnselectedSpec {
            prefix_lines,
            changed_new_lines,
            changed_old_lines,
            orig_inner_ctx_offsets,
            result_inner_ctx_offsets,
        })
    } else {
        None
    };

    Ok(BuiltHunkPatch {
        patch_bytes,
        hunk_index,
        hunk_id,
        total_hunks,
        hunk_sha256: hunk_hasher.finalize_hex(),
        git_apply_args: git_apply_args_for_action(action),
        is_deleted_file_recreation,
        discard_unselected_spec,
    })
}
