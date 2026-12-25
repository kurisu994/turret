use super::*;

/// 校验固定快照不存在未合并冲突条目（任意 `stage != 0` 或冲突状态立即返回 `RepoConflict`）
pub(super) fn ensure_no_unmerged_conflicts(fixed: &FixedIndexSnapshot) -> Result<(), AppError> {
    let mut conflicted_paths: BTreeSet<String> = BTreeSet::new();
    for entry in &fixed.entries {
        if entry.stage != 0 {
            conflicted_paths.insert(entry.repo_path.clone());
        }
    }
    for file in &fixed.files {
        if file.is_conflicted
            || file.index_status == FileChangeStatus::Conflicted
            || file.worktree_status == FileChangeStatus::Conflicted
        {
            conflicted_paths.insert(file.repo_path.clone());
        }
    }
    if !conflicted_paths.is_empty() {
        let paths_vec: Vec<String> = conflicted_paths.into_iter().collect();
        let mut err = AppError::repo_conflict(
            format!(
                "Cannot build AI commit context while {} unmerged conflict path(s) exist in the index",
                paths_vec.len()
            ),
            None,
            None,
            Some(fixed.index_version),
        );
        err.details = Some(serde_json::json!({
            "reason": "unresolved_conflicts",
            "conflictedPaths": paths_vec,
        }));
        return Err(err);
    }
    Ok(())
}

