use super::*;

/// 基于仓库句柄与不可变 `FixedIndexSnapshot` 纯只读构建 AI Commit 上下文（绝不占写锁、绝不改真实 `.git/index`）
pub async fn build_ai_commit_context(
    handle: &RepoHandle,
    fixed: &FixedIndexSnapshot,
    options: AiContextOptions,
    cancel: Option<&CancellationToken>,
) -> Result<AiCommitContext, AppError> {
    check_cancelled(cancel, "AI commit context build cancelled before start")?;

    if fixed.repo_id != handle.repo_id() {
        let (cur_state, cur_index) = handle.current_versions();
        return Err(AppError::stale_state(
            format!(
                "FixedIndexSnapshot repo_id '{}' does not match RepoHandle '{}'",
                fixed.repo_id,
                handle.repo_id()
            ),
            None,
            Some(cur_state),
            Some(cur_index),
        ));
    }

    // 通过纯只读入口校验仓库身份并获取 `EnvFixState`（绝不占用仓库写锁）
    let env_state = handle
        .run_readonly_task(cancel, |ctx| async move { Ok(ctx.env_state) })
        .await?;
    let extra_envs = handle.git_env_overrides();

    build_ai_commit_context_with_env_and_overrides(fixed, options, &env_state, &extra_envs, cancel)
        .await
}

