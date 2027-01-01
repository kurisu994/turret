use super::*;

// ============================================================================
// 8. 校验辅助与 Clone 进度解析辅助函数
// ============================================================================

/// 校验无符号整数不超过 JavaScript 安全整数上界 `MAX_JS_SAFE_INT`
fn validate_js_safe_u64(field_name: &str, value: u64) -> Result<(), AppError> {
    if value > MAX_JS_SAFE_INT {
        return Err(AppError::invalid_input(format!(
            "{field_name}（{value}）超出 JS 安全整数上界 {MAX_JS_SAFE_INT}"
        )));
    }
    Ok(())
}

/// 校验有符号整数绝对值不超过 JavaScript 安全整数上界 `MAX_JS_SAFE_INT`
fn validate_js_safe_i64(field_name: &str, value: i64) -> Result<(), AppError> {
    if value.unsigned_abs() > MAX_JS_SAFE_INT {
        return Err(AppError::invalid_input(format!(
            "{field_name}（{value}）超出 JS 安全整数范围 ±{MAX_JS_SAFE_INT}"
        )));
    }
    Ok(())
}

/// 校验正整数位于 `1..=MAX_JS_SAFE_INT` 安全区间内
fn validate_positive_js_safe_u64(field_name: &str, value: u64) -> Result<(), AppError> {
    if value == 0 || value > MAX_JS_SAFE_INT {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 1..={MAX_JS_SAFE_INT} 安全整数区间内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验乐观并发版本号位于 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT` 安全区间内
fn validate_expected_state_version(field_name: &str, value: u64) -> Result<(), AppError> {
    if !(MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT).contains(&value) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 {MIN_EXPECTED_STATE_VERSION}..={MAX_JS_SAFE_INT} 安全整数区间内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验可选百分比仅允许 `None` 或 `Some(0..=100)`
fn validate_optional_percent(field_name: &str, percent: Option<u8>) -> Result<(), AppError> {
    if let Some(value) = percent {
        if value > 100 {
            return Err(AppError::invalid_input(format!(
                "{field_name} 仅允许 None 或 0..=100（收到 {value}）"
            )));
        }
    }
    Ok(())
}

/// 校验可选非空且无控制字符的字符串字段
fn validate_optional_non_empty_token(field_name: &str, raw: Option<&str>) -> Result<(), AppError> {
    if let Some(value) = raw {
        validate_required_token(field_name, value)?;
    }
    Ok(())
}

/// 校验结构化错误中的消息与可选版本号安全边界
fn validate_stream_frame_error(error: &AppError) -> Result<(), AppError> {
    if error.message.trim().is_empty() {
        return Err(AppError::invalid_input("终态帧 error.message 不能为空"));
    }
    if let Some(v) = error.latest_state_version {
        validate_js_safe_u64("error.latestStateVersion", v)?;
    }
    if let Some(v) = error.latest_index_version {
        validate_js_safe_u64("error.latestIndexVersion", v)?;
    }
    Ok(())
}

/// 校验必填标识符字符串非空且不含任何控制字符
fn validate_required_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(())
}

/// 校验可选 Git 引用或远端名称：指定时必须非空、无空白或控制字符且不得以 `'-'` 开头（防止 Git CLI 选项注入）
fn validate_optional_git_arg_name(field_name: &str, raw: Option<&str>) -> Result<(), AppError> {
    let Some(value) = raw else {
        return Ok(());
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty when specified"
        )));
    }
    if value
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain whitespace or control characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not start with '-'"
        )));
    }
    Ok(())
}

/// 校验可选的完整提交 OID（仅允许 40 位 SHA-1 或 64 位 SHA-256 十六进制字符串，拒绝空白、控制字符与非法前缀）
pub fn validate_optional_commit_oid(field_name: &str, raw: Option<&str>) -> Result<(), AppError> {
    let Some(value) = raw else {
        return Ok(());
    };
    validate_optional_git_arg_name(field_name, Some(value))?;
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为 40 位或 64 位十六进制完整提交 OID（收到 '{value}'）"
        )));
    }
    Ok(())
}

/// 严格校验 Git 本地/来源分支短名（对齐 `git check-ref-format --branch` 词法规则）：
/// - 拒绝空值、空白、控制字符、以 `'-'` 开头（防选项注入）；
/// - 拒绝包含 `':'`（杜绝 `src:dst` refspec 写入语义）及 `refs/` 完整前缀（必须传纯分支短名）；
/// - 拒绝 Git 保留名 `HEAD` / `@` 及 `..`、`@{`、`//`、首尾 `/`、末尾 `.`、段首 `.`、`.lock` 结尾、`~ ^ ? * [ \` 等非法引用格式；
/// - `allow_leading_plus == false` 时额外拒绝 `'+'` 前缀（用于 Pull 来源分支名防强制 refspec 语法）。
pub fn validate_plain_branch_name(
    field_name: &str,
    raw: &str,
    allow_leading_plus: bool,
) -> Result<(), AppError> {
    validate_optional_git_arg_name(field_name, Some(raw))?;

    if raw.contains(':') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不允许包含 ':' refspec 映射语义（收到 '{raw}'）"
        )));
    }
    if !allow_leading_plus && raw.starts_with('+') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不允许以 '+' 强制更新前缀开头（收到 '{raw}'）"
        )));
    }
    if raw.starts_with("refs/") {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为单一分支短名，禁止传入完整 'refs/...' 引用路径（收到 '{raw}'）"
        )));
    }
    if raw == "HEAD" || raw == "@" {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不允许使用 Git 保留引用名 '{raw}'"
        )));
    }
    if raw.starts_with('/')
        || raw.ends_with('/')
        || raw.ends_with('.')
        || raw.contains("//")
        || raw.contains("..")
        || raw.contains("@{")
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含非法 Git 分支引用格式（收到 '{raw}'）"
        )));
    }
    if raw
        .chars()
        .any(|ch| matches!(ch, '~' | '^' | '?' | '*' | '[' | '\\' | '\x7f'))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含 Git 分支名禁止字符（收到 '{raw}'）"
        )));
    }
    for segment in raw.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.starts_with('.')
            || segment.ends_with(".lock")
        {
            return Err(AppError::invalid_input(format!(
                "{field_name} 包含非法 Git 分支路径段 '{segment}'（收到 '{raw}'）"
            )));
        }
    }
    Ok(())
}

