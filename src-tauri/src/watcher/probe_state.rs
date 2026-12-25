use super::*;

/// 单次纯只读定向探测产物（分别记录 Git 元数据摘要、逐已追踪文件摘要、工作区非噪声文件摘要及是否因上限截断而不完整）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct ProbeState {
    pub(super) git_metadata_hash: u64,
    pub(super) tracked_files: BTreeMap<String, u64>,
    pub(super) worktree_walk_hash: u64,
    pub(super) metadata_incomplete: bool,
    pub(super) worktree_incomplete: bool,
    pub(super) incomplete: bool,
}

impl ProbeState {
    pub(super) fn incomplete_kind(&self) -> Option<WatchEventKind> {
        if self.metadata_incomplete {
            Some(WatchEventKind::GitMetadata)
        } else if self.worktree_incomplete || self.incomplete {
            Some(WatchEventKind::Worktree)
        } else {
            None
        }
    }

    /// 比较已发布基线与新探测状态，返回变更触发类型；
    /// 任何元数据、工作区或已追踪路径集合/摘要变化均会触发刷新（绝不静默吸收新增或移除的已追踪路径）。
    pub(super) fn detect_change(&self, next: &Self) -> Option<WatchEventKind> {
        if self.git_metadata_hash != next.git_metadata_hash {
            return Some(WatchEventKind::GitMetadata);
        }
        if self.worktree_walk_hash != next.worktree_walk_hash {
            return Some(WatchEventKind::Worktree);
        }
        if self.tracked_files != next.tracked_files {
            return Some(WatchEventKind::Worktree);
        }
        None
    }
}

/// 监听器绑定的规范仓库身份（每轮探测前后复核，防止工作树根目录被移动、替换或指向符号链接后越界读取）
#[derive(Debug, Clone)]
pub(super) struct WatcherIdentity {
    repo_id: String,
    pub(super) worktree_root: PathBuf,
    pub(super) git_dir: PathBuf,
    pub(super) common_dir: PathBuf,
    pub(super) is_linked_worktree: bool,
    worktree_created: Option<SystemTime>,
    git_dir_created: Option<SystemTime>,
}

impl WatcherIdentity {
    pub(super) fn capture(handle: &RepoHandle) -> Self {
        let worktree_root = handle.worktree_root().to_path_buf();
        let git_dir = handle.git_dir().to_path_buf();
        let common_dir = handle.common_dir().to_path_buf();
        let worktree_created = fs::symlink_metadata(&worktree_root)
            .ok()
            .and_then(|meta| meta.created().ok());
        let git_dir_created = fs::symlink_metadata(&git_dir)
            .ok()
            .and_then(|meta| meta.created().ok());
        Self {
            repo_id: handle.repo_id().to_string(),
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree: handle.is_linked_worktree(),
            worktree_created,
            git_dir_created,
        }
    }

    /// 同步复核工作树根目录、`git_dir`、`common_dir` 与仓库解析结果是否与监听启动时完全一致
    pub(super) fn verify_sync(&self) -> Result<(), String> {
        verify_canonical_dir_identity("worktree root", &self.worktree_root, self.worktree_created)?;
        verify_canonical_dir_identity("git_dir", &self.git_dir, self.git_dir_created)?;
        if self.common_dir != self.git_dir {
            verify_canonical_dir_identity("common_dir", &self.common_dir, None)?;
        }

        let resolved = resolve_canonical_repo_paths(&self.worktree_root).map_err(|err| {
            format!(
                "Repository identity unavailable at '{}': {}",
                self.worktree_root.display(),
                err.message
            )
        })?;

        let matches = resolved.worktree_root == self.worktree_root
            && resolved.git_dir == self.git_dir
            && resolved.common_dir == self.common_dir
            && resolved.is_linked_worktree == self.is_linked_worktree
            && derive_repo_id(&resolved.git_dir) == self.repo_id;

        if !matches {
            return Err(format!(
                "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                self.repo_id,
                self.worktree_root.display(),
                self.git_dir.display(),
                self.common_dir.display(),
                self.is_linked_worktree,
                resolved.worktree_root.display(),
                resolved.git_dir.display(),
                resolved.common_dir.display(),
                resolved.is_linked_worktree,
            ));
        }

        Ok(())
    }
}

