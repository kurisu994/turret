//! F1 远端跟踪 Fetch refspec 解析、负向源规则、双向正向顺序核验与远端归属推导（供读写两端共用）。

use crate::ipc::AppError;
use std::collections::{BTreeSet, HashMap};

/// 解析 `git config --list --null` 原始字节，提取全部 `remote.<name>.fetch` 条目（按配置出现顺序保留）
pub(crate) fn parse_remote_fetch_refspecs_from_config_null(
    raw: &[u8],
) -> HashMap<String, Vec<String>> {
    let mut by_remote: HashMap<String, Vec<String>> = HashMap::new();
    for entry in raw.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(entry);
        let Some((key, value)) = text.split_once('\n') else {
            continue;
        };
        // `git config --list --null` 会将 section 与 key 规范为小写，subsection（远端名）原样保留大小写与 `/`、`.` 等字符
        let Some(rest) = key.strip_prefix("remote.") else {
            continue;
        };
        let Some(remote_name) = rest.strip_suffix(".fetch") else {
            continue;
        };
        if remote_name.is_empty() {
            continue;
        }
        let trimmed_val = value.trim();
        let specs = by_remote.entry(remote_name.to_string()).or_default();
        if trimmed_val.is_empty() {
            // Git 规范：空的 `remote.<name>.fetch =` 会重置该远端先前累积的 fetch refspec 列表
            specs.clear();
            continue;
        }
        specs.push(trimmed_val.to_string());
    }
    by_remote
}

/// 判断 Git refspec 模式（支持精确匹配或单 `*` 通配符）是否匹配指定引用名，并提取通配段
fn match_refspec_pattern<'a>(pattern: &str, candidate: &'a str) -> Option<Option<&'a str>> {
    if let Some((prefix, suffix)) = pattern.split_once('*') {
        // Git 标准 refspec 最多允许一个 `*`
        if suffix.contains('*') {
            return None;
        }
        if candidate.len() < prefix.len() + suffix.len() {
            return None;
        }
        if candidate.starts_with(prefix) && candidate.ends_with(suffix) {
            let middle = &candidate[prefix.len()..candidate.len() - suffix.len()];
            return Some(Some(middle));
        }
        return None;
    }
    if pattern == candidate {
        Some(None)
    } else {
        None
    }
}

/// 将单条正向 fetch refspec 的 `dst` 反向映射到远端源分支规范引用 `refs/heads/<branch>`
fn map_positive_fetch_refspec_dst_to_src(refspec: &str, full_remote_ref: &str) -> Option<String> {
    let body = refspec.strip_prefix('+').unwrap_or(refspec);
    let (src_pat, dst_pat) = body.split_once(':')?;
    if src_pat.is_empty() || dst_pat.is_empty() {
        return None;
    }

    let src_has_star = src_pat.contains('*');
    let dst_has_star = dst_pat.contains('*');
    if src_has_star != dst_has_star {
        return None;
    }

    let matched = match_refspec_pattern(dst_pat, full_remote_ref)?;
    let raw_src = match matched {
        Some(wildcard_seg) => {
            let (src_prefix, src_suffix) = src_pat.split_once('*')?;
            if src_suffix.contains('*') {
                return None;
            }
            format!("{src_prefix}{wildcard_seg}{src_suffix}")
        }
        None => src_pat.to_string(),
    };

    if raw_src.is_empty() {
        return None;
    }
    if raw_src.starts_with("refs/heads/") {
        Some(raw_src)
    } else if !raw_src.starts_with("refs/") {
        Some(format!("refs/heads/{raw_src}"))
    } else {
        // 非 refs/heads/ 命名空间（如 refs/tags/...）不属于可跟踪的远端分支
        None
    }
}

/// 将单条正向 fetch refspec 的 `src` 正向映射到局部跟踪目标引用（对齐 Git `refspec.c`）
fn map_positive_fetch_refspec_src_to_dst(refspec: &str, source_ref: &str) -> Option<String> {
    let body = refspec.strip_prefix('+').unwrap_or(refspec);
    let (src_pat, dst_pat) = body.split_once(':')?;
    if src_pat.is_empty() || dst_pat.is_empty() {
        return None;
    }

    let src_has_star = src_pat.contains('*');
    let dst_has_star = dst_pat.contains('*');
    if src_has_star != dst_has_star {
        return None;
    }

    let qualified_src_pat = if src_pat.starts_with("refs/") {
        src_pat.to_string()
    } else {
        format!("refs/heads/{src_pat}")
    };
    let matched = match_refspec_pattern(&qualified_src_pat, source_ref)?;
    let raw_dst = match matched {
        Some(wildcard_seg) => {
            let (dst_prefix, dst_suffix) = dst_pat.split_once('*')?;
            if dst_suffix.contains('*') {
                return None;
            }
            format!("{dst_prefix}{wildcard_seg}{dst_suffix}")
        }
        None => dst_pat.to_string(),
    };

    if raw_dst.is_empty() {
        None
    } else {
        Some(raw_dst)
    }
}

