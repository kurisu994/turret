use super::*;

/// 对给定原始路径执行定向监听分类：
/// 1. 优先识别 `git_dir` 与 `common_dir` 内部路径，**严格排除 `objects/`**（零 `stat`）；
/// 2. 精确放行 `git_dir` 下 `HEAD`、`index`、`MERGE_HEAD`、`REBASE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge/`、`rebase-apply/`、`sequencer/` 以及 `common_dir`（含普通仓 `git_dir`）下 `packed-refs`、`refs/`；
/// 3. 过滤工作区中的巨型噪声目录（`node_modules`、`target`、`.git`、`dist`、`build`、`.next`、`.cache`）；
/// 4. 相对路径自动按 `worktree_root` 解析。
pub fn classify_watched_path(
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    candidate: &Path,
) -> WatchedPathClass {
    if candidate.as_os_str().is_empty() {
        return WatchedPathClass::OutsideRepo;
    }

    let clean_worktree = clean_lexical_path(worktree_root);
    let clean_git_dir = clean_lexical_path(git_dir);
    let clean_common_dir = clean_lexical_path(common_dir);

    let resolved_candidate = resolve_candidate_path(
        &clean_worktree,
        &clean_git_dir,
        &clean_common_dir,
        candidate,
    );

    // 1. 优先匹配 `git_dir`（兼容普通仓、linked worktree 及 `--separate-git-dir`）
    if let Some(rel) = strip_prefix_with_safe_alias(&resolved_candidate, &clean_git_dir) {
        return classify_git_dir_relative(&rel, true);
    }

    // 2. 再匹配独立的 `common_dir`（linked worktree 共享 `packed-refs` / `refs/` 并严格排除 `objects/`）
    if clean_common_dir != clean_git_dir {
        if let Some(rel) = strip_prefix_with_safe_alias(&resolved_candidate, &clean_common_dir) {
            return classify_git_dir_relative(&rel, false);
        }
    }

    // 3. 匹配工作区相对路径并过滤噪声目录
    if let Some(rel) = strip_prefix_with_safe_alias(&resolved_candidate, &clean_worktree) {
        return classify_worktree_relative(&rel);
    }

    WatchedPathClass::OutsideRepo
}

pub(super) fn resolve_candidate_path(
    clean_worktree: &Path,
    clean_git_dir: &Path,
    clean_common_dir: &Path,
    candidate: &Path,
) -> PathBuf {
    let clean_cand = clean_lexical_path(candidate);
    if clean_cand.is_absolute()
        || clean_cand.starts_with(clean_git_dir)
        || clean_cand.starts_with(clean_common_dir)
        || clean_cand.starts_with(clean_worktree)
    {
        clean_cand
    } else {
        clean_lexical_path(&clean_worktree.join(clean_cand))
    }
}