pub(super) fn verify_canonical_dir_identity(
    label: &str,
    expected_canonical: &Path,
    expected_created: Option<SystemTime>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(expected_canonical).map_err(|err| {
        format!(
            "Watched {label} '{}' is no longer accessible: {err}",
            expected_canonical.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "Watched {label} '{}' was replaced by a symlink or non-directory",
            expected_canonical.display()
        ));
    }
    if let (Some(expected_ts), Ok(actual_ts)) = (expected_created, meta.created()) {
        if actual_ts != expected_ts {
            return Err(format!(
                "Watched {label} '{}' directory identity changed (replaced in place)",
                expected_canonical.display()
            ));
        }
    }
    let actual_canon = fs::canonicalize(expected_canonical).map_err(|err| {
        format!(
            "Failed to canonicalize watched {label} '{}': {err}",
            expected_canonical.display()
        )
    })?;
    if actual_canon != expected_canonical {
        return Err(format!(
            "Watched {label} '{}' canonical path drifted to '{}'",
            expected_canonical.display(),
            actual_canon.display()
        ));
    }
    Ok(())
}

/// 工作区遍历期间必须整棵跳过的实际 `git_dir` / `common_dir` 子树集合（支持工作树内任意名称 separate git dir，如 `.meta`）
pub(super) struct ExcludedSubtrees {
    canonical_paths: Vec<PathBuf>,
    rel_from_worktree: Vec<PathBuf>,
}

impl ExcludedSubtrees {
    pub(super) fn from_identity(identity: &WatcherIdentity) -> Self {
        let mut canonical_paths = Vec::new();
        let mut rel_from_worktree = Vec::new();

        let clean_wt = clean_lexical_path(&identity.worktree_root);
        let candidates = [&identity.git_dir, &identity.common_dir];
        for dir in candidates {
            let clean = clean_lexical_path(dir);
            if !canonical_paths.contains(&clean) {
                canonical_paths.push(clean.clone());
            }
            if let Ok(canon) = fs::canonicalize(dir) {
                if !canonical_paths.contains(&canon) {
                    canonical_paths.push(canon.clone());
                }
                if let Ok(rel) = canon.strip_prefix(&identity.worktree_root) {
                    let clean_rel = clean_lexical_path(rel);
                    if !clean_rel.as_os_str().is_empty()
                        && clean_rel.as_path() != Path::new(".")
                        && !rel_from_worktree.contains(&clean_rel)
                    {
                        rel_from_worktree.push(clean_rel);
                    }
                }
            }
            if let Ok(rel) = clean.strip_prefix(&clean_wt) {
                let clean_rel = clean_lexical_path(rel);
                if !clean_rel.as_os_str().is_empty()
                    && clean_rel.as_path() != Path::new(".")
                    && !rel_from_worktree.contains(&clean_rel)
                {
                    rel_from_worktree.push(clean_rel);
                }
            }
        }

        Self {
            canonical_paths,
            rel_from_worktree,
        }
    }

    pub(super) fn is_excluded(&self, abs_path: &Path, rel_path: &Path) -> bool {
        if self
            .rel_from_worktree
            .iter()
            .any(|ex| rel_path == ex || rel_path.starts_with(ex))
        {
            return true;
        }
        let clean_abs = clean_lexical_path(abs_path);
        self.canonical_paths
            .iter()
            .any(|ex| clean_abs == *ex || clean_abs.starts_with(ex))
    }
}

#[derive(Debug)]
pub(super) enum ProbeError {
    IdentityDrifted(String),
    Cancelled,
    Failed(AppError),
}

pub(super) enum SafeOpenError {
    NotRegularOrSymlink,
    IdentityDrifted(String),
    Io,
}

pub(super) enum ProbeIoError {
    Cancelled,
    IdentityDrifted(String),
    NotRegularOrSymlink,
    Io,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FileHashBudget {
    pub(super) full_hash_limit: u64,
    pub(super) sample_bytes: usize,
}

pub(super) struct ProbeRunCtx<'a> {
    pub(super) limits: ProbeLimits,
    pub(super) remaining_io_bytes: &'a mut u64,
    pub(super) cancel_flag: &'a AtomicBool,
    pub(super) incomplete: bool,
}

impl ProbeRunCtx<'_> {
    pub(super) fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire)
    }
}
