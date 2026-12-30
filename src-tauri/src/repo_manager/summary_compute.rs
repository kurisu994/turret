use super::*;

/// 同步纯只读计算当前 HEAD 相对上游追踪分支的 `(ahead, behind)` 计数（受监管带超时，无上游返回 `(0, 0)`）
pub(super) fn probe_head_ahead_behind_sync(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    worktree_root: &Path,
    git_dir: &Path,
    timeout: Duration,
) -> (u32, u32) {
    if env_state.ensure_git_isolation_ready(extra_envs).is_err() {
        return (0, 0);
    }
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        worktree_root,
        Some(git_dir),
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    );
    match run_supervised_std_summary_cmd(env_state, cmd, timeout) {
        Some(stdout) => parse_ahead_behind_stdout(&stdout),
        None => (0, 0),
    }
}

/// 异步纯只读计算当前 HEAD 相对上游追踪分支的 `(ahead, behind)` 计数（受监管带超时，无上游返回 `(0, 0)`）
pub(super) async fn probe_head_ahead_behind_async(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    worktree_root: &Path,
    git_dir: &Path,
    timeout: Duration,
) -> (u32, u32) {
    let cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        worktree_root,
        Some(git_dir),
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    );
    match run_supervised_async_summary_cmd(env_state, cmd, timeout).await {
        Some(stdout) => parse_ahead_behind_stdout(&stdout),
        None => (0, 0),
    }
}

/// 同步计算单个书签的 `BookmarkRepoSummary`（P1-09：严格匹配已保存规范 `git_dir`、真实 Git 校验、探测失败返回 `None` 绝不伪造 `dirty=false`）
pub(super) fn compute_bookmark_summary_sync(
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    entry: &BookmarkEntry,
    open_handle: Option<&Arc<RepoHandle>>,
    timeout: Duration,
) -> Option<BookmarkRepoSummary> {
    let dedup_key = canonical_dedup_key(&entry.canonical_git_dir_path);

    if let Some(handle) = open_handle {
        if handle.is_session_active()
            && verify_live_worktree_identity_sync(
                &handle.canonical_paths(),
                handle.repo_id(),
                None,
                None,
            )
            .is_ok()
        {
            let snap = handle.latest_snapshot();
            let head_ref = snap
                .head_branch
                .as_ref()
                .map(|branch| format!("refs/heads/{branch}"));
            let dirty = !snap.files.is_empty() || snap.conflict_count > 0;
            let last_fetch_timestamp_ms =
                read_last_fetch_timestamp_ms(handle.git_dir(), handle.common_dir());
            let (ahead, behind) =
                if snap.head_kind == HeadKind::Normal && snap.head_branch.is_some() {
                    probe_head_ahead_behind_sync(
                        env_state,
                        extra_envs,
                        handle.worktree_root(),
                        handle.git_dir(),
                        timeout,
                    )
                } else {
                    (0, 0)
                };
            return Some(BookmarkRepoSummary {
                repo_id: Some(handle.repo_id().to_string()),
                head_ref,
                ahead,
                behind,
                diverged: ahead > 0 && behind > 0,
                dirty,
                last_fetch_timestamp_ms,
            });
        }
    }

    // 未打开但磁盘仍可达的仓库：核验规范 git_dir 精确匹配书签记录（杜绝子仓 `.git` 消失后向上发现父仓）
    let canonical = resolve_canonical_repo_paths(Path::new(&entry.worktree_path)).ok()?;
    if canonical_dedup_key(&canonical_path_to_string(&canonical.git_dir)) != dedup_key {
        return None;
    }
    verify_real_git_repo_identity_sync(env_state, extra_envs, &canonical, timeout).ok()?;

    // 脏状态探测失败或超时必须返回 None，绝不伪造 dirty=false
    let status_cmd = build_readonly_git_summary_command(
        env_state,
        extra_envs,
        &canonical.worktree_root,
        Some(&canonical.git_dir),
        &["status", "--porcelain=v1", "-z", "-uall"],
    );
    let status_stdout = run_supervised_std_summary_cmd(env_state, status_cmd, timeout)?;
    let dirty = !status_stdout.is_empty();

    let (head_ref, is_normal_branch) =
        match probe_disk_head_fast(&canonical.git_dir, &canonical.common_dir) {
            Ok(DiskHeadProbe::Resolved(kind, branch, _)) => {
                let full_ref = branch.map(|b| format!("refs/heads/{b}"));
                let normal = kind == HeadKind::Normal && full_ref.is_some();
                (full_ref, normal)
            }
            _ => {
                let sym_cmd = build_readonly_git_summary_command(
                    env_state,
                    extra_envs,
                    &canonical.worktree_root,
                    Some(&canonical.git_dir),
                    &["symbolic-ref", "-q", "HEAD"],
                );
                let parsed = run_supervised_std_summary_cmd(env_state, sym_cmd, timeout)
                    .and_then(|bytes| parse_symbolic_ref_line(&bytes));
                let has_branch = parsed.is_some();
                (parsed, has_branch)
            }
        };

    let last_fetch_timestamp_ms =
        read_last_fetch_timestamp_ms(&canonical.git_dir, &canonical.common_dir);
    let (ahead, behind) = if is_normal_branch {
        probe_head_ahead_behind_sync(
            env_state,
            extra_envs,
            &canonical.worktree_root,
            &canonical.git_dir,
            timeout,
        )
    } else {
        (0, 0)
    };

    Some(BookmarkRepoSummary {
        repo_id: Some(derive_repo_id(&canonical.git_dir)),
        head_ref,
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
        dirty,
        last_fetch_timestamp_ms,
    })
}