/// 使用显式 `EnvFixState` 基于不可变 `FixedIndexSnapshot` 纯只读构建 AI Commit 上下文
pub async fn build_ai_commit_context_with_env(
    fixed: &FixedIndexSnapshot,
    options: AiContextOptions,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<AiCommitContext, AppError> {
    build_ai_commit_context_with_env_and_overrides(fixed, options, env_state, &[], cancel).await
}

/// 使用显式 `EnvFixState` 与受控 Git 隔离环境变量覆盖纯只读构建 AI Commit 上下文
async fn build_ai_commit_context_with_env_and_overrides(
    fixed: &FixedIndexSnapshot,
    options: AiContextOptions,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<AiCommitContext, AppError> {
    check_cancelled(cancel, "AI commit context build cancelled before start")?;

    // 1. 优先拦截未合并冲突快照（任意 stage != 0 或冲突条目一律拒绝生成普通提交上下文）
    ensure_no_unmerged_conflicts(fixed)?;

    // 2. 校验仓库物理身份、解析规范化 `GIT_DIR` / `GIT_COMMON_DIR` 并创建全链路排他隔离环境
    let worktree_raw = PathBuf::from(&fixed.worktree_path);
    let expected_git_raw = PathBuf::from(&fixed.git_dir_path);
    let snapshot_id_owned = fixed.snapshot_id.clone();
    let (isolation, is_sha256) = tokio::task::spawn_blocking(move || {
        let paths = state::resolve_git_paths(&worktree_raw)?;
        let _canon_wt = fs::canonicalize(&paths.worktree_root).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize worktree root {}: {err}",
                paths.worktree_root.display()
            ))
        })?;
        let canon_git = fs::canonicalize(&paths.git_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize git_dir {}: {err}",
                paths.git_dir.display()
            ))
        })?;
        let canon_common = fs::canonicalize(&paths.common_dir).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize common_dir {}: {err}",
                paths.common_dir.display()
            ))
        })?;
        let expected_canon_git = fs::canonicalize(&expected_git_raw).unwrap_or(expected_git_raw);
        if canon_git != expected_canon_git {
            return Err(AppError::stale_state(
                format!("Repository identity drifted from fixed snapshot '{snapshot_id_owned}'"),
                None,
                None,
                None,
            ));
        }
        let sha256 = is_sha256_repo(&canon_git, &canon_common);
        let isolation = AiGitIsolationEnv::create_blocking(canon_git, canon_common, sha256)?;
        Ok::<_, AppError>((isolation, sha256))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining AI context repository identity verification: {err}"
        ))
    })??;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());
    let empty_tree_oid = if is_sha256 {
        EMPTY_TREE_OID_SHA256
    } else {
        EMPTY_TREE_OID
    };
    let empty_blob_oid = if is_sha256 {
        EMPTY_BLOB_OID_SHA256
    } else {
        EMPTY_BLOB_OID
    };

    // 3. 严格对齐提交模式与不可变 HEAD 提交对象解析对比基线（浅克隆缺失父提交绝不退回空树）
    let base_scope = resolve_commit_base_scope(
        &runner,
        &isolation,
        fixed,
        options.commit_mode,
        empty_tree_oid,
        cancel,
    )
    .await?;

    check_cancelled(cancel, "AI commit context build cancelled before indexing")?;

    // 4. 识别并排除 Intent-to-Add（`git add -N`）条目，同时精确保留真正暂存的空文件
    let materializable_entries =
        filter_materializable_entries(&runner, &isolation, fixed, empty_blob_oid, cancel).await?;

    // 5. 在隔离环境下物化临时索引，并立即通过只读 `git ls-files --stage -z` 校验物化条目与预期完全一致
    materialize_and_verify_temp_index(&runner, &isolation, &materializable_entries, cancel).await?;

    // 6. 在隔离临时索引上运行 `--name-status -z` 获取精确变更类型与重命名/复制映射
    let name_status_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("--name-status"),
        OsString::from("-z"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let name_status_out = run_isolated_git(
        &runner,
        &isolation,
        &name_status_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &name_status_out,
        "git diff --cached --name-status failed while building AI context",
    )?;
    let raw_statuses = parse_name_status_z(&name_status_out.stdout)?;

    // 空暂存范围立即返回结构化 `InvalidInput`，绝不暗中暂存
    if raw_statuses.is_empty() {
        return Err(build_empty_staged_scope_error(
            options.commit_mode,
            &base_scope.base_ref_label,
        ));
    }

    // 7. 运行 `--numstat -z` 获取增删行数与二进制标识
    let numstat_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("--numstat"),
        OsString::from("-z"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let numstat_out = run_isolated_git(
        &runner,
        &isolation,
        &numstat_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &numstat_out,
        "git diff --cached --numstat failed while building AI context",
    )?;
    let numstat_map = parse_numstat_z(&numstat_out.stdout)?;
    let mut files = merge_file_summaries(&raw_statuses, &numstat_map);

    // 8. 运行 `--stat` 获取人类可读统计摘要
    let stat_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("--stat=120"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let stat_out = run_isolated_git(
        &runner,
        &isolation,
        &stat_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &stat_out,
        "git diff --cached --stat failed while building AI context",
    )?;
    let stat_summary = String::from_utf8_lossy(&stat_out.stdout)
        .trim_end_matches(['\r', '\n'])
        .to_string();

    // 9. 运行 `-U3` 获取纯临时索引范围的文本差异（不传 `--binary`，二进制仅保留简短提示）
    let diff_args = [
        OsString::from("diff"),
        OsString::from("--cached"),
        OsString::from("-M"),
        OsString::from("-C"),
        OsString::from("-U3"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--no-color"),
        OsString::from(&base_scope.base_oid),
        OsString::from("--"),
    ];
    let diff_out = run_isolated_git(
        &runner,
        &isolation,
        &diff_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &diff_out,
        "git diff --cached -U3 failed while building AI context",
    )?;

    // 10. 可选只读拉取近期提交标题（Unborn 或关闭时返回空列表且不报错，复用同一隔离环境）
    let recent_commit_titles =
        fetch_recent_commit_titles(&runner, &isolation, fixed, &options, cancel).await?;

    // 所有受监督子进程均已确认退出并回收，显式提前释放排他临时目录
    drop(isolation);

    check_cancelled(
        cancel,
        "AI commit context build cancelled before formatting",
    )?;

    // 11. 解析文本 Diff 为按文件与 Hunk 分层的结构，同步补全二进制标记并按均衡预算裁剪组装提示文本
    let diff_raw_text = String::from_utf8_lossy(&diff_out.stdout);
    let parsed_sections = parse_unified_diff_sections(&diff_raw_text, &mut files);

    let budgeted = build_budgeted_prompt(
        &options,
        &base_scope,
        &files,
        &recent_commit_titles,
        &stat_summary,
        &parsed_sections,
    );

    Ok(AiCommitContext {
        commit_mode: options.commit_mode,
        base_ref_label: base_scope.base_ref_label,
        base_oid: Some(base_scope.base_oid),
        snapshot_id: fixed.snapshot_id.clone(),
        index_version: fixed.index_version,
        files,
        recent_commit_titles,
        stat_summary,
        diff_body: budgeted.diff_body,
        total_chars: budgeted.total_chars,
        truncated: budgeted.truncated,
        prompt_text: budgeted.prompt_text,
    })
}
