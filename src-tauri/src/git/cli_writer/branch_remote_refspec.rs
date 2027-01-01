//! F1 远端跟踪 Fetch refspec 解析、负向源规则、双向正向顺序核验与远端归属推导（供读写两端共用）。

use crate::ipc::AppError;
use std::collections::{BTreeSet, HashMap};

/// 解析 `git config --list --null` 原始字节，提取全部 `remote.<name>.fetch` 条目（按配置出现顺序保留）
///
/// W4A-R1-P0-01：Git 2.40+ 中空的 `remote.<name>.fetch =` 绝不会清空此前累积的 fetch refspec
/// （空源表示 HEAD 且前置所有映射继续生效），此处原样保留全部条目（含空值标记 `""`）以供上层准确校验。
pub(crate) fn parse_remote_fetch_refspecs_from_config_null(
    raw: &[u8],
) -> HashMap<String, Vec<String>> {
    let mut by_remote: HashMap<String, Vec<String>> = HashMap::new();
    for entry in raw.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(entry);
        let (key, value) = match text.split_once('\n') {
            Some((k, v)) => (k, v),
            None => (text.as_ref(), ""),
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
        // W4A-R4-P0-01：`git config --list --null` 已通过 NUL 明确分隔配置值，
        // 严禁调用 Rust `.trim()` 裁掉 `U+00A0`（NBSP）等 Git 允许的合法引用字符
        let specs = by_remote.entry(remote_name.to_string()).or_default();
        specs.push(value.to_string());
    }
    by_remote
}

/// 规范化后的正向 fetch refspec 本地目标模式（精确区分精确映射与通配映射，W4A-R2-P1-02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NormalizedFetchDst {
    /// 精确映射目标（不含 `*`，已严格按 Git `remote.c` `get_local_ref()` 规则规范化）
    Exact(String),
    /// 通配映射目标（恰含单个 `*`，按 Git 通配展开语义保留原始模式而不错误收窄为 `refs/heads/*`）
    Glob(String),
    /// 无法静态证明安全或不重叠的畸形或多通配符模式（保守判冲突）
    Unprovable(String),
}

impl NormalizedFetchDst {
    /// 返回用于诊断日志与错误详情展示的原始/规范化模式文本
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Exact(s) | Self::Glob(s) | Self::Unprovable(s) => s.as_str(),
        }
    }
}

/// 严格按 Git 2.40+ `remote.c` `get_local_ref()` 规则规范化**精确**（无通配符）fetch refspec 的本地目标（W4A-R2-P1-02 / W4A-R4-P0-01）：
/// - 已以 `refs/` 开头：原样返回；
/// - 以 `heads/`、`tags/`、`remotes/` 开头：补齐 `refs/` 前缀（如 `remotes/origin/tags/v1` -> `refs/remotes/origin/tags/v1`）；
/// - 其余任意简写（如 `v1`、`notes/test`、`replace/foo`、`HEAD`，无论源是否为标签）：一律补齐 `refs/heads/<dst>`；
/// - 严禁对原始目标执行 Unicode `trim()`，完整保留 `U+00A0` 等合法 Git 引用字符。
pub(crate) fn normalize_exact_fetch_refspec_dst(raw_dst: &str) -> String {
    if raw_dst.is_empty() || raw_dst.starts_with("refs/") {
        return raw_dst.to_string();
    }
    if raw_dst.starts_with("heads/")
        || raw_dst.starts_with("tags/")
        || raw_dst.starts_with("remotes/")
    {
        return format!("refs/{raw_dst}");
    }
    format!("refs/heads/{raw_dst}")
}

/// 按 Git 2.40+ `remote.c` 语义区分精确映射与通配映射规范化单条 fetch refspec 的本地目标（`dst`）模式（W4A-R2-P1-02 / W4A-R4-P0-01）：
/// - 通配映射（`src` 或 `dst` 含 `*`）：遵循 Git 通配先展开原始模式语义，原样保留 `dst`（如 `+*:*` 保留 `*` 覆盖完整 `refs/*`，绝不错误收窄为 `refs/heads/*`）；
/// - 精确映射（均不含 `*`）：按 `get_local_ref()` 规范化（如 `refs/tags/v1:v1` -> `refs/heads/v1`，`refs/heads/main:notes/test` -> `refs/heads/notes/test`）；
/// - 原样保留配置值字节与合法 Unicode 引用字符（如尾部 `U+00A0`），严禁调用 `trim()`。
pub(crate) fn normalize_fetch_refspec_dst(src: &str, raw_dst: &str) -> String {
    if raw_dst.is_empty() || src.contains('*') || raw_dst.contains('*') {
        return raw_dst.to_string();
    }
    normalize_exact_fetch_refspec_dst(raw_dst)
}

