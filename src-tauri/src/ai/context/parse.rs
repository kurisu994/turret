use super::*;

pub(super) fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

/// `--name-status -z` 解析出的原始单条变更记录
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RawNameStatusEntry {
    pub(super) repo_path: String,
    pub(super) kind: AiFileChangeKind,
    old_path: Option<String>,
    pub(super) similarity: Option<u8>,
}

/// 解析 `git diff --cached -M -C --name-status -z` 原始字节输出
pub(super) fn parse_name_status_z(stdout: &[u8]) -> Result<Vec<RawNameStatusEntry>, AppError> {
    let mut entries = Vec::new();
    let mut tokens = stdout.split(|&b| b == 0);

    while let Some(status_bytes) = tokens.next() {
        if status_bytes.is_empty() {
            continue;
        }
        let status_str = std::str::from_utf8(status_bytes).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 status token in git diff --name-status -z",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let first_byte = status_bytes[0];
        match first_byte {
            b'R' | b'C' => {
                // `git diff --name-status -z` 重命名/复制格式为 `<status>\0<old_path>\0<new_path>\0`
                let raw_old = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated old_path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                let raw_new = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated new_path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                if raw_old.is_empty() || raw_new.is_empty() {
                    return Err(AppError::git_error(
                        "Empty path in rename/copy git diff --name-status -z record",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
                let similarity = status_str[1..].parse::<u8>().ok();
                let old_encoded = encode_repo_path_bytes(raw_old);
                let new_encoded = encode_repo_path_bytes(raw_new);
                let kind = if first_byte == b'R' {
                    AiFileChangeKind::Renamed {
                        old_path: old_encoded.clone(),
                    }
                } else {
                    AiFileChangeKind::Copied {
                        old_path: old_encoded.clone(),
                    }
                };
                entries.push(RawNameStatusEntry {
                    repo_path: new_encoded,
                    kind,
                    old_path: Some(old_encoded),
                    similarity,
                });
            }
            b'A' | b'M' | b'D' | b'T' => {
                let raw_path = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                if raw_path.is_empty() {
                    return Err(AppError::git_error(
                        "Empty path in git diff --name-status -z record",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
                let kind = match first_byte {
                    b'A' => AiFileChangeKind::Added,
                    b'D' => AiFileChangeKind::Deleted,
                    b'T' => AiFileChangeKind::TypeChanged,
                    _ => AiFileChangeKind::Modified,
                };
                entries.push(RawNameStatusEntry {
                    repo_path: encode_repo_path_bytes(raw_path),
                    kind,
                    old_path: None,
                    similarity: None,
                });
            }
            b'U' => {
                let raw_path = tokens.next().ok_or_else(|| {
                    AppError::git_error(
                        "Truncated unmerged path in git diff --name-status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    )
                })?;
                let encoded_path = encode_repo_path_bytes(raw_path);
                let mut err = AppError::repo_conflict(
                    format!(
                        "Unmerged conflict entry '{encoded_path}' found in staged diff; resolve conflicts before generating AI commit context"
                    ),
                    None,
                    None,
                    None,
                );
                err.details = Some(serde_json::json!({
                    "reason": "unresolved_conflicts",
                    "conflictedPaths": [encoded_path],
                }));
                return Err(err);
            }
            other => {
                return Err(AppError::git_error(
                    format!("Unrecognized git diff --name-status code: 0x{other:02x}"),
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            }
        }
    }

    Ok(entries)
}

/// `--numstat -z` 单条统计记录
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NumstatMetrics {
    additions: Option<usize>,
    deletions: Option<usize>,
    is_binary: bool,
}

/// 解析 `git diff --cached -M -C --numstat -z` 输出：
/// - 普通记录：`<add>\t<del>\t<path>\0`
/// - 重命名/复制记录：`<add>\t<del>\t\0<old_path>\0<new_path>\0`
pub(super) fn parse_numstat_z(stdout: &[u8]) -> Result<BTreeMap<String, NumstatMetrics>, AppError> {
    let mut map = BTreeMap::new();
    let mut tokens = stdout.split(|&b| b == 0);

    while let Some(record) = tokens.next() {
        if record.is_empty() {
            continue;
        }
        let first_tab = record.iter().position(|&b| b == b'\t').ok_or_else(|| {
            AppError::git_error(
                "Malformed git diff --numstat -z record: missing first tab",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let rest_after_first = &record[first_tab + 1..];
        let second_tab_rel = rest_after_first
            .iter()
            .position(|&b| b == b'\t')
            .ok_or_else(|| {
                AppError::git_error(
                    "Malformed git diff --numstat -z record: missing second tab",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;

        let added_bytes = &record[..first_tab];
        let deleted_bytes = &rest_after_first[..second_tab_rel];
        let inline_path = &rest_after_first[second_tab_rel + 1..];

        let raw_target_path = if inline_path.is_empty() {
            // 重命名/复制记录紧随 `<old_path>\0<new_path>\0`
            let _old_path = tokens.next().ok_or_else(|| {
                AppError::git_error(
                    "Truncated rename old_path in git diff --numstat -z",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;
            tokens.next().ok_or_else(|| {
                AppError::git_error(
                    "Truncated rename new_path in git diff --numstat -z",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?
        } else {
            inline_path
        };

        let metrics = if added_bytes == b"-" && deleted_bytes == b"-" {
            NumstatMetrics {
                additions: None,
                deletions: None,
                is_binary: true,
            }
        } else {
            let added = std::str::from_utf8(added_bytes)
                .ok()
                .and_then(|s| s.parse::<usize>().ok());
            let deleted = std::str::from_utf8(deleted_bytes)
                .ok()
                .and_then(|s| s.parse::<usize>().ok());
            NumstatMetrics {
                additions: added,
                deletions: deleted,
                is_binary: false,
            }
        };

        map.insert(encode_repo_path_bytes(raw_target_path), metrics);
    }

    Ok(map)
}

/// 合并 `--name-status` 与 `--numstat` 生成完整的单文件变更摘要列表
pub(super) fn merge_file_summaries(
    statuses: &[RawNameStatusEntry],
    numstat: &BTreeMap<String, NumstatMetrics>,
) -> Vec<AiContextFileSummary> {
    statuses
        .iter()
        .map(|entry| {
            let metrics = numstat
                .get(&entry.repo_path)
                .copied()
                .unwrap_or(NumstatMetrics {
                    additions: None,
                    deletions: None,
                    is_binary: false,
                });
            // 对于新增或修改的二进制文件，将变更类型归类为 `Binary`；
            // 对于重命名/复制/删除/类型变更保留结构化类型并同步标记 `is_binary = true`
            let kind = if metrics.is_binary
                && matches!(
                    entry.kind,
                    AiFileChangeKind::Added | AiFileChangeKind::Modified
                ) {
                AiFileChangeKind::Binary
            } else {
                entry.kind.clone()
            };
            AiContextFileSummary {
                repo_path: entry.repo_path.clone(),
                kind,
                additions: metrics.additions,
                deletions: metrics.deletions,
                is_binary: metrics.is_binary,
                old_path: entry.old_path.clone(),
                similarity: entry.similarity,
            }
        })
        .collect()
}

/// 解析后的单文件 Diff 结构（按文件头与独立 Hunk 分层）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedFileDiff {
    pub(super) repo_path: String,
    pub(super) header: String,
    pub(super) is_binary: bool,
    pub(super) hunks: Vec<String>,
}

/// 将 `git diff --cached -M -C -U3` 输出切分为按文件与 Hunk 分层的结构，并同步校准二进制标记
pub(super) fn parse_unified_diff_sections(
    diff_text: &str,
    summaries: &mut [AiContextFileSummary],
) -> Vec<ParsedFileDiff> {
    let mut raw_blocks: Vec<String> = Vec::new();
    let mut current = String::new();

    for line in diff_text.split_inclusive('\n') {
        if line.starts_with("diff --git ") && !current.is_empty() {
            raw_blocks.push(std::mem::take(&mut current));
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        raw_blocks.push(current);
    }

    let known_paths: HashSet<String> = summaries.iter().map(|s| s.repo_path.clone()).collect();
    let summary_index_by_path: HashMap<String, usize> = summaries
        .iter()
        .enumerate()
        .map(|(idx, s)| (s.repo_path.clone(), idx))
        .collect();
    let mut matched_summary_indices: HashSet<usize> = HashSet::new();

    let mut sections = Vec::with_capacity(raw_blocks.len());
    for (block_idx, block) in raw_blocks.into_iter().enumerate() {
        let mut header = String::new();
        let mut hunks: Vec<String> = Vec::new();
        let mut current_hunk: Option<String> = None;
        let mut block_is_binary = false;

        for line in block.split_inclusive('\n') {
            if line.starts_with("@@ ") {
                if let Some(prev) = current_hunk.replace(String::from(line)) {
                    hunks.push(prev);
                }
            } else if let Some(hunk_buf) = current_hunk.as_mut() {
                hunk_buf.push_str(line);
            } else {
                if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
                    block_is_binary = true;
                }
                header.push_str(line);
            }
        }
        if let Some(last_hunk) = current_hunk {
            hunks.push(last_hunk);
        }

        // 优先从 Diff 头精准提取目标路径，无法直接命中时按相同文件顺序兜底关联
        let extracted_path = extract_path_from_diff_header(&header, &known_paths);
        let summary_idx = extracted_path
            .as_deref()
            .and_then(|p| summary_index_by_path.get(p).copied())
            .or_else(|| {
                if block_idx < summaries.len() && !matched_summary_indices.contains(&block_idx) {
                    Some(block_idx)
                } else {
                    None
                }
            });

        let resolved_path = if let Some(idx) = summary_idx {
            matched_summary_indices.insert(idx);
            let summary = &mut summaries[idx];
            if block_is_binary {
                summary.is_binary = true;
                summary.additions = None;
                summary.deletions = None;
                if matches!(
                    summary.kind,
                    AiFileChangeKind::Added | AiFileChangeKind::Modified
                ) {
                    summary.kind = AiFileChangeKind::Binary;
                }
            }
            block_is_binary |= summary.is_binary;
            summary.repo_path.clone()
        } else {
            extracted_path.unwrap_or_else(|| format!("file_{block_idx}"))
        };

        sections.push(ParsedFileDiff {
            repo_path: resolved_path,
            header,
            is_binary: block_is_binary,
            hunks,
        });
    }

    sections
}

/// 从单个文件的 Unified Diff 头中解析目标仓库相对路径
fn extract_path_from_diff_header(header: &str, known_paths: &HashSet<String>) -> Option<String> {
    let mut plus_path: Option<String> = None;
    let mut minus_path: Option<String> = None;
    let mut first_line: Option<&str> = None;

    for raw_line in header.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if first_line.is_none() {
            first_line = Some(line);
        }
        if let Some(target) = line.strip_prefix("rename to ") {
            return Some(target.to_string());
        }
        if let Some(target) = line.strip_prefix("copy to ") {
            return Some(target.to_string());
        }
        if let Some(raw_plus) = line.strip_prefix("+++ b/") {
            let normalized = normalize_diff_header_path(raw_plus, known_paths);
            plus_path = Some(normalized);
        } else if let Some(raw_minus) = line.strip_prefix("--- a/") {
            let normalized = normalize_diff_header_path(raw_minus, known_paths);
            minus_path = Some(normalized);
        }
    }

    if plus_path.is_some() {
        return plus_path;
    }
    if minus_path.is_some() {
        return minus_path;
    }

    if let Some(diff_line) = first_line.and_then(|l| l.strip_prefix("diff --git a/")) {
        // 对称路径 `diff --git a/<p> b/<p>` 可精确还原含空格路径
        if diff_line.len() >= 5 && (diff_line.len() - 3).is_multiple_of(2) {
            let half = (diff_line.len() - 3) / 2;
            if diff_line.is_char_boundary(half)
                && diff_line.is_char_boundary(half + 3)
                && &diff_line[half..half + 3] == " b/"
                && diff_line[..half] == diff_line[half + 3..]
            {
                return Some(diff_line[..half].to_string());
            }
        }
        for known in known_paths {
            let suffix = format!(" b/{known}");
            if diff_line.ends_with(&suffix) {
                return Some(known.clone());
            }
        }
        if let Some(pos) = diff_line.rfind(" b/") {
            return Some(diff_line[pos + 3..].to_string());
        }
    }

    None
}

fn normalize_diff_header_path(raw: &str, known_paths: &HashSet<String>) -> String {
    if known_paths.contains(raw) {
        return raw.to_string();
    }
    if let Some(trimmed) = raw
        .strip_suffix('\t')
        .filter(|candidate| known_paths.contains(*candidate))
    {
        return trimmed.to_string();
    }
    raw.trim_end_matches('\t').to_string()
}
