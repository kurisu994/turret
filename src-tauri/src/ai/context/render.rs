use super::*;

pub(super) enum DiffRenderItem {
    BinarySummary {
        line: String,
    },
    TextFile {
        repo_path: String,
        header: String,
        hunks: Vec<String>,
        full_text: String,
        full_chars: usize,
    },
}

pub(super) fn render_full_text_section(section: &ParsedFileDiff) -> String {
    let mut out = String::with_capacity(
        section.header.len() + section.hunks.iter().map(String::len).sum::<usize>(),
    );
    out.push_str(&section.header);
    for hunk in &section.hunks {
        out.push_str(hunk);
    }
    out.trim_end_matches('\n').to_string()
}

pub(super) fn join_render_items_full(items: &[DiffRenderItem]) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(items.len());
    for item in items {
        match item {
            DiffRenderItem::BinarySummary { line } => parts.push(line.as_str()),
            DiffRenderItem::TextFile { full_text, .. } => {
                if !full_text.is_empty() {
                    parts.push(full_text.as_str());
                }
            }
        }
    }
    parts.join("\n")
}

/// 两层均衡预算分配渲染 Diff 正文：
/// - 第一层（文件级 Water-Filling）：小文件完整保留，大文件平分剩余预算，绝不饿死小文件；
/// - 第二层（文件内 Hunk 级 Water-Filling）：大文件内部按 Hunk 均分预算，前部巨型 Hunk 不饿死后部 Hunk。
pub(super) fn render_balanced_diff(items: &[DiffRenderItem], body_budget: usize) -> String {
    if items.is_empty() || body_budget == 0 {
        return String::new();
    }

    // 为文件间分隔换行预留精确字符数
    let sep_chars = items.len().saturating_sub(1);
    let usable_budget = body_budget.saturating_sub(sep_chars);
    if usable_budget == 0 {
        return String::new();
    }

    let demands: Vec<usize> = items
        .iter()
        .map(|item| match item {
            DiffRenderItem::BinarySummary { line } => line.chars().count(),
            DiffRenderItem::TextFile { full_chars, .. } => *full_chars,
        })
        .collect();

    let file_budgets = water_fill_budgets(&demands, usable_budget);

    let mut rendered_parts = Vec::with_capacity(items.len());
    for (item, &cap) in items.iter().zip(&file_budgets) {
        if cap == 0 {
            continue;
        }
        match item {
            DiffRenderItem::BinarySummary { line } => {
                if line.chars().count() <= cap {
                    rendered_parts.push(line.clone());
                } else {
                    rendered_parts.push(truncate_chars_with_ellipsis(line, cap));
                }
            }
            DiffRenderItem::TextFile {
                repo_path,
                header,
                hunks,
                full_text,
                full_chars,
            } => {
                if *full_chars <= cap {
                    rendered_parts.push(full_text.clone());
                } else {
                    let trimmed = render_single_file_within_budget(repo_path, header, hunks, cap);
                    if !trimmed.is_empty() {
                        rendered_parts.push(trimmed);
                    }
                }
            }
        }
    }

    rendered_parts.join("\n")
}

/// 在单文件字符预算 `file_budget` 内对其多个 Hunk 执行均衡分配与行边界安全截断
pub(super) fn render_single_file_within_budget(
    repo_path: &str,
    header: &str,
    hunks: &[String],
    file_budget: usize,
) -> String {
    if file_budget == 0 {
        return String::new();
    }

    let clean_header = header.trim_end_matches('\n');
    let header_chars = clean_header.chars().count();

    if hunks.is_empty() {
        return truncate_chars_with_ellipsis(clean_header, file_budget);
    }

    // 预算连完整文件头都放不下时，安全截断头部
    if header_chars + 1 >= file_budget {
        return truncate_chars_with_ellipsis(clean_header, file_budget);
    }

    let mut out = String::with_capacity(file_budget);
    out.push_str(clean_header);
    out.push('\n');

    let remaining_for_hunks = file_budget.saturating_sub(header_chars + 1);
    if remaining_for_hunks == 0 {
        return out.trim_end_matches('\n').to_string();
    }

    // 计算可纳入展示的 Hunk 集合：若 Hunk 极多导致均摊不足最小可读预算，则等距均衡抽样（覆盖首尾）并标注省略数量
    let max_visible = (remaining_for_hunks / MIN_READABLE_HUNK_CHARS)
        .max(1)
        .min(hunks.len());
    let selected_indices = select_balanced_hunk_indices(hunks.len(), max_visible);
    let omitted_count = hunks.len().saturating_sub(selected_indices.len());

    let omitted_notice = if omitted_count > 0 {
        let verbose = format!("\n... [{omitted_count} additional hunk(s) omitted in {repo_path}]");
        if verbose.chars().count() < remaining_for_hunks / 2 {
            verbose
        } else {
            format!("\n... [{omitted_count} hunk(s) omitted]")
        }
    } else {
        String::new()
    };
    let omitted_chars = omitted_notice.chars().count();

    let hunk_sep_chars = selected_indices.len().saturating_sub(1);
    let effective_hunk_budget = remaining_for_hunks
        .saturating_sub(omitted_chars)
        .saturating_sub(hunk_sep_chars);

    let selected_hunks: Vec<&str> = selected_indices
        .iter()
        .map(|&idx| hunks[idx].trim_end_matches('\n'))
        .collect();
    let hunk_demands: Vec<usize> = selected_hunks.iter().map(|h| h.chars().count()).collect();
    let hunk_budgets = water_fill_budgets(&hunk_demands, effective_hunk_budget);

    let mut rendered_hunks = Vec::with_capacity(selected_hunks.len());
    for (hunk, &cap) in selected_hunks.iter().zip(&hunk_budgets) {
        if cap == 0 {
            continue;
        }
        if hunk.chars().count() <= cap {
            rendered_hunks.push((*hunk).to_string());
        } else {
            rendered_hunks.push(truncate_hunk_preserving_lines(hunk, cap));
        }
    }

    out.push_str(&rendered_hunks.join("\n"));
    if omitted_count > 0 && out.chars().count() + omitted_chars <= file_budget {
        out.push_str(&omitted_notice);
    }

    if out.chars().count() > file_budget {
        truncate_chars_exact(&out, file_budget)
    } else {
        out
    }
}

