use super::*;

/// 可选拉取当前仓库近期提交 subject（关闭或 Unborn 仓库时返回空数组且不报错，复用统一隔离环境）
pub(super) async fn fetch_recent_commit_titles(
    runner: &ProcessRunner,
    isolation: &AiGitIsolationEnv,
    fixed: &FixedIndexSnapshot,
    options: &AiContextOptions,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    if !options.include_recent_titles || options.recent_title_limit == 0 {
        return Ok(Vec::new());
    }
    if fixed.head_kind == HeadKind::Unborn {
        return Ok(Vec::new());
    }
    let Some(head_oid) = fixed.head_oid.as_deref() else {
        return Ok(Vec::new());
    };

    check_cancelled(
        cancel,
        "AI commit context cancelled before fetching recent commit titles",
    )?;

    let log_args = [
        OsString::from("log"),
        OsString::from("-n"),
        OsString::from(options.recent_title_limit.to_string()),
        OsString::from("--format=%s%x00"),
        OsString::from(head_oid),
    ];
    let log_out = run_isolated_git(
        runner,
        isolation,
        &log_args,
        false,
        cancel,
        AI_CONTEXT_GIT_TIMEOUT,
    )
    .await?;
    if log_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "AI commit context cancelled while reading recent commit titles",
            None,
            None,
        ));
    }
    if !log_out.success {
        return Err(log_out.to_git_error(
            "git log failed while reading recent commit titles for AI context",
            None,
        ));
    }

    let mut titles = Vec::new();
    for raw_record in log_out.stdout.split(|&b| b == 0) {
        let text = String::from_utf8_lossy(raw_record);
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            titles.push(trimmed.to_string());
        }
        if titles.len() >= options.recent_title_limit {
            break;
        }
    }
    Ok(titles)
}

/// 构造空暂存范围结构化 `InvalidInput` 错误（包含 `"reason": "empty_staged_scope"`）
pub(super) fn build_empty_staged_scope_error(
    commit_mode: AiCommitMode,
    base_ref_label: &str,
) -> AppError {
    let mut err = AppError::invalid_input(
        "No staged changes found in commit scope; stage changes before generating commit context",
    );
    err.details = Some(serde_json::json!({
        "reason": "empty_staged_scope",
        "commitMode": match commit_mode {
            AiCommitMode::Normal => "normal",
            AiCommitMode::Amend => "amend",
        },
        "baseRefLabel": base_ref_label,
    }));
    err
}

/// 统一校验 Git 只读命令是否成功或被取消（缺失对象时明确识别为 `StaleState`）
pub(super) fn ensure_git_success(output: &CommandOutput, context: &str) -> Result<(), AppError> {
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("{context}: operation cancelled"),
            None,
            None,
        ));
    }
    if output.success {
        return Ok(());
    }
    let stderr_lower = output.stderr_lossy().to_ascii_lowercase();
    if stderr_lower.contains("bad object")
        || stderr_lower.contains("unable to read sha1 file")
        || stderr_lower.contains("unable to read object")
        || stderr_lower.contains("invalid object")
    {
        return Err(AppError::stale_state(
            format!("{context}: {}", output.sanitized_stderr()),
            None,
            None,
            None,
        ));
    }
    Err(output.to_git_error(context, None))
}

pub(super) fn check_cancelled(
    cancel: Option<&CancellationToken>,
    message: &str,
) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(None, message, None, None));
    }
    Ok(())
}

pub(super) fn validate_oid_str(oid: &str, label: &str) -> Result<(), AppError> {
    let bytes = oid.as_bytes();
    if matches!(bytes.len(), 40 | 64) && bytes.iter().all(u8::is_ascii_hexdigit) {
        Ok(())
    } else {
        Err(AppError::invalid_input(format!(
            "Invalid Git OID for {label}: expected 40-char SHA-1 or 64-char SHA-256 hex"
        )))
    }
}

/// 判断仓库是否使用 `extensions.objectFormat = sha256` 对象格式
pub(super) fn is_sha256_repo(git_dir: &Path, common_dir: &Path) -> bool {
    config_uses_sha256_objects(common_dir)
        || (git_dir != common_dir && config_uses_sha256_objects(git_dir))
}

fn config_uses_sha256_objects(dir: &Path) -> bool {
    let Ok(bytes) = fs::read(dir.join("config")) else {
        return false;
    };
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close) = line.iter().position(|&b| b == b']') {
                in_extensions =
                    trim_ascii_bytes(&line[1..close]).eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq) = line.iter().position(|&b| b == b'=') {
            let key = trim_ascii_bytes(&line[..eq]);
            if key.eq_ignore_ascii_case(b"objectformat") {
                let raw_val = &line[eq + 1..];
                let val_part = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                if trim_ascii_bytes(val_part).eq_ignore_ascii_case(b"sha256") {
                    return true;
                }
            }
        }
    }
    false
}
