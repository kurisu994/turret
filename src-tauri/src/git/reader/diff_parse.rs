//! Unified Diff 段落拆分、合并与解析。

use super::{
    normalize_raw_oid, unquote_git_diff_path, ParsedDiffHunk, ParsedUnifiedDiff, RawParsedSection,
};
use crate::ipc::DiffKind;
use crate::ipc::DiffLine;
use crate::ipc::DiffLineKind;

/// 将原始字节按 `\n` 拆分为逐行切片并剥离末尾 `\r`（避免尾部换行产生虚假空行）
pub(super) fn split_raw_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let mut end = idx;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            out.push(&bytes[start..end]);
            start = idx + 1;
        }
    }
    if start < bytes.len() {
        let mut end = bytes.len();
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
        out.push(&bytes[start..end]);
    }
    out
}

/// 按 `diff --git ` 边界拆分原始差异为单文件区块列表
pub(super) fn split_diff_sections(raw_bytes: &[u8]) -> Vec<Vec<&[u8]>> {
    let lines = split_raw_lines(raw_bytes);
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

pub(super) fn is_target_deleted_section(section: &RawParsedSection, target_path: &str) -> bool {
    section.saw_deleted_file_mode
        && !section.is_rename
        && (section.old_path.as_deref() == Some(target_path) || section.diff_header_matches_target)
}

pub(super) fn is_target_new_section(section: &RawParsedSection, target_path: &str) -> bool {
    section.saw_new_file_mode
        && !section.is_rename
        && (section.new_path.as_deref() == Some(target_path) || section.diff_header_matches_target)
}

pub(super) fn find_typechange_section_pair(
    sections: &[RawParsedSection],
    target_path: &str,
) -> Option<(usize, usize)> {
    let del_idx = sections
        .iter()
        .position(|sec| is_target_deleted_section(sec, target_path))?;
    let new_idx = sections
        .iter()
        .enumerate()
        .position(|(idx, sec)| idx != del_idx && is_target_new_section(sec, target_path))?;
    Some((del_idx, new_idx))
}

/// 合并同一逻辑路径的 TypeChange 删除区段与新增区段（保留双侧 mode/path/hunks 并连续重编 `hunk_index` 与 `hunk_id`）
pub(super) fn merge_typechange_sections(
    del_sec: RawParsedSection,
    new_sec: RawParsedSection,
    target_path: &str,
) -> RawParsedSection {
    let mut merged_hunks = Vec::with_capacity(del_sec.hunks.len() + new_sec.hunks.len());
    for mut hunk in del_sec.hunks.into_iter().chain(new_sec.hunks) {
        let next_index = u32::try_from(merged_hunks.len()).unwrap_or(u32::MAX);
        let next_id = format!("hunk-{next_index}");
        hunk.hunk_index = next_index;
        hunk.hunk_id = next_id.clone();
        for line in &mut hunk.lines {
            line.hunk_id = next_id.clone();
        }
        merged_hunks.push(hunk);
    }

    let binary_notice = match (del_sec.binary_notice, new_sec.binary_notice) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    RawParsedSection {
        old_mode: del_sec.old_mode.or(new_sec.old_mode),
        new_mode: new_sec.new_mode.or(del_sec.new_mode),
        old_oid: del_sec.old_oid.or(new_sec.old_oid),
        new_oid: new_sec.new_oid.or(del_sec.new_oid),
        old_path: del_sec.old_path.or_else(|| Some(target_path.to_string())),
        new_path: new_sec.new_path.or_else(|| Some(target_path.to_string())),
        diff_header_matches_target: true,
        saw_new_file_mode: false,
        saw_deleted_file_mode: false,
        has_diff_header: del_sec.has_diff_header || new_sec.has_diff_header,
        is_rename: false,
        is_binary: del_sec.is_binary || new_sec.is_binary,
        binary_notice,
        hunks: merged_hunks,
    }
}

/// 解析单文件 Unified Diff（识别 Text / Binary / ModeOnly / RenameOnly，支持 P1-09 同路径 TypeChange 双区段合并与连续重编 Hunk）
pub(super) fn parse_single_file_unified_diff(
    raw_bytes: &[u8],
    target_path: &str,
    forced_binary: bool,
) -> ParsedUnifiedDiff {
    let sections = split_diff_sections(raw_bytes);
    if sections.is_empty() {
        return ParsedUnifiedDiff {
            kind: if forced_binary {
                DiffKind::Binary
            } else {
                DiffKind::Text
            },
            old_mode: None,
            new_mode: None,
            old_path: None,
            new_path: None,
            hunks: Vec::new(),
            binary_notice: None,
        };
    }

    let mut parsed_sections: Vec<RawParsedSection> = sections
        .iter()
        .map(|sec_lines| parse_diff_section_raw(sec_lines, target_path, forced_binary))
        .collect();

    // P1-09：同路径 TypeChange（删除 + 新增两区段）合并双方元数据与行并连续重编 hunk_index；
    // 否则按目标路径匹配（覆盖 Staged 重命名传入新旧双路径且旧路径也被新建的场景）
    let mut chosen = if parsed_sections.len() > 1 {
        if let Some((del_idx, new_idx)) =
            find_typechange_section_pair(&parsed_sections, target_path)
        {
            if del_idx > new_idx {
                let del_sec = parsed_sections.remove(del_idx);
                let new_sec = parsed_sections.remove(new_idx);
                merge_typechange_sections(del_sec, new_sec, target_path)
            } else {
                let new_sec = parsed_sections.remove(new_idx);
                let del_sec = parsed_sections.remove(del_idx);
                merge_typechange_sections(del_sec, new_sec, target_path)
            }
        } else {
            let chosen_idx = parsed_sections
                .iter()
                .position(|s| s.new_path.as_deref() == Some(target_path))
                .or_else(|| {
                    parsed_sections
                        .iter()
                        .position(|s| s.diff_header_matches_target)
                })
                .or_else(|| {
                    parsed_sections
                        .iter()
                        .position(|s| s.old_path.as_deref() == Some(target_path))
                })
                .unwrap_or(0);
            parsed_sections.swap_remove(chosen_idx)
        }
    } else {
        parsed_sections.swap_remove(0)
    };

    if chosen.has_diff_header
        || chosen.is_binary
        || chosen.is_rename
        || chosen.old_mode.is_some()
        || chosen.new_mode.is_some()
    {
        if chosen.old_path.is_none() && !chosen.saw_new_file_mode {
            chosen.old_path = Some(target_path.to_string());
        }
        if chosen.new_path.is_none() && !chosen.saw_deleted_file_mode {
            chosen.new_path = Some(target_path.to_string());
        }
    }

    let mode_changed = chosen.old_mode.is_some()
        && chosen.new_mode.is_some()
        && chosen.old_mode != chosen.new_mode;
    let path_changed = chosen.is_rename
        && chosen.old_path.is_some()
        && chosen.new_path.is_some()
        && chosen.old_path != chosen.new_path;
    let blob_oids_differ = match (chosen.old_oid.as_deref(), chosen.new_oid.as_deref()) {
        (Some(old_oid), Some(new_oid)) => !old_oid.eq_ignore_ascii_case(new_oid),
        _ => false,
    };

    let kind = if chosen.is_binary {
        chosen.hunks.clear();
        DiffKind::Binary
    } else if !chosen.hunks.is_empty() || blob_oids_differ {
        DiffKind::Text
    } else if path_changed {
        // 同时覆盖纯重命名与“同 blob 同时改名 + chmod”的复合纯元数据（保留双侧路径与双侧 Mode，不伪造文本 patch）
        DiffKind::RenameOnly
    } else if mode_changed {
        DiffKind::ModeOnly
    } else {
        DiffKind::Text
    };

    ParsedUnifiedDiff {
        kind,
        old_mode: chosen.old_mode,
        new_mode: chosen.new_mode,
        old_path: chosen.old_path,
        new_path: chosen.new_path,
        hunks: chosen.hunks,
        binary_notice: chosen.binary_notice,
    }
}

/// 解析单个 `diff --git` 区块的头信息、二进制标记与所有 Hunk 行
pub(super) fn parse_diff_section_raw(
    lines: &[&[u8]],
    target_path: &str,
    forced_binary: bool,
) -> RawParsedSection {
    let contains_nul = lines.iter().any(|line| line.contains(&0));
    let mut section = RawParsedSection {
        old_mode: None,
        new_mode: None,
        old_oid: None,
        new_oid: None,
        old_path: None,
        new_path: None,
        diff_header_matches_target: false,
        saw_new_file_mode: false,
        saw_deleted_file_mode: false,
        has_diff_header: false,
        is_rename: false,
        is_binary: forced_binary || contains_nul,
        binary_notice: None,
        hunks: Vec::new(),
    };

    let mut in_hunk = false;
    let mut rem_old = 0u32;
    let mut rem_new = 0u32;
    let mut old_line_no = 0u32;
    let mut new_line_no = 0u32;
    let mut current_hunk: Option<ParsedDiffHunk> = None;

    for &line_bytes in lines {
        if !in_hunk {
            let line = String::from_utf8_lossy(line_bytes);
            if let Some((os, oc, ns, nc)) = parse_hunk_header(&line) {
                let hunk_index = u32::try_from(section.hunks.len()).unwrap_or(u32::MAX);
                in_hunk = true;
                rem_old = oc;
                rem_new = nc;
                old_line_no = os;
                new_line_no = ns;
                current_hunk = Some(ParsedDiffHunk {
                    hunk_id: format!("hunk-{hunk_index}"),
                    hunk_index,
                    lines: Vec::new(),
                });
                continue;
            }

            if line_bytes.starts_with(b"diff --git ") {
                section.has_diff_header = true;
                if diff_git_header_targets_path_bytes(line_bytes, target_path.as_bytes()) {
                    section.diff_header_matches_target = true;
                }
            } else if let Some(mode) = line.strip_prefix("old mode ") {
                section.old_mode = Some(mode.trim().to_string());
            } else if let Some(mode) = line.strip_prefix("new mode ") {
                section.new_mode = Some(mode.trim().to_string());
            } else if let Some(mode) = line.strip_prefix("new file mode ") {
                section.old_mode = None;
                section.new_mode = Some(mode.trim().to_string());
                section.saw_new_file_mode = true;
            } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
                section.old_mode = Some(mode.trim().to_string());
                section.new_mode = None;
                section.saw_deleted_file_mode = true;
            } else if let Some(rest) = line.strip_prefix("index ") {
                let mut parts = rest.split_ascii_whitespace();
                if let Some(oids_tok) = parts.next() {
                    if let Some((left_oid, right_oid)) = oids_tok.split_once("..") {
                        section.old_oid = normalize_raw_oid(left_oid);
                        section.new_oid = normalize_raw_oid(right_oid);
                    }
                }
                if let Some(mode_tok) = parts.next() {
                    if !section.saw_new_file_mode
                        && !section.saw_deleted_file_mode
                        && section.old_mode.is_none()
                        && section.new_mode.is_none()
                    {
                        section.old_mode = Some(mode_tok.to_string());
                        section.new_mode = Some(mode_tok.to_string());
                    }
                }
            } else if let Some(path) = line.strip_prefix("rename from ") {
                section.old_path = Some(unquote_git_diff_path(path));
                section.is_rename = true;
            } else if let Some(path) = line.strip_prefix("rename to ") {
                section.new_path = Some(unquote_git_diff_path(path));
                section.is_rename = true;
            } else if let Some(path) = line.strip_prefix("copy from ") {
                section.old_path = Some(unquote_git_diff_path(path));
            } else if let Some(path) = line.strip_prefix("copy to ") {
                section.new_path = Some(unquote_git_diff_path(path));
            } else if let Some(path) = line.strip_prefix("--- ") {
                if section.old_path.is_none() {
                    section.old_path = parse_minus_plus_path(path, "a/");
                }
            } else if let Some(path) = line.strip_prefix("+++ ") {
                if section.new_path.is_none() {
                    section.new_path = parse_minus_plus_path(path, "b/");
                }
            } else if line.starts_with("Binary files ") && line.ends_with(" differ") {
                section.is_binary = true;
                section.binary_notice = Some(line.into_owned());
                if line_bytes.starts_with(b"Binary files /dev/null and ") {
                    section.saw_new_file_mode = true;
                }
                if line_bytes.ends_with(b" and /dev/null differ") {
                    section.saw_deleted_file_mode = true;
                }
            } else if line == "GIT binary patch" {
                section.is_binary = true;
                if section.binary_notice.is_none() {
                    section.binary_notice = Some("GIT binary patch".to_string());
                }
                break;
            }
            continue;
        }

        // Hunk 体内遇到下一个 `@@ -... @@` 时切入新 Hunk
        if line_bytes.starts_with(b"@@ -") {
            let line_str = String::from_utf8_lossy(line_bytes);
            if let Some((os, oc, ns, nc)) = parse_hunk_header(&line_str) {
                if let Some(finished) = current_hunk.take() {
                    section.hunks.push(finished);
                }
                let hunk_index = u32::try_from(section.hunks.len()).unwrap_or(u32::MAX);
                rem_old = oc;
                rem_new = nc;
                old_line_no = os;
                new_line_no = ns;
                current_hunk = Some(ParsedDiffHunk {
                    hunk_id: format!("hunk-{hunk_index}"),
                    hunk_index,
                    lines: Vec::new(),
                });
                continue;
            }
        }

        if section.is_binary {
            continue;
        }

        let Some(hunk) = current_hunk.as_mut() else {
            continue;
        };

        if let Some((&prefix, rest)) = line_bytes.split_first() {
            match prefix {
                b' ' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: Some(old_line_no),
                        new_line_number: Some(new_line_no),
                        content: String::from_utf8_lossy(rest).into_owned(),
                    });
                    old_line_no = old_line_no.saturating_add(1);
                    new_line_no = new_line_no.saturating_add(1);
                    rem_old = rem_old.saturating_sub(1);
                    rem_new = rem_new.saturating_sub(1);
                }
                b'+' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Addition,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: None,
                        new_line_number: Some(new_line_no),
                        content: String::from_utf8_lossy(rest).into_owned(),
                    });
                    new_line_no = new_line_no.saturating_add(1);
                    rem_new = rem_new.saturating_sub(1);
                }
                b'-' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Deletion,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: Some(old_line_no),
                        new_line_number: None,
                        content: String::from_utf8_lossy(rest).into_owned(),
                    });
                    old_line_no = old_line_no.saturating_add(1);
                    rem_old = rem_old.saturating_sub(1);
                }
                b'\\' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::NoNewline,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: None,
                        new_line_number: None,
                        content: String::from_utf8_lossy(line_bytes).into_owned(),
                    });
                }
                _ => {
                    if rem_old == 0 && rem_new == 0 {
                        in_hunk = false;
                    }
                }
            }
        } else if rem_old > 0 && rem_new > 0 {
            // 兼容空上下文行缺失前导空格的非标准输出
            hunk.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                hunk_id: hunk.hunk_id.clone(),
                old_line_number: Some(old_line_no),
                new_line_number: Some(new_line_no),
                content: String::new(),
            });
            old_line_no = old_line_no.saturating_add(1);
            new_line_no = new_line_no.saturating_add(1);
            rem_old = rem_old.saturating_sub(1);
            rem_new = rem_new.saturating_sub(1);
        }
    }

    if let Some(finished) = current_hunk {
        section.hunks.push(finished);
    }

    section
}