/// 检查单条负向 fetch refspec（`^<pattern>`）是否排除了给定远端源引用（R2-P1-03）：
/// 严格遵循 Git `git-fetch` 语义——负向 refspec 仅作用于远端源引用（如 `refs/heads/sub/main`），
/// 绝不用于匹配本地跟踪目标（`refs/remotes/...`）。
fn is_excluded_by_negative_fetch_refspec(neg_refspec: &str, mapped_src: &str) -> bool {
    let Some(pattern) = neg_refspec.strip_prefix('^') else {
        return false;
    };
    if pattern.is_empty() || pattern.contains(':') {
        return false;
    }
    if match_refspec_pattern(pattern, mapped_src).is_some() {
        return true;
    }
    if !pattern.starts_with("refs/") {
        let qualified = format!("refs/heads/{pattern}");
        return match_refspec_pattern(&qualified, mapped_src).is_some();
    }
    false
}

/// 按 Git `refspec.c` 声明顺序执行远端 fetch refspec 正向映射（R2-P1-04）：
/// - 先核对负向源规则，若源引用被任一负向规则排除则返回 `None`；
/// - 否则按配置声明顺序查找第一条匹配 `source_ref` 的正向规则，返回其映射出的本地跟踪目标引用。
pub(crate) fn resolve_forward_tracking_ref(
    source_ref: &str,
    refspecs: &[String],
) -> Option<String> {
    let excluded = refspecs
        .iter()
        .filter(|spec| spec.starts_with('^'))
        .any(|neg| is_excluded_by_negative_fetch_refspec(neg, source_ref));
    if excluded {
        return None;
    }

    for spec in refspecs {
        if spec.starts_with('^') {
            continue;
        }
        if let Some(dst) = map_positive_fetch_refspec_src_to_dst(spec, source_ref) {
            return Some(dst);
        }
    }
    None
}

/// 收集所有将本地远端跟踪引用 `full_remote_ref` 反向映射到有效远端分支（且未被负向源规则排除）的候选 `(remote, refs/heads/<branch>)`
fn collect_reverse_fetch_matches(
    full_remote_ref: &str,
    configured_remotes: &[String],
    fetch_refspecs_by_remote: &HashMap<String, Vec<String>>,
) -> BTreeSet<(String, String)> {
    let mut matched_targets: BTreeSet<(String, String)> = BTreeSet::new();

    for remote in configured_remotes {
        let Some(refspecs) = fetch_refspecs_by_remote.get(remote) else {
            continue;
        };
        let negatives: Vec<&str> = refspecs
            .iter()
            .map(String::as_str)
            .filter(|spec| spec.starts_with('^'))
            .collect();

        for spec in refspecs {
            if spec.starts_with('^') {
                continue;
            }
            let Some(mapped_src) = map_positive_fetch_refspec_dst_to_src(spec, full_remote_ref)
            else {
                continue;
            };
            let excluded = negatives
                .iter()
                .any(|neg| is_excluded_by_negative_fetch_refspec(neg, &mapped_src));
            if !excluded {
                matched_targets.insert((remote.clone(), mapped_src));
            }
        }
    }

    matched_targets
}