pub(super) fn classify_git_dir_relative(rel: &Path, is_local_git_dir: bool) -> WatchedPathClass {
    let comps: Vec<&OsStr> = rel
        .components()
        .filter_map(|comp| match comp {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();

    let Some(&first) = comps.first() else {
        return WatchedPathClass::IgnoredGitInternal;
    };

    // 严格排除 `objects/` 下任意路径（绝不放行、绝不 stat）
    if first == OsStr::new("objects") {
        return WatchedPathClass::IgnoredObjects;
    }

    // `common_dir` 与 `git_dir` 均放行 `packed-refs` 与 `refs/`
    if comps.len() == 1 && is_in_name_list(first, WATCHED_COMMON_DIR_FILES) {
        return WatchedPathClass::GitMetadata;
    }
    if is_in_name_list(first, WATCHED_COMMON_DIR_DIRS) {
        return WatchedPathClass::GitMetadata;
    }

    // 仅当前工作区专属的 `git_dir` 放行 `HEAD`、`index` 与进行中操作标记
    if is_local_git_dir {
        if comps.len() == 1 && is_in_name_list(first, WATCHED_GIT_DIR_FILES) {
            return WatchedPathClass::GitMetadata;
        }
        if is_in_name_list(first, WATCHED_GIT_DIR_DIRS) {
            return WatchedPathClass::GitMetadata;
        }
    }

    WatchedPathClass::IgnoredGitInternal
}

pub(super) fn classify_worktree_relative(rel: &Path) -> WatchedPathClass {
    let comps: Vec<&OsStr> = rel
        .components()
        .filter_map(|comp| match comp {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();

    if comps.is_empty() {
        return WatchedPathClass::Worktree;
    }

    // 若针对 linked worktree 传入相对 `.git/objects/...` 路径，仍严格归类为 `IgnoredObjects`
    if comps[0] == OsStr::new(".git") && comps.get(1) == Some(&OsStr::new("objects")) {
        return WatchedPathClass::IgnoredObjects;
    }

    if comps.iter().any(|&seg| is_noise_dir_name(seg)) {
        return WatchedPathClass::IgnoredNoiseDir;
    }

    WatchedPathClass::Worktree
}

pub(super) fn is_in_name_list(segment: &OsStr, list: &[&str]) -> bool {
    list.iter().any(|&name| segment == OsStr::new(name))
}

pub(super) fn is_noise_dir_name(segment: &OsStr) -> bool {
    is_in_name_list(segment, IGNORED_NOISE_DIR_NAMES)
}

pub(super) fn is_never_stat_segment(segment: &OsStr) -> bool {
    segment == OsStr::new("objects") || is_noise_dir_name(segment)
}

/// 词法规范化路径（消除 `.` 与可消解的 `..`，零磁盘 IO）
pub(super) fn clean_lexical_path(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    if stack.is_empty() {
        PathBuf::from(".")
    } else {
        stack.iter().collect()
    }
}

/// 安全剥离目录前缀：优先纯词法匹配（零 syscall），仅在绝对路径别名失配时规范化安全祖先（绝不 stat `objects/` 或噪声目录）
pub(super) fn strip_prefix_with_safe_alias(
    clean_candidate: &Path,
    clean_base: &Path,
) -> Option<PathBuf> {
    if let Ok(rel) = clean_candidate.strip_prefix(clean_base) {
        return Some(rel.to_path_buf());
    }

    if !clean_candidate.is_absolute() || !clean_base.is_absolute() {
        return None;
    }

    let canon_base = fs::canonicalize(clean_base).unwrap_or_else(|_| clean_base.to_path_buf());
    if let Ok(rel) = clean_candidate.strip_prefix(&canon_base) {
        return Some(rel.to_path_buf());
    }

    let canon_cand = canonicalize_existing_prefix_without_entering_excluded(clean_candidate);
    canon_cand
        .strip_prefix(&canon_base)
        .ok()
        .map(Path::to_path_buf)
}

/// 仅对位于 `objects` 与噪声目录之前的安全祖先路径尝试规范化，彻底杜绝对 `objects/` 执行任何 `stat`
pub(super) fn canonicalize_existing_prefix_without_entering_excluded(path: &Path) -> PathBuf {
    let mut safe_prefix = PathBuf::new();
    let mut tail = PathBuf::new();
    let mut hit_excluded = false;

    for comp in path.components() {
        if !hit_excluded {
            if let Component::Normal(seg) = comp {
                if is_never_stat_segment(seg) {
                    hit_excluded = true;
                    tail.push(comp.as_os_str());
                    continue;
                }
            }
            safe_prefix.push(comp.as_os_str());
        } else {
            tail.push(comp.as_os_str());
        }
    }

    let mut existing = safe_prefix;
    let mut missing_rev: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canon) = fs::canonicalize(&existing) {
            let mut rebuilt = canon;
            for seg in missing_rev.into_iter().rev() {
                rebuilt.push(seg);
            }
            if !tail.as_os_str().is_empty() {
                rebuilt.push(tail);
            }
            return rebuilt;
        }
        let Some(name) = existing.file_name().map(OsStr::to_os_string) else {
            break;
        };
        missing_rev.push(name);
        if !existing.pop() {
            break;
        }
    }

    path.to_path_buf()
}

/// 64 位 FNV-1a 轻量非加密增量哈希器（用于定向元数据与工作区文件只读指纹比对）
pub(super) struct Fnv1a64 {
    state: u64,
}

impl Fnv1a64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    pub(super) fn new() -> Self {
        Self {
            state: Self::OFFSET_BASIS,
        }
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state ^= u64::from(byte);
            self.state = self.state.wrapping_mul(Self::PRIME);
        }
    }

    pub(super) fn update_u64(&mut self, value: u64) {
        self.update(&value.to_le_bytes());
    }

    pub(super) fn update_u128(&mut self, value: u128) {
        self.update(&value.to_le_bytes());
    }

    pub(super) fn finish(&self) -> u64 {
        self.state
    }
}