/// 判定给定 Git 配置键名是否属于严格白名单（仅允许 `user.name`、`user.email`、`commit.gpgSign`）
pub fn is_allowed_repo_identity_git_key(key: &str) -> bool {
    ALLOWED_REPO_IDENTITY_GIT_KEYS.contains(&key)
}

/// 校验单仓身份更新请求的必填标识与字段补丁合法性（拒绝空值与 NUL/换行/控制字符）
pub fn validate_repo_identity_update_request(
    req: &RepoIdentityUpdateRequest,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_required_token("expectedConfigVersion", &req.expected_config_version)?;
    validate_required_token(
        "expectedCommonGitDirPath",
        &req.expected_common_git_dir_path,
    )?;

    for (field_name, patch) in [("userName", &req.user_name), ("userEmail", &req.user_email)] {
        if let StringFieldPatch::Set { value } = patch {
            if value.trim().is_empty() {
                return Err(AppError::invalid_input(format!(
                    "{field_name} patch set value must not be empty (use clear op to unset)"
                )));
            }
            if value.chars().any(char::is_control) {
                return Err(AppError::invalid_input(format!(
                    "{field_name} patch set value must not contain NUL, newline, or control characters"
                )));
            }
        }
    }

    Ok(())
}

/// 校验克隆请求参数（拒绝空路径/空远端/控制字符以及 `'-'` 开头选项注入）
pub fn validate_clone_request(req: &CloneRepoRequest) -> Result<(), AppError> {
    validate_required_token("remoteUrl", &req.remote_url)?;
    if req.remote_url.trim().starts_with('-') {
        return Err(AppError::invalid_input("remoteUrl must not start with '-'"));
    }
    validate_required_token("targetPath", &req.target_path)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_optional_git_arg_name("branch", req.branch.as_deref())?;
    Ok(())
}