/// 从单条原始 fetch refspec 中提取区分精确/通配/不可证明模式的正向本地目标（忽略空项、负向 `^` 与无写入目标的项，原样保留合法 Unicode 引用字符，W4A-R2-P1-02 / W4A-R4-P0-01）
pub(crate) fn extract_normalized_positive_fetch_dst(raw_spec: &str) -> Option<NormalizedFetchDst> {
    if raw_spec.is_empty() || raw_spec.starts_with('^') {
        return None;
    }
    if raw_spec.chars().any(char::is_control) {
        return Some(NormalizedFetchDst::Unprovable(raw_spec.to_string()));
    }
    let body = raw_spec.strip_prefix('+').unwrap_or(raw_spec);
    let (src, dst) = body.split_once(':')?;
    if dst.is_empty() {
        return None;
    }
    if dst.contains(':') || src.is_empty() {
        return Some(NormalizedFetchDst::Unprovable(raw_spec.to_string()));
    }
    let src_stars = src.matches('*').count();
    let dst_stars = dst.matches('*').count();
    match (src_stars, dst_stars) {
        (0, 0) => Some(NormalizedFetchDst::Exact(normalize_exact_fetch_refspec_dst(
            dst,
        ))),
        (1, 1) => Some(NormalizedFetchDst::Glob(dst.to_string())),
        _ => Some(NormalizedFetchDst::Unprovable(raw_spec.to_string())),
    }
}

/// 判断规范化后的 refspec 目标模式是否精确或通配匹配给定规范引用名 `target_ref`（无法静态证明不重叠时保守判冲突，W4A-R2-P1-02）
pub(crate) fn refspec_dst_pattern_matches_ref(
    dst_pat: &NormalizedFetchDst,
    target_ref: &str,
) -> bool {
    match dst_pat {
        NormalizedFetchDst::Exact(exact_dst) => exact_dst == target_ref,
        NormalizedFetchDst::Glob(glob_dst) => {
            if let Some((pre, suf)) = glob_dst.split_once('*') {
                if suf.contains('*') {
                    return true;
                }
                target_ref.len() >= pre.len() + suf.len()
                    && target_ref.starts_with(pre)
                    && target_ref.ends_with(suf)
            } else {
                true
            }
        }
        NormalizedFetchDst::Unprovable(_) => true,
    }
}

/// 判断规范化后的 refspec 目标模式是否可能与指定命名空间前缀 `namespace_prefix`（如 `refs/remotes/origin/`）相交（无法静态证明不重叠时保守判冲突，W4A-R2-P1-02）
pub(crate) fn refspec_dst_may_intersect_namespace(
    dst_pat: &NormalizedFetchDst,
    namespace_prefix: &str,
) -> bool {
    let ns_no_slash = namespace_prefix.trim_end_matches('/');
    match dst_pat {
        NormalizedFetchDst::Exact(exact_dst) => {
            exact_dst.starts_with(namespace_prefix) || exact_dst == ns_no_slash
        }
        NormalizedFetchDst::Glob(glob_dst) => {
            if let Some((pre, suf)) = glob_dst.split_once('*') {
                if suf.contains('*') {
                    return true;
                }
                pre.starts_with(namespace_prefix) || namespace_prefix.starts_with(pre)
            } else {
                true
            }
        }
        NormalizedFetchDst::Unprovable(_) => true,
    }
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

    let normalized_dst_pat = normalize_fetch_refspec_dst(src_pat, dst_pat);
    let matched = match_refspec_pattern(&normalized_dst_pat, full_remote_ref)?;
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

    let qualified_src_pat = if src_has_star || src_pat.starts_with("refs/") {
        src_pat.to_string()
    } else {
        format!("refs/heads/{src_pat}")
    };
    let matched = match_refspec_pattern(&qualified_src_pat, source_ref)?;
    let normalized_dst_pat = normalize_fetch_refspec_dst(src_pat, dst_pat);
    let raw_dst = match matched {
        Some(wildcard_seg) => {
            let (dst_prefix, dst_suffix) = normalized_dst_pat.split_once('*')?;
            if dst_suffix.contains('*') {
                return None;
            }
            format!("{dst_prefix}{wildcard_seg}{dst_suffix}")
        }
        None => normalized_dst_pat,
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