/// 解析不可变提交对象（`git --no-replace-objects cat-file commit <oid>`）头部中的原始 `parent <oid>` 列表（仅扫描首个空行之前）
fn parse_commit_parent_oids(raw_commit: &[u8]) -> Result<Vec<String>, AppError> {
    let mut saw_tree = false;
    let mut parents = Vec::new();

    for raw_line in raw_commit.split(|&b| b == b'\n') {
        if raw_line.is_empty() {
            break;
        }
        if let Some(tree_bytes) = raw_line.strip_prefix(b"tree ") {
            let tree_str = std::str::from_utf8(tree_bytes).map_err(|_| {
                AppError::git_error(
                    "Malformed non-UTF-8 tree header in commit object",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;
            validate_oid_str(tree_str, "commit tree header")?;
            saw_tree = true;
        } else if let Some(parent_bytes) = raw_line.strip_prefix(b"parent ") {
            let parent_str = std::str::from_utf8(parent_bytes).map_err(|_| {
                AppError::git_error(
                    "Malformed non-UTF-8 parent header in commit object",
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            })?;
            validate_oid_str(parent_str, "commit parent header")?;
            parents.push(parent_str.to_ascii_lowercase());
        }
    }

    if !saw_tree {
        return Err(AppError::git_error(
            "Malformed commit object: missing required 'tree' header",
            None,
            None,
            None,
            None,
            None,
        ));
    }

    Ok(parents)
}

/// 根据提交模式与 `FixedIndexSnapshot` 的不可变 HEAD 状态解析真实对比基线
pub(super) async fn resolve_commit_base_scope(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    fixed: &FixedIndexSnapshot,
    commit_mode: AiCommitMode,
    empty_tree_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<ResolvedBaseScope, AppError> {
    match commit_mode {
        AiCommitMode::Normal => match fixed.head_kind {
            HeadKind::Unborn => Ok(ResolvedBaseScope {
                base_ref_label: "EMPTY_TREE".to_string(),
                base_oid: empty_tree_oid.to_string(),
            }),
            HeadKind::Normal | HeadKind::Detached => {
                let head_oid = fixed.head_oid.as_deref().ok_or_else(|| {
                    AppError::invalid_input(
                        "FixedIndexSnapshot has Normal/Detached HEAD without a valid head_oid",
                    )
                })?;
                validate_oid_str(head_oid, "fixed.head_oid")?;
                Ok(ResolvedBaseScope {
                    base_ref_label: "HEAD".to_string(),
                    base_oid: head_oid.to_ascii_lowercase(),
                })
            }
        },
        AiCommitMode::Amend => {
            if fixed.head_kind == HeadKind::Unborn {
                let mut err = AppError::invalid_input(
                    "Cannot build amend commit context on an unborn HEAD with no existing commits",
                );
                err.details = Some(serde_json::json!({
                    "reason": "amend_unborn_head",
                    "commitMode": "amend",
                }));
                return Err(err);
            }

            let head_oid = fixed.head_oid.as_deref().ok_or_else(|| {
                AppError::invalid_input(
                    "FixedIndexSnapshot is missing head_oid required for Amend mode",
                )
            })?;
            validate_oid_str(head_oid, "fixed.head_oid")?;

            // 通过 `--no-replace-objects cat-file commit <head_oid>` 解析不可变提交对象头部的原始 `parent` 行，
            // 避免浅克隆边界下 `rev-list --parents -n 1` 丢失父提交而被误判为根提交。
            let cat_args = [
                OsString::from("cat-file"),
                OsString::from("commit"),
                OsString::from(head_oid),
            ];
            let cat_out = run_isolated_git(
                runner,
                isolation,
                &cat_args,
                false,
                cancel,
                AI_CONTEXT_GIT_TIMEOUT,
            )
            .await?;
            if cat_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "AI commit context cancelled while reading Amend HEAD commit object",
                    None,
                    None,
                ));
            }
            if !cat_out.success {
                return Err(AppError::stale_state(
                    format!(
                        "Fixed snapshot HEAD commit '{head_oid}' is no longer readable for Amend: {}",
                        cat_out.sanitized_stderr()
                    ),
                    None,
                    None,
                    None,
                ));
            }

            let parents = parse_commit_parent_oids(&cat_out.stdout)?;
            if let Some(first_parent) = parents.first() {
                // 使用 `--no-replace-objects` 严格校验首父提交及其根树在本地对象库中真实可读（浅克隆缺失父提交绝不退回空树）
                let type_args = [
                    OsString::from("cat-file"),
                    OsString::from("-t"),
                    OsString::from(first_parent),
                ];
                let type_out = run_isolated_git(
                    runner,
                    isolation,
                    &type_args,
                    false,
                    cancel,
                    AI_CONTEXT_GIT_TIMEOUT,
                )
                .await?;
                if type_out.cancelled {
                    return Err(AppError::cancelled(
                        None,
                        "AI commit context cancelled while verifying Amend parent commit",
                        None,
                        None,
                    ));
                }
                let parent_type_ok =
                    type_out.success && trim_ascii_bytes(&type_out.stdout) == b"commit";

                let parent_tree_ok = if parent_type_ok {
                    let tree_args = [
                        OsString::from("cat-file"),
                        OsString::from("-e"),
                        OsString::from(format!("{first_parent}^{{tree}}")),
                    ];
                    let tree_out = run_isolated_git(
                        runner,
                        isolation,
                        &tree_args,
                        false,
                        cancel,
                        AI_CONTEXT_GIT_TIMEOUT,
                    )
                    .await?;
                    if tree_out.cancelled {
                        return Err(AppError::cancelled(
                            None,
                            "AI commit context cancelled while verifying Amend parent tree",
                            None,
                            None,
                        ));
                    }
                    tree_out.success
                } else {
                    false
                };

                if !parent_type_ok || !parent_tree_ok {
                    let is_shallow = isolation.is_shallow_repo();
                    let mut err = AppError::invalid_input(format!(
                        "Cannot build amend commit context: parent commit '{first_parent}' of '{head_oid}' is missing or unreadable locally{}; refusing to fall back to empty tree",
                        if is_shallow {
                            " (shallow clone boundary)"
                        } else {
                            ""
                        }
                    ));
                    err.details = Some(serde_json::json!({
                        "reason": "missing_parent_commit",
                        "commitMode": "amend",
                        "headOid": head_oid,
                        "missingParentOid": first_parent,
                        "isShallow": is_shallow,
                    }));
                    return Err(err);
                }

                Ok(ResolvedBaseScope {
                    base_ref_label: "HEAD^1".to_string(),
                    base_oid: first_parent.clone(),
                })
            } else {
                // 原始提交对象头部确实没有任何 `parent` 行：真根提交，对比空树对象
                Ok(ResolvedBaseScope {
                    base_ref_label: "EMPTY_TREE".to_string(),
                    base_oid: empty_tree_oid.to_string(),
                })
            }
        }
    }
}

/// 过滤固定快照条目：排除 Intent-to-Add（`git add -N` / `CE_INTENT_TO_ADD`），同时精确保留真正暂存的空文件
pub(super) async fn filter_materializable_entries(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    fixed: &FixedIndexSnapshot,
    empty_blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<FixedIndexEntry>, AppError> {
    let status_by_path: HashMap<&str, &FileStatusEntry> = fixed
        .files
        .iter()
        .map(|f| (f.repo_path.as_str(), f))
        .collect();

    // 找出需要借助 HEAD 树消歧的空 blob 条目：
    // 1) 未出现在 `fixed.files` 中（区分“HEAD 既有未改空文件”与“`git add -N` 后删工作区文件”）；
    // 2) 出现在 `fixed.files` 中且暂存列为 `Unmodified`、工作区列非 `Added`
    //    （如 `ita_empty.txt` 与 `ita_deleted.txt` 共存时，工作区重命名检测产生 ` R`，覆盖了原本的 ` A`）
    let has_ambiguous_empty = fixed.entries.iter().any(|entry| {
        entry.stage == 0
            && entry.mode != 0o160000
            && entry.blob_oid.eq_ignore_ascii_case(empty_blob_oid)
            && match status_by_path.get(entry.repo_path.as_str()) {
                None => true,
                Some(file_status) => {
                    file_status.index_status == FileChangeStatus::Unmodified
                        && file_status.worktree_status != FileChangeStatus::Added
                }
            }
    });

    let head_tree_paths: HashSet<String> = match (
        has_ambiguous_empty && fixed.head_kind != HeadKind::Unborn,
        fixed.head_oid.as_deref(),
    ) {
        (true, Some(head_oid)) => {
            validate_oid_str(head_oid, "fixed.head_oid")?;
            read_tree_paths_readonly(runner, isolation, head_oid, cancel).await?
        }
        _ => HashSet::new(),
    };

    let mut kept = Vec::with_capacity(fixed.entries.len());
    for entry in &fixed.entries {
        if is_intent_to_add_entry(entry, empty_blob_oid, &status_by_path, &head_tree_paths) {
            continue;
        }
        kept.push(entry.clone());
    }
    Ok(kept)
}

/// 判断单条 `FixedIndexEntry` 是否为 Intent-to-Add（`git add -N`）占位条目
fn is_intent_to_add_entry(
    entry: &FixedIndexEntry,
    empty_blob_oid: &str,
    status_by_path: &HashMap<&str, &FileStatusEntry>,
    head_tree_paths: &HashSet<String>,
) -> bool {
    if entry.stage != 0
        || entry.mode == 0o160000
        || !entry.blob_oid.eq_ignore_ascii_case(empty_blob_oid)
    {
        return false;
    }
    match status_by_path.get(entry.repo_path.as_str()) {
        Some(file_status) => {
            // `git add -N` 在工作区存在文件时 porcelain 工作区列通常为 `Added`（` A` / `DA`）；
            // 若先 `git rm --cached` 再 `git add -N` 并删工作区文件，则暂存列为 `Deleted`（`D `），
            // 正常删除条目绝不应留在 index 中；
            // 若工作区重命名检测把 ` A` 覆盖为 ` R` 等（暂存列仍为 `Unmodified`），
            // 不在 HEAD 树中却处于 Unmodified 暂存列的空 blob 条目必然是 Intent-to-Add；
            // 真正暂存空文件暂存列为 `Added`/`Modified`/`Renamed`/`Copied`/`TypeChanged`。
            if file_status.worktree_status == FileChangeStatus::Added
                || file_status.index_status == FileChangeStatus::Deleted
            {
                true
            } else if file_status.index_status == FileChangeStatus::Unmodified {
                !head_tree_paths.contains(&entry.repo_path)
            } else {
                false
            }
        }
        None => !head_tree_paths.contains(&entry.repo_path),
    }
}
