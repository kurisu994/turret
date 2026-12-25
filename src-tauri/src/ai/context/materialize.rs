use super::*;

/// 纯只读列出指定提交树中的所有路径（无碰撞编码）
pub(super) async fn read_tree_paths_readonly(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    commit_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<HashSet<String>, AppError> {
    let args = [
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from("--name-only"),
        OsString::from(commit_oid),
    ];
    let out = run_isolated_git(
        runner,
        isolation,
        &args,
        false,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &out,
        "git ls-tree -r -z --name-only failed while checking intent-to-add entries",
    )?;
    let mut paths = HashSet::new();
    for raw_path in out.stdout.split(|&b| b == 0) {
        if !raw_path.is_empty() {
            paths.insert(encode_repo_path_bytes(raw_path));
        }
    }
    Ok(paths)
}

/// 在排他隔离环境内将预期条目物化到临时 `GIT_INDEX_FILE`，随后通过只读 `git ls-files --stage -z` 严格校验物化结果完全一致
pub(super) async fn materialize_and_verify_temp_index(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    entries: &[FixedIndexEntry],
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    check_cancelled(
        cancel,
        "AI commit context cancelled before temp index setup",
    )?;

    if entries.is_empty() {
        let empty_args = [OsString::from("read-tree"), OsString::from("--empty")];
        let out = run_isolated_git(
            runner,
            isolation,
            &empty_args,
            true,
            cancel,
            AI_CONTEXT_GIT_TIMEOUT,
        )
        .await?;
        ensure_git_success(
            &out,
            "git read-tree --empty failed while initializing empty temp index",
        )?;
    } else {
        // 使用 `git update-index -z --index-info` 的 `<mode> <oid> <stage>\t<raw_path>\0` 原始字节格式
        let mut payload = Vec::with_capacity(entries.len().saturating_mul(96));
        let mut seen_paths: HashSet<&str> = HashSet::with_capacity(entries.len());
        for entry in entries {
            if entry.stage != 0 {
                return Err(AppError::repo_conflict(
                    format!(
                        "Refusing to materialize unmerged stage {} entry '{}' into temporary AI index",
                        entry.stage, entry.repo_path
                    ),
                    None,
                    None,
                    None,
                ));
            }
            validate_oid_str(&entry.blob_oid, "FixedIndexEntry.blob_oid")?;
            if !seen_paths.insert(entry.repo_path.as_str()) {
                return Err(AppError::invalid_input(format!(
                    "Duplicate stage 0 path '{}' in FixedIndexSnapshot",
                    entry.repo_path
                )));
            }
            let raw_path = decode_repo_path_bytes(&entry.repo_path)?;
            if raw_path.is_empty() || raw_path.contains(&0) {
                return Err(AppError::invalid_input(format!(
                    "Invalid repository path in FixedIndexSnapshot: '{}'",
                    entry.repo_path
                )));
            }
            payload.extend_from_slice(
                format!(
                    "{:06o} {} 0\t",
                    entry.mode,
                    entry.blob_oid.to_ascii_lowercase()
                )
                .as_bytes(),
            );
            payload.extend_from_slice(&raw_path);
            payload.push(0);
        }

        let input_path = isolation.temp_root().join("index-info.bin");
        let input_path_for_write = input_path.clone();
        let input_file = tokio::task::spawn_blocking(move || -> Result<fs::File, AppError> {
            fs::write(&input_path_for_write, &payload).map_err(|err| {
                AppError::io_error(format!(
                    "Failed to write temporary index-info payload {}: {err}",
                    input_path_for_write.display()
                ))
            })?;
            fs::File::open(&input_path_for_write).map_err(|err| {
                AppError::io_error(format!(
                    "Failed to open temporary index-info payload {}: {err}",
                    input_path_for_write.display()
                ))
            })
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining temporary index payload setup: {err}"
            ))
        })??;

        let update_args = [
            OsString::from("update-index"),
            OsString::from("-z"),
            OsString::from("--index-info"),
        ];
        let out_res = run_isolated_git_with_stdin_file(
            runner,
            isolation,
            &update_args,
            true,
            input_file,
            cancel,
            AI_CONTEXT_GIT_TIMEOUT,
        )
        .await;
        // 仅在受监督子进程确认彻底退出并回收后才删除临时载荷文件
        let _ = fs::remove_file(&input_path);
        let out = out_res?;
        ensure_git_success(
            &out,
            "git update-index -z --index-info failed while materializing temporary index",
        )?;
    }

    // 物化完成后使用同一套隔离环境运行只读 `git ls-files --stage -z`，校验临时索引与固定快照零偏差
    let ls_args = [
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
    ];
    let ls_out = run_isolated_git(
        runner,
        isolation,
        &ls_args,
        true,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    ensure_git_success(
        &ls_out,
        "git ls-files --stage -z failed while verifying temporary index",
    )?;
    let actual_entries = parse_ls_files_stage_z(&ls_out.stdout)?;
    verify_materialized_index_entries(entries, &actual_entries)
}