/// 校验提交历史分页查询请求参数（含 `limit` 边界、可选 `refName` 与游标安全整数边界）
pub fn validate_history_request(req: &CommitHistoryRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("requestId", &req.request_id)?;
    if req.limit == 0 || req.limit > MAX_HISTORY_PAGE_LIMIT {
        return Err(AppError::invalid_input(format!(
            "历史分页 limit 必须位于 1..={MAX_HISTORY_PAGE_LIMIT}（收到 {}）",
            req.limit
        )));
    }
    validate_optional_git_arg_name("refName", req.ref_name.as_deref())?;
    if let Some(ref cursor) = req.cursor {
        validate_optional_git_arg_name("cursor.lastOid", Some(cursor.last_oid.as_str()))?;
        validate_js_safe_i64(
            "cursor.lastCommitterTimestampSec",
            cursor.last_committer_timestamp_sec,
        )?;
        validate_js_safe_u64("cursor.offset", cursor.offset)?;
    }
    Ok(())
}

/// 校验远程同步通用参数（`repoId`、`operationId` 与可选远端/分支名防选项注入）
pub fn validate_sync_request(
    repo_id: &str,
    operation_id: &str,
    remote_name: Option<&str>,
    branch_name: Option<&str>,
) -> Result<(), AppError> {
    validate_required_token("repoId", repo_id)?;
    validate_required_token("operationId", operation_id)?;
    validate_optional_git_arg_name("remoteName", remote_name)?;
    validate_optional_git_arg_name("branchName", branch_name)?;
    Ok(())
}