/// 异步非阻塞计算单个书签的 `BookmarkRepoSummary`（P1-09 / P2-07）
pub(super) async fn compute_bookmark_summary_async(
    env_state: EnvFixState,
    extra_envs: Vec<(OsString, OsString)>,
    entry: BookmarkEntry,
    open_handle: Option<Arc<RepoHandle>>,
    timeout: Duration,
) -> Option<BookmarkRepoSummary> {
    let dedup_key = canonical_dedup_key(&entry.canonical_git_dir_path);

    if let Some(handle) = open_handle {
        if handle.is_session_active() {
            let paths = handle.canonical_paths();
            let repo_id_for_check = handle.repo_id().to_string();
            let live_ok = tokio::task::spawn_blocking(move || {
                verify_live_worktree_identity_sync(&paths, &repo_id_for_check, None, None).is_ok()
            })
            .await
            .unwrap_or(false);
            if live_ok {
                let snap = handle.latest_snapshot();
                let head_ref = snap
                    .head_branch
                    .as_ref()
                    .map(|branch| format!("refs/heads/{branch}"));
                let dirty = !snap.files.is_empty() || snap.conflict_count > 0;
                let git_dir_for_fetch = handle.git_dir().to_path_buf();
                let common_dir_for_fetch = handle.common_dir().to_path_buf();
                let last_fetch_timestamp_ms = tokio::task::spawn_blocking(move || {
                    read_last_fetch_timestamp_ms(&git_dir_for_fetch, &common_dir_for_fetch)
                })
                .await
                .ok()
                .flatten();
                let (ahead, behind) =
                    if snap.head_kind == HeadKind::Normal && snap.head_branch.is_some() {
                        probe_head_ahead_behind_async(
                            &env_state,
                            &extra_envs,
                            handle.worktree_root(),
                            handle.git_dir(),
                            timeout,
                        )
                        .await
                    } else {
                        (0, 0)
                    };
                return Some(BookmarkRepoSummary {
                    repo_id: Some(handle.repo_id().to_string()),
                    head_ref,
                    ahead,
                    behind,
                    diverged: ahead > 0 && behind > 0,
                    dirty,
                    last_fetch_timestamp_ms,
                });
            }
        }
    }

    let wt_path = PathBuf::from(&entry.worktree_path);
    let canonical = tokio::task::spawn_blocking(move || resolve_canonical_repo_paths(&wt_path))
        .await
        .ok()?
        .ok()?;
    if canonical_dedup_key(&canonical_path_to_string(&canonical.git_dir)) != dedup_key {
        return None;
    }

    verify_real_git_repo_identity_async(&env_state, &extra_envs, &canonical, timeout)
        .await
        .ok()?;

    let status_cmd = build_readonly_git_summary_command(
        &env_state,
        &extra_envs,
        &canonical.worktree_root,
        Some(&canonical.git_dir),
        &["status", "--porcelain=v1", "-z", "-uall"],
    );
    let status_stdout = run_supervised_async_summary_cmd(&env_state, status_cmd, timeout).await?;
    let dirty = !status_stdout.is_empty();

    let git_dir_for_disk = canonical.git_dir.clone();
    let common_dir_for_disk = canonical.common_dir.clone();
    let (disk_head, last_fetch_timestamp_ms) = tokio::task::spawn_blocking(move || {
        let head = probe_disk_head_fast(&git_dir_for_disk, &common_dir_for_disk);
        let fetch_ts = read_last_fetch_timestamp_ms(&git_dir_for_disk, &common_dir_for_disk);
        (head, fetch_ts)
    })
    .await
    .ok()?;

    let (head_ref, is_normal_branch) = match disk_head {
        Ok(DiskHeadProbe::Resolved(kind, branch, _)) => {
            let full_ref = branch.map(|b| format!("refs/heads/{b}"));
            let normal = kind == HeadKind::Normal && full_ref.is_some();
            (full_ref, normal)
        }
        _ => {
            let sym_cmd = build_readonly_git_summary_command(
                &env_state,
                &extra_envs,
                &canonical.worktree_root,
                Some(&canonical.git_dir),
                &["symbolic-ref", "-q", "HEAD"],
            );
            let parsed = run_supervised_async_summary_cmd(&env_state, sym_cmd, timeout)
                .await
                .and_then(|bytes| parse_symbolic_ref_line(&bytes));
            let has_branch = parsed.is_some();
            (parsed, has_branch)
        }
    };

    let (ahead, behind) = if is_normal_branch {
        probe_head_ahead_behind_async(
            &env_state,
            &extra_envs,
            &canonical.worktree_root,
            &canonical.git_dir,
            timeout,
        )
        .await
    } else {
        (0, 0)
    };

    Some(BookmarkRepoSummary {
        repo_id: Some(derive_repo_id(&canonical.git_dir)),
        head_ref,
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
        dirty,
        last_fetch_timestamp_ms,
    })
}