/// 依据全部已配置远端的有效 `remote.<name>.fetch` refspec，计算映射到 `full_remote_ref` 的唯一 `(remote_name, refs/heads/<branch>)`：
/// - 处理 `+` 强制标记、单 `*` 通配符、精确 refspec 及 `^` 负向源规则（R2-P1-03）；
/// - 0 映射或超过 1 个映射（如重叠远端 `team` 与 `team/sub`）时立即拒绝；
/// - 反向唯一后按 Git `refspec.c` 声明顺序执行正向映射核验，要求正向结果精确等于 `full_remote_ref`（R2-P1-04）；
/// - 若唯一映射到的远端分支名为空或恰为 `HEAD`，明确拒绝。
pub(super) fn resolve_unique_fetch_mapping(
    full_remote_ref: &str,
    configured_remotes: &[String],
    fetch_refspecs_by_remote: &HashMap<String, Vec<String>>,
) -> Result<(String, String), AppError> {
    let matched_targets = collect_reverse_fetch_matches(
        full_remote_ref,
        configured_remotes,
        fetch_refspecs_by_remote,
    );

    if matched_targets.is_empty() {
        return Err(AppError::invalid_input(format!(
            "远端引用 '{full_remote_ref}' 未被任何已配置远端的有效 fetch refspec 映射到远端分支，无法建立上游跟踪关系"
        )));
    }

    if matched_targets.len() > 1 {
        let candidates: Vec<String> = matched_targets
            .iter()
            .map(|(remote, merge_ref)| format!("{remote} -> {merge_ref}"))
            .collect();
        return Err(AppError::invalid_input(format!(
            "远端引用 '{full_remote_ref}' 同时命中多个有效 fetch refspec 映射（{}），存在重叠远端或上游歧义，已拒绝创建跟踪分支",
            candidates.join("；")
        )));
    }

    let (remote_name, merge_ref) = matched_targets.into_iter().next().expect("single match");
    let merge_branch = merge_ref.strip_prefix("refs/heads/").unwrap_or("");
    if merge_branch.is_empty() || merge_branch == "HEAD" {
        return Err(AppError::invalid_input(format!(
            "不允许基于远端 HEAD 引用 '{full_remote_ref}'（远端 '{remote_name}'）创建本地跟踪分支，请选择具体的远端分支"
        )));
    }

    // R2-P1-04：反向映射唯一后必须按远端 fetch refspec 声明顺序验证正向映射，
    // 防止同源多目标（如 `+refs/heads/*:refs/remotes/origin/*` 与 `+refs/heads/main:refs/remotes/origin/alias`）导致写后 upstream 指向错误目标
    let remote_refspecs = fetch_refspecs_by_remote
        .get(&remote_name)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let forward_target = resolve_forward_tracking_ref(&merge_ref, remote_refspecs);
    if forward_target.as_deref() != Some(full_remote_ref) {
        return Err(AppError::invalid_input(format!(
            "远端 '{remote_name}' 的 fetch refspec 将源分支 '{merge_ref}' 按顺序正向映射为 '{}' 而非所选目标 '{full_remote_ref}'，无法准确建立上游跟踪关系，已拒绝创建",
            forward_target.as_deref().unwrap_or("<none>")
        )));
    }

    Ok((remote_name, merge_ref))
}

/// 供只读引用树使用的有效 fetch refspec 唯一可跟踪目标推导（R2-P2-02 / R3-P2-01）：
/// - 与写端共用完全一致的反向匹配、负向源规则及正向按序核验逻辑；
/// - 仅当 `full_remote_ref` 唯一有效映射到单个 `(remote_name, refs/heads/<branch>)` 且源分支短名非空、非顶层 `HEAD` 时，
///   返回 `Some((remote_name, merge_branch_short_name))`（例如自定义 refspec `+refs/heads/release/*:refs/remotes/origin/feature/*`
///   下 `refs/remotes/origin/feature/HEAD` 返回 `Some(("origin/feature", "release/HEAD"))`）。
pub(crate) fn resolve_unique_tracking_target_from_fetch_refspecs(
    full_remote_ref: &str,
    configured_remotes: &[String],
    fetch_refspecs_by_remote: &HashMap<String, Vec<String>>,
) -> Option<(String, String)> {
    let matched_targets = collect_reverse_fetch_matches(
        full_remote_ref,
        configured_remotes,
        fetch_refspecs_by_remote,
    );

    let mut valid_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    for (remote_name, merge_ref) in matched_targets {
        let remote_refspecs = fetch_refspecs_by_remote
            .get(&remote_name)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if resolve_forward_tracking_ref(&merge_ref, remote_refspecs).as_deref()
            == Some(full_remote_ref)
        {
            valid_pairs.insert((remote_name, merge_ref));
        }
    }

    if valid_pairs.len() != 1 {
        return None;
    }
    let (remote_name, merge_ref) = valid_pairs.into_iter().next()?;
    let merge_branch = merge_ref.strip_prefix("refs/heads/")?;
    if merge_branch.is_empty() || merge_branch == "HEAD" {
        return None;
    }
    Some((remote_name, merge_branch.to_string()))
}
