use super::*;

pub(super) fn has_symlink_parent(worktree_root: &Path, segments: &[OsString]) -> bool {
    if segments.len() <= 1 {
        return false;
    }
    let mut cursor = worktree_root.to_path_buf();
    for seg in &segments[..segments.len() - 1] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

pub(super) fn probe_single_tracked_file(
    identity: &WatcherIdentity,
    excluded: &ExcludedSubtrees,
    encoded_repo_path: &str,
    should_hash_content: bool,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<Option<u64>, ProbeError> {
    if ctx.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    let Some((rel_path, segments)) = decode_safe_repo_rel_segments(encoded_repo_path) else {
        return Ok(None);
    };
    let full_path = identity.worktree_root.join(&rel_path);
    if excluded.is_excluded(&full_path, &rel_path) {
        return Ok(None);
    }

    let mut hasher = Fnv1a64::new();
    hasher.update(encoded_repo_path.as_bytes());
    hasher.update(b"\0");

    if has_symlink_parent(&identity.worktree_root, &segments) {
        hasher.update(b"P");
        return Ok(Some(hasher.finish()));
    }

    match fs::symlink_metadata(&full_path) {
        Ok(meta) => {
            hash_portable_file_meta(&mut hasher, &full_path, &meta, true);
            if meta.file_type().is_symlink() {
                hasher.update(b"L");
                if let Ok(target) = fs::read_link(&full_path) {
                    let bytes = target.as_os_str().as_encoded_bytes();
                    hasher.update_u64(bytes.len() as u64);
                    hasher.update(bytes);
                }
            } else if meta.is_file() {
                let len = meta.len();
                hasher.update(b"F");
                hasher.update_u64(len);
                hasher.update_u128(metadata_mtime_nanos(&meta));
                if should_hash_content {
                    let budget = FileHashBudget {
                        full_hash_limit: ctx.limits.max_tracked_full_hash_bytes,
                        sample_bytes: ctx.limits.tracked_sample_bytes,
                    };
                    match hash_regular_file_content(
                        &mut hasher,
                        &identity.worktree_root,
                        &full_path,
                        len,
                        budget,
                        ctx,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                        Err(ProbeIoError::IdentityDrifted(msg)) => {
                            return Err(ProbeError::IdentityDrifted(msg));
                        }
                        Err(ProbeIoError::NotRegularOrSymlink) => {
                            hasher.update(b"S");
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Io) => {
                            hasher.update(b"R");
                            ctx.incomplete = true;
                        }
                    }
                } else {
                    ctx.incomplete = true;
                }
            } else if meta.is_dir() {
                hasher.update(b"D");
            } else {
                hasher.update(b"O");
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => hasher.update(b"M"),
        Err(_) => {
            hasher.update(b"E");
            ctx.incomplete = true;
        }
    }

    Ok(Some(hasher.finish()))
}

/// 单独探测所有已追踪路径（含位于 `.gitignore` 或噪声目录内的已追踪文件），确保修改与权限变更必被感知
pub(super) fn probe_tracked_files_map(
    identity: &WatcherIdentity,
    excluded: &ExcludedSubtrees,
    tracked_paths: &BTreeSet<String>,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<BTreeMap<String, u64>, ProbeError> {
    let should_hash_content = tracked_paths.len() <= ctx.limits.max_tracked_content_hash_files;
    if !should_hash_content {
        ctx.incomplete = true;
    }
    let mut result = BTreeMap::new();
    for repo_path in tracked_paths {
        if let Some(digest) =
            probe_single_tracked_file(identity, excluded, repo_path, should_hash_content, ctx)?
        {
            result.insert(repo_path.clone(), digest);
        }
    }
    Ok(result)
}

/// 有界只读遍历工作区可见非噪声文件：
/// 1. 递归前严格跳过噪声目录与工作树内任意名称的实际 `git_dir` / `common_dir` 子树（如 `.meta` 及 `objects/`）；
/// 2. 枚举阶段达到条目上限立即截断而不全量收集排序，同时置位 `ctx.incomplete = true` 安排有界权威重扫；
/// 3. 纳入可移植文件类型、`readonly` 与可执行位元信息，且受单轮 I/O 字节预算保护。
pub(super) fn probe_worktree_walk_digest(
    identity: &WatcherIdentity,
    excluded: &ExcludedSubtrees,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<u64, ProbeError> {
    let mut hasher = Fnv1a64::new();
    let mut queue: VecDeque<(PathBuf, PathBuf, usize)> = VecDeque::new();
    queue.push_back((identity.worktree_root.clone(), PathBuf::new(), 0));

    let mut walked_entries = 0usize;
    let mut hashed_files = 0usize;

    while let Some((abs_dir, rel_dir, depth)) = queue.pop_front() {
        if ctx.is_cancelled() {
            return Err(ProbeError::Cancelled);
        }
        let Ok(read_dir) = fs::read_dir(&abs_dir) else {
            ctx.incomplete = true;
            continue;
        };

        let remaining_entries = ctx
            .limits
            .max_worktree_walk_entries
            .saturating_sub(walked_entries);
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        let mut dir_truncated = false;

        for entry_res in read_dir {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            let Ok(entry) = entry_res else {
                ctx.incomplete = true;
                continue;
            };
            let file_name = entry.file_name();
            let entry_path = entry.path();
            let child_rel = rel_dir.join(&file_name);

            // 直接跳过噪声目录与实际 git_dir/common_dir（零 stat、零递归、零预算消耗）
            if is_noise_dir_name(&file_name) || excluded.is_excluded(&entry_path, &child_rel) {
                continue;
            }
            if children.len() >= remaining_entries {
                dir_truncated = true;
                ctx.incomplete = true;
                break;
            }
            children.push((file_name, entry_path));
        }
        children.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));

        for (file_name, entry_path) in children {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            walked_entries += 1;

            let Ok(meta) = fs::symlink_metadata(&entry_path) else {
                ctx.incomplete = true;
                continue;
            };
            let child_rel = rel_dir.join(&file_name);

            if meta.file_type().is_symlink() {
                let rel_bytes = child_rel.as_os_str().as_encoded_bytes();
                hasher.update(b"WL:");
                hasher.update_u64(rel_bytes.len() as u64);
                hasher.update(rel_bytes);
                hash_portable_file_meta(&mut hasher, &entry_path, &meta, false);
                if let Ok(target) = fs::read_link(&entry_path) {
                    let target_bytes = target.as_os_str().as_encoded_bytes();
                    hasher.update_u64(target_bytes.len() as u64);
                    hasher.update(target_bytes);
                }
                hasher.update(b"\0");
            } else if meta.is_dir() {
                if depth < ctx.limits.max_worktree_walk_depth {
                    queue.push_back((entry_path, child_rel, depth + 1));
                } else {
                    hasher.update(b"WDEPTH\0");
                    ctx.incomplete = true;
                }
            } else if meta.is_file() {
                let rel_bytes = child_rel.as_os_str().as_encoded_bytes();
                let len = meta.len();
                hasher.update(b"WF:");
                hasher.update_u64(rel_bytes.len() as u64);
                hasher.update(rel_bytes);
                hash_portable_file_meta(&mut hasher, &entry_path, &meta, true);
                hasher.update_u64(len);
                hasher.update_u128(metadata_mtime_nanos(&meta));
                if hashed_files < ctx.limits.max_worktree_content_hash_files
                    && len <= ctx.limits.max_worktree_content_hash_bytes
                {
                    hashed_files += 1;
                    let budget = FileHashBudget {
                        full_hash_limit: ctx.limits.max_worktree_content_hash_bytes,
                        sample_bytes: ctx.limits.tracked_sample_bytes,
                    };
                    match hash_regular_file_content(
                        &mut hasher,
                        &identity.worktree_root,
                        &entry_path,
                        len,
                        budget,
                        ctx,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                        Err(ProbeIoError::IdentityDrifted(msg)) => {
                            return Err(ProbeError::IdentityDrifted(msg));
                        }
                        Err(ProbeIoError::NotRegularOrSymlink) => {
                            hasher.update(b"S");
                            ctx.incomplete = true;
                        }
                        Err(ProbeIoError::Io) => {
                            hasher.update(b"R");
                            ctx.incomplete = true;
                        }
                    }
                } else {
                    ctx.incomplete = true;
                }
                hasher.update(b"\0");
            }
        }

        if dir_truncated {
            hasher.update(b"WTRUNC\0");
            return Ok(hasher.finish());
        }
    }

    Ok(hasher.finish())
}

pub(super) fn collect_tracked_repo_paths(handle: &RepoHandle) -> BTreeSet<String> {
    let fixed = handle.latest_fixed_index_snapshot();
    fixed
        .entries
        .into_iter()
        .map(|entry| entry.repo_path)
        .collect()
}

pub(super) fn probe_repo_state_sync(
    identity: &WatcherIdentity,
    tracked_paths: &BTreeSet<String>,
    limits: ProbeLimits,
    cancel_flag: &AtomicBool,
) -> Result<ProbeState, ProbeError> {
    if cancel_flag.load(Ordering::Acquire) {
        return Err(ProbeError::Cancelled);
    }
    // 探测前复核工作树根目录与 git_dir 规范化身份，防止漂移后越界读取
    identity
        .verify_sync()
        .map_err(ProbeError::IdentityDrifted)?;

    let excluded = ExcludedSubtrees::from_identity(identity);
    let (git_metadata_hash, metadata_incomplete) =
        probe_git_metadata_digest(identity, limits, cancel_flag)?;

    identity
        .verify_sync()
        .map_err(ProbeError::IdentityDrifted)?;

    let mut remaining_worktree_io = limits.max_probe_total_io_bytes;
    let mut worktree_ctx = ProbeRunCtx {
        limits,
        remaining_io_bytes: &mut remaining_worktree_io,
        cancel_flag,
        incomplete: false,
    };
    let tracked_files =
        probe_tracked_files_map(identity, &excluded, tracked_paths, &mut worktree_ctx)?;
    let worktree_walk_hash = probe_worktree_walk_digest(identity, &excluded, &mut worktree_ctx)?;

    // 探测收尾再次复核根目录身份，拦截探测期间发生的替换竞态
    identity
        .verify_sync()
        .map_err(ProbeError::IdentityDrifted)?;

    let worktree_incomplete = worktree_ctx.incomplete;
    Ok(ProbeState {
        git_metadata_hash,
        tracked_files,
        worktree_walk_hash,
        metadata_incomplete,
        worktree_incomplete,
        incomplete: metadata_incomplete || worktree_incomplete,
    })
}