/// 解析只读 `git ls-files --stage -z` 输出为不可变条目集合（用于临时索引物化后完整性校验）
fn parse_ls_files_stage_z(stdout: &[u8]) -> Result<Vec<FixedIndexEntry>, AppError> {
    let mut entries = Vec::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-files --stage -z record: missing tab separator",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_bytes = &record[..tab_pos];
        let raw_path = &record[tab_pos + 1..];
        if raw_path.is_empty() {
            return Err(AppError::git_error(
                "Malformed git ls-files --stage -z record: empty path",
                None,
                None,
                None,
                None,
                None,
            ));
        }
        let meta_str = std::str::from_utf8(meta_bytes).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 metadata in git ls-files --stage -z output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let mut parts = meta_str.split_ascii_whitespace();
        let (Some(mode_str), Some(oid_str), Some(stage_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AppError::git_error(
                format!("Malformed git ls-files --stage -z metadata: '{meta_str}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
            AppError::git_error(
                format!("Invalid octal mode in git ls-files output: '{mode_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        validate_oid_str(oid_str, "git ls-files blob_oid")?;
        let stage = stage_str.parse::<u8>().map_err(|_| {
            AppError::git_error(
                format!("Invalid stage number in git ls-files output: '{stage_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        if stage > 3 {
            return Err(AppError::git_error(
                format!("Out-of-range stage number in git ls-files output: {stage}"),
                None,
                None,
                None,
                None,
                None,
            ));
        }
        entries.push(FixedIndexEntry {
            repo_path: encode_repo_path_bytes(raw_path),
            stage,
            mode,
            blob_oid: oid_str.to_ascii_lowercase(),
        });
    }
    Ok(entries)
}

/// 严格比对物化后的临时索引条目与预期快照条目（无多出、缺失、篡改或非零 stage 条目）
pub(super) fn verify_materialized_index_entries(
    expected: &[FixedIndexEntry],
    actual: &[FixedIndexEntry],
) -> Result<(), AppError> {
    if actual.iter().any(|entry| entry.stage != 0) {
        return Err(AppError::repo_conflict(
            "Temporary AI index unexpectedly contains unmerged (non-zero stage) entries after materialization",
            None,
            None,
            None,
        ));
    }

    let mut expected_norm: Vec<(String, u8, u32, String)> = expected
        .iter()
        .map(|e| {
            (
                e.repo_path.clone(),
                e.stage,
                e.mode,
                e.blob_oid.to_ascii_lowercase(),
            )
        })
        .collect();
    expected_norm.sort();

    let mut actual_norm: Vec<(String, u8, u32, String)> = actual
        .iter()
        .map(|e| {
            (
                e.repo_path.clone(),
                e.stage,
                e.mode,
                e.blob_oid.to_ascii_lowercase(),
            )
        })
        .collect();
    actual_norm.sort();

    if actual_norm != expected_norm {
        let expected_set: BTreeSet<&(String, u8, u32, String)> = expected_norm.iter().collect();
        let actual_set: BTreeSet<&(String, u8, u32, String)> = actual_norm.iter().collect();
        let missing_count = expected_set.difference(&actual_set).count();
        let unexpected_count = actual_set.difference(&expected_set).count();
        let mut err = AppError::internal_error(format!(
            "Materialized temporary AI index verification failed: expected {} entry(s), got {} (missing={missing_count}, unexpected={unexpected_count})",
            expected_norm.len(),
            actual_norm.len()
        ));
        err.details = Some(serde_json::json!({
            "reason": "temp_index_verification_mismatch",
            "expectedCount": expected_norm.len(),
            "actualCount": actual_norm.len(),
            "missingCount": missing_count,
            "unexpectedCount": unexpected_count,
        }));
        return Err(err);
    }

    Ok(())
}