/// 当单文件 Hunk 数量超出可展示上限时，等距均衡选择覆盖开头与结尾的 Hunk 下标
fn select_balanced_hunk_indices(total: usize, max_visible: usize) -> Vec<usize> {
    if max_visible >= total {
        return (0..total).collect();
    }
    if max_visible == 0 {
        return Vec::new();
    }
    if max_visible == 1 {
        return vec![0];
    }
    let mut indices = Vec::with_capacity(max_visible);
    for step in 0..max_visible {
        let idx = step * (total - 1) / (max_visible - 1);
        if indices.last().copied() != Some(idx) {
            indices.push(idx);
        }
    }
    indices
}

/// 按最大最小公平份额（Water-Filling）将 `total_budget` 分配给各需求项：
/// 小于等于公平水位的项完整满足，超出水位的项平分剩余预算。
pub(super) fn water_fill_budgets(demands: &[usize], total_budget: usize) -> Vec<usize> {
    let n = demands.len();
    if n == 0 || total_budget == 0 {
        return vec![0; n];
    }

    let mut allocated = vec![0usize; n];
    let mut settled = vec![false; n];
    let mut remaining_budget = total_budget;
    let mut remaining_count = n;

    loop {
        if remaining_count == 0 || remaining_budget == 0 {
            break;
        }
        let fair_share = remaining_budget / remaining_count;
        let mut newly_settled = false;

        for idx in 0..n {
            if !settled[idx] && demands[idx] <= fair_share {
                allocated[idx] = demands[idx];
                settled[idx] = true;
                remaining_budget = remaining_budget.saturating_sub(demands[idx]);
                remaining_count = remaining_count.saturating_sub(1);
                newly_settled = true;
            }
        }

        if !newly_settled {
            let base_share = remaining_budget / remaining_count;
            let mut extra = remaining_budget % remaining_count;
            for idx in 0..n {
                if !settled[idx] {
                    let bonus = usize::from(extra > 0);
                    extra = extra.saturating_sub(1);
                    allocated[idx] = (base_share + bonus).min(demands[idx]);
                    settled[idx] = true;
                }
            }
            break;
        }
    }

    allocated
}

/// 在字符预算 `max_chars` 内优先按完整行边界截断单个 Hunk，并在末尾附加截断提示
fn truncate_hunk_preserving_lines(hunk: &str, max_chars: usize) -> String {
    if hunk.chars().count() <= max_chars {
        return hunk.to_string();
    }
    const MARKER: &str = "\n... [hunk truncated]";
    let marker_chars = MARKER.chars().count();
    if max_chars <= marker_chars {
        return truncate_chars_with_ellipsis(hunk, max_chars);
    }

    let content_limit = max_chars - marker_chars;
    let mut acc = String::new();
    let mut used = 0usize;

    for (line_idx, line) in hunk.split('\n').enumerate() {
        let sep = usize::from(line_idx > 0);
        let line_chars = line.chars().count();
        if used + sep + line_chars <= content_limit {
            if line_idx > 0 {
                acc.push('\n');
                used += 1;
            }
            acc.push_str(line);
            used += line_chars;
        } else {
            // 若连首行（或单行超长变更）都超过限制，按字符边界截断这一行，保证不输出空 Hunk
            let room = content_limit.saturating_sub(used + sep);
            if room > 0 && (line_idx == 0 || used < content_limit / 2) {
                if line_idx > 0 {
                    acc.push('\n');
                }
                acc.push_str(&truncate_chars_exact(line, room));
            }
            break;
        }
    }

    acc.push_str(MARKER);
    acc
}

/// 按 Unicode 字符边界精确截断文本至最多 `max_chars` 个字符（绝不在 UTF-8 多字节中间切片）
pub(super) fn truncate_chars_exact(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match text.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => text[..byte_idx].to_string(),
        None => text.to_string(),
    }
}

/// 按 Unicode 字符边界截断并附加 `...` 省略标记，严格满足输出字符数 `<= max_chars`
pub(super) fn truncate_chars_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return truncate_chars_exact(text, max_chars);
    }
    let mut out = truncate_chars_exact(text, max_chars - 3);
    out.push_str("...");
    out
}
