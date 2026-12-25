use super::*;

/// 均衡预算裁剪后的最终文本产物
pub(super) struct BudgetedPrompt {
    pub(super) diff_body: String,
    pub(super) prompt_text: String,
    pub(super) total_chars: usize,
    pub(super) truncated: bool,
}

/// 组装包含全量文件清单、`--stat` 摘要、可选近期标题与均衡裁剪 Diff 的最终提示文本
pub(super) fn build_budgeted_prompt(
    options: &AiContextOptions,
    base_scope: &ResolvedBaseScope,
    files: &[AiContextFileSummary],
    recent_commit_titles: &[String],
    stat_summary: &str,
    sections: &[ParsedFileDiff],
) -> BudgetedPrompt {
    let char_budget = options.char_budget;
    if char_budget == 0 {
        return BudgetedPrompt {
            diff_body: String::new(),
            prompt_text: String::new(),
            total_chars: 0,
            truncated: true,
        };
    }

    // 1. 构造固定元数据段落（模式、基线、近期标题、全量文件变更清单、`--stat` 摘要）
    let mode_label = match options.commit_mode {
        AiCommitMode::Normal => "normal",
        AiCommitMode::Amend => "amend",
    };
    let short_base = &base_scope.base_oid[..base_scope.base_oid.len().min(12)];
    let header_section = format!(
        "# Commit Context\nMode: {mode_label} (base: {} {short_base})\n",
        base_scope.base_ref_label
    );

    let recent_section = if recent_commit_titles.is_empty() {
        String::new()
    } else {
        let mut s = String::from("\n## Recent Commit Titles\n");
        for title in recent_commit_titles {
            s.push_str("- ");
            s.push_str(title);
            s.push('\n');
        }
        s
    };

    let mut files_section = format!("\n## Changed Files ({})\n", files.len());
    for file in files {
        files_section.push_str(&format_file_summary_line(file));
        files_section.push('\n');
    }

    let stat_section = if stat_summary.is_empty() {
        String::new()
    } else {
        format!("\n## Diff Stat\n{stat_summary}\n")
    };

    let diff_heading = "\n## Diff\n";

    // 2. 构造完整前缀；仅当极端小预算连前缀都装不下时，优先保留头部与文件清单并明确标注截断
    let full_prefix = format!("{header_section}{recent_section}{files_section}{stat_section}");
    let full_prefix_with_heading_chars = full_prefix.chars().count() + diff_heading.chars().count();

    if full_prefix_with_heading_chars >= char_budget {
        let truncated_prompt = build_tight_prefix_only(
            &header_section,
            &recent_section,
            &files_section,
            &stat_section,
            char_budget,
        );
        let total_chars = truncated_prompt.chars().count();
        return BudgetedPrompt {
            diff_body: String::new(),
            prompt_text: truncated_prompt,
            total_chars,
            truncated: true,
        };
    }

    let diff_budget = char_budget.saturating_sub(full_prefix_with_heading_chars);

    // 3. 将每个文件段规范化为可分配单元（二进制文件仅保留统计摘要，不输出补丁正文）
    let mut render_items: Vec<DiffRenderItem> = Vec::with_capacity(sections.len());
    for section in sections {
        if section.is_binary {
            let line = format!(
                "[binary] {} (binary file changed; diff omitted)",
                section.repo_path
            );
            render_items.push(DiffRenderItem::BinarySummary { line });
        } else {
            let full_text = render_full_text_section(section);
            render_items.push(DiffRenderItem::TextFile {
                repo_path: section.repo_path.clone(),
                header: section.header.clone(),
                hunks: section.hunks.clone(),
                full_chars: full_text.chars().count(),
                full_text,
            });
        }
    }

    // 4. 快速路径：全部 Diff 正文未超预算，原样完整输出
    let full_diff_body = join_render_items_full(&render_items);
    let full_diff_chars = full_diff_body.chars().count();
    if full_diff_chars <= diff_budget {
        let prompt_text = format!("{full_prefix}{diff_heading}{full_diff_body}");
        let total_chars = prompt_text.chars().count();
        return BudgetedPrompt {
            diff_body: full_diff_body,
            prompt_text,
            total_chars,
            truncated: false,
        };
    }

    // 5. 超预算路径：采用两层 Max-Min Fair Share（文件层 Water-Filling + 文件内 Hunk 层均衡分配）
    //    确保超大单文件/锁文件绝不饿死其他文件，且文件内前部大 Hunk 不饿死后部 Hunk
    let footer_note = format!("\n... [diff truncated to fit {char_budget} char budget]");
    let footer_chars = footer_note.chars().count();

    let diff_body = if diff_budget <= footer_chars + 16 {
        truncate_chars_with_ellipsis(&full_diff_body, diff_budget)
    } else {
        let body_budget = diff_budget.saturating_sub(footer_chars);
        let mut combined = render_balanced_diff(&render_items, body_budget);
        combined.push_str(&footer_note);
        combined
    };

    let mut prompt_text = format!("{full_prefix}{diff_heading}{diff_body}");
    if prompt_text.chars().count() > char_budget {
        prompt_text = truncate_chars_exact(&prompt_text, char_budget);
    }
    let total_chars = prompt_text.chars().count();

    BudgetedPrompt {
        diff_body,
        prompt_text,
        total_chars,
        truncated: true,
    }
}

/// 格式化全量文件清单中的单行摘要
fn format_file_summary_line(file: &AiContextFileSummary) -> String {
    let tag = match &file.kind {
        AiFileChangeKind::Added => "A",
        AiFileChangeKind::Modified => "M",
        AiFileChangeKind::Deleted => "D",
        AiFileChangeKind::Renamed { .. } => "R",
        AiFileChangeKind::Copied { .. } => "C",
        AiFileChangeKind::TypeChanged => "T",
        AiFileChangeKind::Binary => "B",
    };
    let path_desc = match (&file.kind, file.old_path.as_deref()) {
        (AiFileChangeKind::Renamed { old_path }, _)
        | (AiFileChangeKind::Copied { old_path }, _) => {
            format!("{old_path} -> {}", file.repo_path)
        }
        (_, Some(old_path)) => format!("{old_path} -> {}", file.repo_path),
        _ => file.repo_path.clone(),
    };
    let stats_desc = if file.is_binary {
        "(binary)".to_string()
    } else {
        match (file.additions, file.deletions) {
            (Some(add), Some(del)) => format!("(+{add}/-{del})"),
            _ => "(metadata)".to_string(),
        }
    };
    format!("- [{tag}] {path_desc} {stats_desc}")
}

/// 极小预算场景下仅保留头部、清单和必要截断标注，确保不超 `char_budget`
fn build_tight_prefix_only(
    header_section: &str,
    recent_section: &str,
    files_section: &str,
    stat_section: &str,
    char_budget: usize,
) -> String {
    let notice = "\n... [context truncated to fit char budget]";
    let notice_chars = notice.chars().count();
    let candidate = format!("{header_section}{files_section}{stat_section}{recent_section}");
    if char_budget <= notice_chars {
        return truncate_chars_exact(&candidate, char_budget);
    }
    let body_limit = char_budget - notice_chars;
    let mut out = truncate_chars_exact(&candidate, body_limit);
    out.push_str(notice);
    out
}