/// 校验 Fetch 请求参数（含 `expectedStateVersion` 安全边界）
pub fn validate_fetch_request(req: &FetchRequest) -> Result<(), AppError> {
    validate_sync_request(
        &req.repo_id,
        &req.operation_id,
        req.remote_name.as_deref(),
        None,
    )?;
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验 Pull 请求参数（含 `expectedStateVersion` 安全边界，并严格限制 `branchName` 为单一来源分支短名，拒绝 `:` 与 `+` 前缀）
pub fn validate_pull_request(req: &PullRequest) -> Result<(), AppError> {
    validate_sync_request(
        &req.repo_id,
        &req.operation_id,
        req.remote_name.as_deref(),
        req.branch_name.as_deref(),
    )?;
    if let Some(ref branch) = req.branch_name {
        validate_plain_branch_name("branchName", branch, false)?;
    }
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验 Push 请求参数（含 `expectedStateVersion` 安全边界、分支短名校验，并禁止前台 `publish=true` 使用 `NonInteractive` 模式）
pub fn validate_push_request(req: &PushRequest) -> Result<(), AppError> {
    validate_sync_request(
        &req.repo_id,
        &req.operation_id,
        req.remote_name.as_deref(),
        req.branch_name.as_deref(),
    )?;
    if let Some(ref branch) = req.branch_name {
        validate_plain_branch_name("branchName", branch, true)?;
    }
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    if req.publish && req.auth_mode == SyncAuthMode::NonInteractive {
        return Err(AppError::invalid_input(
            "发布分支（publish=true）必须使用前台交互认证模式，禁止传入 nonInteractive",
        ));
    }
    Ok(())
}

/// 校验检出目标引用请求参数（仅允许 `RefSelectionIntent::Checkout`，拒绝 `BrowseHistory`；
/// 检出标签 `refs/tags/...` 强制要求携带确认时最终解引用的 `expectedTargetOid`，保留普通分支检出兼容性，W4A-R1-P1-08）
pub fn validate_checkout_ref_request(req: &CheckoutRefRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_optional_git_arg_name("targetRef", Some(req.target_ref.as_str()))?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_state_version("expectedStateVersion", req.expected_state_version)?;
    if req.target_ref.starts_with("refs/tags/") && req.expected_target_oid.is_none() {
        return Err(AppError::invalid_input(
            "检出标签必须提供确认时最终解引用的 expectedTargetOid，以防标签改指后检出非预期提交",
        ));
    }
    if let Some(ref expected_oid) = req.expected_target_oid {
        crate::ipc_m12::validate_required_commit_oid("expectedTargetOid", expected_oid)?;
    }
    if req.intent != RefSelectionIntent::Checkout {
        return Err(AppError::invalid_input(
            "检出写命令 intent 仅允许 Checkout，禁止传入只读浏览意图 BrowseHistory",
        ));
    }
    Ok(())
}

/// 校验 Commit Diff 请求参数（含 Parent 绑定与数值安全上界）：
/// - 当 `basis == DiffBasis::Commit` 时要求非空合法 `commit_oid`；
/// - `parent_oid: None` 表示根提交相对空树有效，若为 `Some(s)` 则要求非空合法；
/// - 校验 `state_version` 与 `index_version` 不超过 `MAX_JS_SAFE_INT`。
pub fn validate_commit_diff_request(req: &DiffRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("repoPath", &req.repo_path)?;
    validate_optional_non_empty_token("requestId", req.request_id.as_deref())?;
    validate_js_safe_u64("stateVersion", req.state_version)?;
    validate_js_safe_u64("indexVersion", req.index_version)?;

    if req.basis == DiffBasis::Commit {
        let Some(commit_oid) = req.commit_oid.as_deref() else {
            return Err(AppError::invalid_input(
                "Commit 基准 Diff 请求必须提供非空 commitOid",
            ));
        };
        validate_optional_git_arg_name("commitOid", Some(commit_oid))?;
        validate_optional_git_arg_name("parentOid", req.parent_oid.as_deref())?;
    } else {
        validate_optional_git_arg_name("commitOid", req.commit_oid.as_deref())?;
        validate_optional_git_arg_name("parentOid", req.parent_oid.as_deref())?;
    }
    Ok(())
}

/// 校验单个 Clone 流式帧的字段完整性、JS 安全整数边界与进度/总量/百分比不变量
pub fn validate_clone_stream_frame(frame: &CloneStreamFrame) -> Result<(), AppError> {
    match frame {
        CloneStreamFrame::Progress {
            operation_id,
            seq,
            phase: _,
            percent,
            received,
            total,
            message: _,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_optional_percent("percent", *percent)?;

            if let Some(r) = *received {
                validate_js_safe_u64("received", r)?;
            }
            match *total {
                Some(0) => {
                    return Err(AppError::invalid_input(
                        "Clone 进度帧 total 若指定则必须大于 0",
                    ));
                }
                Some(t) => {
                    validate_js_safe_u64("total", t)?;
                    if let Some(r) = *received {
                        if r > t {
                            return Err(AppError::invalid_input(format!(
                                "Clone 进度帧 received（{r}）不得大于 total（{t}）"
                            )));
                        }
                    }
                }
                None => {
                    if percent.is_some() {
                        return Err(AppError::invalid_input(
                            "Clone 进度帧在 total 为空（未知总量）时 percent 必须为 None，禁止伪造百分比",
                        ));
                    }
                }
            }
            Ok(())
        }
        CloneStreamFrame::Completed {
            operation_id,
            seq,
            repo_id,
            worktree_path,
            canonical_git_dir_path,
            state_version,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_required_token("repoId", repo_id)?;
            validate_required_token("worktreePath", worktree_path)?;
            validate_required_token("canonicalGitDirPath", canonical_git_dir_path)?;
            validate_expected_state_version("stateVersion", *state_version)?;
            Ok(())
        }
        CloneStreamFrame::Failed {
            operation_id,
            seq,
            error,
            cleanup_status: _,
            retained_temp_path,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_stream_frame_error(error)?;
            validate_optional_non_empty_token("retainedTempPath", retained_temp_path.as_deref())?;
            Ok(())
        }
        CloneStreamFrame::Cancelled {
            operation_id,
            seq,
            cleanup_status: _,
            retained_temp_path,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_optional_non_empty_token("retainedTempPath", retained_temp_path.as_deref())?;
            Ok(())
        }
    }
}

/// 校验单个 Sync 流式帧的字段完整性、JS 安全整数边界与百分比范围
pub fn validate_sync_stream_frame(frame: &SyncStreamFrame) -> Result<(), AppError> {
    match frame {
        SyncStreamFrame::Progress {
            operation_id,
            seq,
            phase,
            percent,
            message: _,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_required_token("phase", phase)?;
            validate_optional_percent("percent", *percent)?;
            Ok(())
        }
        SyncStreamFrame::AuthWaiting {
            operation_id,
            seq,
            prompt_hint,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_optional_non_empty_token("promptHint", prompt_hint.as_deref())?;
            Ok(())
        }
        SyncStreamFrame::Completed {
            operation_id,
            seq,
            state_version,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_expected_state_version("stateVersion", *state_version)?;
            Ok(())
        }
        SyncStreamFrame::Failed {
            operation_id,
            seq,
            error,
        } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            validate_stream_frame_error(error)?;
            Ok(())
        }
        SyncStreamFrame::Cancelled { operation_id, seq } => {
            validate_required_token("operationId", operation_id)?;
            validate_positive_js_safe_u64("seq", *seq)?;
            Ok(())
        }
    }
}