/// 按原始字节反解 Git C 风格双引号转义路径（完整保留非 UTF-8 八进制字节与 `\n`/`\t` 等控制字符，W3A-R2-P1-03）
pub(super) fn unquote_git_diff_path_bytes(raw: &[u8]) -> Vec<u8> {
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

/// 从 `bytes` 起始位置扫描单个 C 风格引号 token（含首尾 `"`），返回消耗的字节长度
fn scan_c_quoted_token_end(bytes: &[u8]) -> Option<usize> {
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = i.saturating_add(2);
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// 按原始字节精确解析 `diff --git <a_tok> <b_tok>` 两侧路径（剥离 `a/`、`b/` 前缀，W3A-R2-P1-03）：
/// - 杜绝 `ends_with(" b/{target}")` 导致的 `item/x b/item` 后缀误匹配污染；
/// - 仅在可唯一无歧义拆分时返回 `Some((old_bytes, new_bytes))`，双侧无引号且不对称时返回 `None` 交由显式路径头或对象身份确认。
pub(super) fn parse_diff_git_header_paths_raw(header_line: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let rest = header_line.strip_prefix(b"diff --git ")?;
    if rest.is_empty() {
        return None;
    }

    // 情况 1：左侧为 C 引号 token（如 `"a/foo\nbar" b/bar` 或 `"a/foo" "b/bar"`）
    if rest[0] == b'"' {
        let a_end = scan_c_quoted_token_end(rest)?;
        if rest.get(a_end) != Some(&b' ') {
            return None;
        }
        let a_unquoted = unquote_git_diff_path_bytes(&rest[..a_end]);
        let old_p = a_unquoted.strip_prefix(b"a/")?.to_vec();
        let b_slice = &rest[a_end + 1..];
        let b_unquoted = if b_slice.first() == Some(&b'"') {
            let b_end = scan_c_quoted_token_end(b_slice)?;
            if b_end != b_slice.len() {
                return None;
            }
            unquote_git_diff_path_bytes(b_slice)
        } else {
            b_slice.to_vec()
        };
        let new_p = b_unquoted.strip_prefix(b"b/")?.to_vec();
        return Some((old_p, new_p));
    }

    // 情况 2：右侧为 C 引号 token（如 `a/plain "b/foo\nbar"`）
    if rest.ends_with(b"\"") {
        // 查找以 ` "b/` 起始的右侧引号 token，验证其严格消耗到行尾
        for idx in 0..rest.len() {
            if rest[idx..].starts_with(b" \"") {
                let b_slice = &rest[idx + 1..];
                if let Some(b_end) = scan_c_quoted_token_end(b_slice) {
                    if b_end == b_slice.len() {
                        let a_slice = &rest[..idx];
                        let old_p = a_slice.strip_prefix(b"a/")?.to_vec();
                        let b_unquoted = unquote_git_diff_path_bytes(b_slice);
                        let new_p = b_unquoted.strip_prefix(b"b/")?.to_vec();
                        return Some((old_p, new_p));
                    }
                }
            }
        }
    }

    // 情况 3：双侧均未加引号且对称（`a/<P> b/<P>`）：长度满足 `2 * len(P) + 5`，绝对唯一，支持含空格与 `" b/"` 的任意文件名！
    if rest.starts_with(b"a/") && rest.len() >= 5 && (rest.len() - 5) % 2 == 0 {
        let p_len = (rest.len() - 5) / 2;
        if &rest[2 + p_len..5 + p_len] == b" b/" && rest[2..2 + p_len] == rest[5 + p_len..] {
            let p = rest[2..2 + p_len].to_vec();
            return Some((p.clone(), p));
        }
    }

    None
}

/// 按原始字节解析 `--- ` / `+++ ` 路径（剥离尾随原始 `\t` 时间戳分隔符，`/dev/null` 返回 `None`）
pub(super) fn parse_minus_plus_path_bytes(raw: &[u8], expected_prefix: &[u8]) -> Option<Vec<u8>> {
    let token = raw.split(|&b| b == b'\t').next().unwrap_or(raw);
    if token == b"/dev/null" {
        return None;
    }
    let unquoted = unquote_git_diff_path_bytes(token);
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

/// 判断 `diff --git a/... b/...` 头行目标侧是否精确命中目标相对路径原始字节（绝不使用宽松后缀匹配，W3A-R2-P1-03）
pub(super) fn diff_git_header_targets_path_bytes(header_line: &[u8], target_path: &[u8]) -> bool {
    if let Some((_old_p, new_p)) = parse_diff_git_header_paths_raw(header_line) {
        return new_p == target_path;
    }
    false
}

/// 判断 `diff --git a/... b/...` 头行目标侧是否精确命中目标相对路径
#[allow(dead_code)]
pub(super) fn diff_git_header_targets_path(header_line: &str, target_path: &str) -> bool {
    diff_git_header_targets_path_bytes(header_line.as_bytes(), target_path.as_bytes())
}

/// 解析标准 Unified Diff Hunk 头 `@@ -old_start[,old_count] +new_start[,new_count] @@`
pub(super) fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let end_idx = rest.find(" @@")?;
    let range_part = &rest[..end_idx];
    let (old_part, new_with_plus) = range_part.split_once(' ')?;
    let new_part = new_with_plus.strip_prefix('+')?;
    let (old_start, old_count) = parse_hunk_range(old_part)?;
    let (new_start, new_count) = parse_hunk_range(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

pub(super) fn parse_hunk_range(part: &str) -> Option<(u32, u32)> {
    if let Some((start_str, count_str)) = part.split_once(',') {
        Some((
            start_str.parse::<u32>().ok()?,
            count_str.parse::<u32>().ok()?,
        ))
    } else {
        Some((part.parse::<u32>().ok()?, 1))
    }
}

/// 解析 `--- ` / `+++ ` 路径（剥离 Unified Diff 尾随原始 `\t` 分隔符与可选时间戳，`/dev/null` 返回 `None`，其余剥离 `a/` / `b/` 前缀并反解 C 转义）
pub(super) fn parse_minus_plus_path(raw: &str, expected_prefix: &str) -> Option<String> {
    // Git 对含真实制表符的路径必做 C 风格引号转义（`\t` 文本两字节），
    // 因此行内裸原始 `\t`（0x09）必为 Unified Diff 路径/时间戳定界符（含纯空格文件名末尾的 `\t`）
    let path_token = raw.split('\t').next().unwrap_or(raw);
    if path_token == "/dev/null" {
        return None;
    }
    let unquoted = unquote_git_diff_path(path_token);
    if unquoted == "/dev/null" {
        return None;
    }
    Some(
        unquoted
            .strip_prefix(expected_prefix)
            .unwrap_or(&unquoted)
            .to_string(),
    )
}
