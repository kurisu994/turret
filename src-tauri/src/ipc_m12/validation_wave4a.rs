//! M1.2（Wave 4A：12D.1 / 12D.2 / 12E.1）Remotes 与 Tags IPC 请求前置参数校验
//!
//! 校验规则与前端 `src/lib/ipc/m12-remotes.ts` / `src/lib/ipc/m12-tags.ts` 保持严格逐码点对称。

use super::validation_wave3a::{
    push_url_contains_embedded_credentials, validate_required_commit_oid,
    validate_required_push_url,
};
use super::{
    AppError, PrepareTagDeleteRemoteRequest, RemoteAddRequest, RemoteDeleteRequest,
    RemoteListRequest, RemotePruneRequest, RemoteRenameRequest, RemoteSetUrlRequest,
    TagCreateRequest, TagDeleteLocalRequest, TagDeleteRemoteRequest, TagKind, TagListRequest,
    TagPushMode, TagPushRequest, MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION,
};
use std::collections::HashSet;

/// 附注标签说明最大字节上限（64 KiB，防异常超大文本撑爆内存或对象构造）
const MAX_TAG_MESSAGE_BYTES: usize = 65_536;

/// 远端名与标签名最大字节上限
const MAX_REF_SHORT_NAME_BYTES: usize = 512;

/// 统一判定 Unicode 空白或零宽不换行空格/BOM（U+FEFF），与前端 `/[\p{White_Space}\uFEFF]/u` 逐码点等价
fn is_unicode_whitespace_or_bom(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{FEFF}'
}

/// 校验必填标识令牌非空、无首尾 Unicode 空白/BOM 且不含控制字符或 U+FEFF
fn validate_required_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim_matches(is_unicode_whitespace_or_bom);
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw != trimmed {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含前导或尾随空白字符或 BOM"
        )));
    }
    if raw.chars().any(|ch| ch.is_control() || ch == '\u{FEFF}') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含控制字符、NUL 字节或零宽 BOM"
        )));
    }
    Ok(())
}

/// 校验乐观并发版本号位于 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT` 区间
fn validate_expected_version(field_name: &str, value: u64) -> Result<(), AppError> {
    if !(MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT).contains(&value) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 {MIN_EXPECTED_STATE_VERSION}..={MAX_JS_SAFE_INT} 范围内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验必填 64 位非全零十六进制 SHA-256 指纹或条目标识（与前端 `validateSha256HexField` 逐码点对称）
pub fn validate_sha256_hex_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} 为必填 64 位十六进制指纹，不能为空"
        )));
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_unicode_whitespace_or_bom(ch))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含空白、控制字符或零宽 BOM"
        )));
    }
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为 64 位十六进制 SHA-256 指纹（收到 '{raw}'）"
        )));
    }
    if raw.bytes().all(|b| b == b'0') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得为全零无效指纹"
        )));
    }
    Ok(())
}

/// 校验远端别名词法安全（非空、无空白/控制字符/BOM、禁止 `-` 开头、禁止路径/URL/非法引用字符）
pub fn validate_remote_name(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim_matches(is_unicode_whitespace_or_bom).is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw.len() > MAX_REF_SHORT_NAME_BYTES {
        return Err(AppError::invalid_input(format!(
            "{field_name} 长度超出上限（最大 {MAX_REF_SHORT_NAME_BYTES} 字节）"
        )));
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_unicode_whitespace_or_bom(ch))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含空白、控制字符或零宽 BOM"
        )));
    }
    if raw.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得以 '-' 开头（防止 Git 参数注入）"
        )));
    }
    if raw == "."
        || raw == ".."
        || raw == "@"
        || raw == "HEAD"
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.starts_with("refs/")
        || raw.ends_with('/')
        || raw.ends_with('.')
        || raw.contains("://")
        || raw.contains("//")
        || raw.contains("..")
        || raw.contains("@{")
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含非法的远端名称格式（收到 '{raw}'）"
        )));
    }
    if raw
        .chars()
        .any(|ch| matches!(ch, ':' | '~' | '^' | '?' | '*' | '[' | '\\' | '\x7f'))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含 Git 远端名禁止字符（收到 '{raw}'）"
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
                "{field_name} 包含非法路径段 '{segment}'（收到 '{raw}'）"
            )));
        }
    }
    Ok(())
}

/// 校验新写入的远端 URL（非空、无首尾空白/BOM、无控制字符/换行、不以 `-` 开头，且禁止嵌入明文凭据或 HTTP(S) 用户信息）
pub fn validate_remote_url(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim_matches(is_unicode_whitespace_or_bom);
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw != trimmed {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含前导或尾随空白字符或 BOM"
        )));
    }
    if raw.chars().any(|ch| ch.is_control() || ch == '\u{FEFF}') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含换行符、NUL、控制字符或零宽 BOM"
        )));
    }
    if raw.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得以 '-' 开头（防止 Git 参数注入）"
        )));
    }
    if push_url_contains_embedded_credentials(raw) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得在远端地址中嵌入明文凭据、HTTP(S) 用户信息或敏感查询参数，请改用系统凭据管理器或 SSH 密钥认证"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "remote_url_embedded_credentials_not_allowed",
            "field": field_name,
        })));
    }
    Ok(())
}

/// 校验用于乐观并发比对的可选预期远端 URL（允许比对已被脱敏的历史展示地址，仍严禁空串、首尾空白/BOM 与控制字符）
fn validate_expected_remote_url_snapshot(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim_matches(is_unicode_whitespace_or_bom);
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} 指定时不能为空"
        )));
    }
    if raw != trimmed {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含前导或尾随空白字符或 BOM"
        )));
    }
    if raw.chars().any(|ch| ch.is_control() || ch == '\u{FEFF}') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含换行符、NUL、控制字符或零宽 BOM"
        )));
    }
    Ok(())
}

/// 校验 Git 标签短名词法安全（严格对齐 `git check-ref-format refs/tags/<name>` 基础约束，禁止 `refs/` 前缀、`-`/`+` 开头与非法字符）
pub fn validate_tag_name(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim_matches(is_unicode_whitespace_or_bom).is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw.len() > MAX_REF_SHORT_NAME_BYTES {
        return Err(AppError::invalid_input(format!(
            "{field_name} 长度超出上限（最大 {MAX_REF_SHORT_NAME_BYTES} 字节）"
        )));
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_unicode_whitespace_or_bom(ch))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含空白、控制字符或零宽 BOM"
        )));
    }
    if raw.starts_with('-') || raw.starts_with('+') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得以 '-' 或 '+' 开头"
        )));
    }
    if raw.starts_with("refs/") {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为标签短名，禁止传入完整 'refs/...' 引用路径（收到 '{raw}'）"
        )));
    }
    if raw == "HEAD" || raw == "@" {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得使用 Git 保留引用名 '{raw}'"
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
            "{field_name} 包含非法的 Git 标签命名格式（收到 '{raw}'）"
        )));
    }
    if raw
        .chars()
        .any(|ch| matches!(ch, ':' | '~' | '^' | '?' | '*' | '[' | '\\' | '\x7f'))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 包含 Git 标签名禁止字符（收到 '{raw}'）"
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
                "{field_name} 包含非法标签路径段 '{segment}'（收到 '{raw}'）"
            )));
        }
    }
    Ok(())
}

/// 校验创建标签的目标引用参数（如 `HEAD`、提交 OID、`refs/heads/main`，拒绝 `-` 开头、空白/控制字符及范围表达式）
fn validate_tag_target_ref(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim_matches(is_unicode_whitespace_or_bom).is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || is_unicode_whitespace_or_bom(ch))
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含空白、控制字符或零宽 BOM"
        )));
    }
    if raw.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得以 '-' 开头（防止 Git 参数注入）"
        )));
    }
    if raw.contains("..") || raw.contains(':') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须指向单个对象或引用，禁止传入范围表达式或 refspec（收到 '{raw}'）"
        )));
    }
    Ok(())
}

/// 校验可选签名密钥标识（非空、无首尾空白/BOM、无控制字符/换行/NUL、不以 `-` 开头）
fn validate_signing_key(field_name: &str, raw: &str) -> Result<(), AppError> {
    validate_required_token(field_name, raw)?;
    if raw.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得以 '-' 开头（防止 Git 参数注入）"
        )));
    }
    Ok(())
}

/// 校验附注标签说明文本（允许换行 `\n`/`\r` 与制表符 `\t` 及 `#` 等特殊字符，禁止空文本、NUL 与其他控制字符）
fn validate_annotated_tag_message(raw: &str) -> Result<(), AppError> {
    if raw.trim_matches(is_unicode_whitespace_or_bom).is_empty() {
        return Err(AppError::invalid_input("附注标签说明（message）不能为空"));
    }
    if raw.len() > MAX_TAG_MESSAGE_BYTES {
        return Err(AppError::invalid_input(format!(
            "附注标签说明（message）长度超出上限（最大 {MAX_TAG_MESSAGE_BYTES} 字节）"
        )));
    }
    if raw
        .chars()
        .any(|ch| ch == '\0' || (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')))
    {
        return Err(AppError::invalid_input(
            "附注标签说明（message）不得包含 NUL 或非法控制字符",
        ));
    }
    Ok(())
}

// ============================================================================
// Remotes 请求校验入口
// ============================================================================

/// 校验远端列表只读查询请求
pub fn validate_remote_list_request(req: &RemoteListRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    Ok(())
}

/// 校验新增远端请求
pub fn validate_remote_add_request(req: &RemoteAddRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("name", &req.name)?;
    validate_remote_url("fetchUrl", &req.fetch_url)?;
    if let Some(ref push_url) = req.push_url {
        validate_remote_url("pushUrl", push_url)?;
    }
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验编辑远端 URL / 恢复 Push 继承请求
pub fn validate_remote_set_url_request(req: &RemoteSetUrlRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("name", &req.name)?;
    validate_sha256_hex_token(
        "expectedConfigFingerprint",
        &req.expected_config_fingerprint,
    )?;
    if req.fetch_url.is_none() && req.push_url.is_none() && !req.reset_push_url_to_inherited {
        return Err(AppError::invalid_input(
            "编辑远端地址至少需要指定 fetchUrl、pushUrl 或 resetPushUrlToInherited 之一",
        ));
    }
    if req.push_url.is_some() && req.reset_push_url_to_inherited {
        return Err(AppError::invalid_input(
            "pushUrl 与 resetPushUrlToInherited 不能同时指定，请二选一",
        ));
    }
    if req.target_fetch_url_entry_id.is_some() && req.fetch_url.is_none() {
        return Err(AppError::invalid_input(
            "指定 targetFetchUrlEntryId 时必须同时提供 fetchUrl",
        ));
    }
    if req.target_push_url_entry_id.is_some() && req.push_url.is_none() {
        return Err(AppError::invalid_input(
            "指定 targetPushUrlEntryId 时必须同时提供 pushUrl",
        ));
    }
    if let Some(ref entry_id) = req.target_fetch_url_entry_id {
        validate_sha256_hex_token("targetFetchUrlEntryId", entry_id)?;
    }
    if let Some(ref entry_id) = req.target_push_url_entry_id {
        validate_sha256_hex_token("targetPushUrlEntryId", entry_id)?;
    }
    if let Some(ref fetch_url) = req.fetch_url {
        validate_remote_url("fetchUrl", fetch_url)?;
    }
    if let Some(ref push_url) = req.push_url {
        validate_remote_url("pushUrl", push_url)?;
    }
    if let Some(ref expected_fetch) = req.expected_fetch_url {
        validate_expected_remote_url_snapshot("expectedFetchUrl", expected_fetch)?;
    }
    if let Some(ref expected_push) = req.expected_push_url {
        validate_expected_remote_url_snapshot("expectedPushUrl", expected_push)?;
    }
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验重命名远端请求
pub fn validate_remote_rename_request(req: &RemoteRenameRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("oldName", &req.old_name)?;
    validate_remote_name("newName", &req.new_name)?;
    if req.old_name == req.new_name {
        return Err(AppError::invalid_input(
            "新远端名称与旧远端名称相同，无需重命名",
        ));
    }
    validate_sha256_hex_token(
        "expectedConfigFingerprint",
        &req.expected_config_fingerprint,
    )?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验删除本地远端配置请求
pub fn validate_remote_delete_request(req: &RemoteDeleteRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("name", &req.name)?;
    validate_sha256_hex_token(
        "expectedConfigFingerprint",
        &req.expected_config_fingerprint,
    )?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验远端 Prune 请求
pub fn validate_remote_prune_request(req: &RemotePruneRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("name", &req.name)?;
    validate_sha256_hex_token(
        "expectedConfigFingerprint",
        &req.expected_config_fingerprint,
    )?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

// ============================================================================
// Tags 请求校验入口
// ============================================================================

/// 校验标签列表只读查询请求
pub fn validate_tag_list_request(req: &TagListRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    Ok(())
}

/// 校验创建本地标签请求
pub fn validate_tag_create_request(req: &TagCreateRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_tag_name("name", &req.name)?;
    validate_tag_target_ref("targetRef", &req.target_ref)?;
    validate_required_commit_oid("expectedTargetOid", &req.expected_target_oid)?;
    match req.kind {
        TagKind::Lightweight => {
            if req.message.is_some() {
                return Err(AppError::invalid_input(
                    "轻量标签（Lightweight）不支持附注说明 message，请改用附注标签（Annotated）",
                ));
            }
            if req.sign {
                return Err(AppError::invalid_input(
                    "轻量标签（Lightweight）不支持签名，请改用附注标签（Annotated）并启用签名",
                ));
            }
            if req.signing_key.is_some() {
                return Err(AppError::invalid_input(
                    "轻量标签（Lightweight）不支持指定 signingKey",
                ));
            }
        }
        TagKind::Annotated => {
            let Some(ref msg) = req.message else {
                return Err(AppError::invalid_input(
                    "附注标签（Annotated）必须提供非空的附注说明（message）",
                ));
            };
            validate_annotated_tag_message(msg)?;
            if !req.sign && req.signing_key.is_some() {
                return Err(AppError::invalid_input(
                    "未启用签名（sign=false）时禁止指定 signingKey",
                ));
            }
            if let Some(ref key) = req.signing_key {
                validate_signing_key("signingKey", key)?;
            }
        }
    }
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验删除本地标签请求
pub fn validate_tag_delete_local_request(req: &TagDeleteLocalRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_tag_name("name", &req.name)?;
    validate_required_commit_oid("expectedObjectOid", &req.expected_object_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验推送标签到远端请求
pub fn validate_tag_push_request(req: &TagPushRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("remoteName", &req.remote_name)?;
    validate_required_push_url("expectedPushUrl", &req.expected_push_url)?;
    if req.expected_tags.is_empty() {
        return Err(AppError::invalid_input(
            "expectedTags 不能为空，推送标签必须绑定已确认的标签对象 OID 快照集合",
        ));
    }
    let mut seen_names: HashSet<&str> = HashSet::with_capacity(req.expected_tags.len());
    for (idx, item) in req.expected_tags.iter().enumerate() {
        validate_tag_name(&format!("expectedTags[{idx}].tagName"), &item.tag_name)?;
        validate_required_commit_oid(&format!("expectedTags[{idx}].objectOid"), &item.object_oid)?;
        if !seen_names.insert(item.tag_name.as_str()) {
            return Err(AppError::invalid_input(format!(
                "expectedTags 包含重复标签名 '{}'",
                item.tag_name
            )));
        }
    }
    match &req.mode {
        TagPushMode::Single { tag_name } => {
            validate_tag_name("mode.tagName", tag_name)?;
            if req.expected_tags.len() != 1 || req.expected_tags[0].tag_name != *tag_name {
                return Err(AppError::invalid_input(format!(
                    "单推模式（mode.kind='single'）要求 expectedTags 恰好包含目标标签 '{tag_name}'"
                )));
            }
        }
        TagPushMode::All => {}
    }
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验准备删除远端标签只读查询请求（12E.1 / W4A-R2-P1-05）
pub fn validate_prepare_tag_delete_remote_request(
    req: &PrepareTagDeleteRemoteRequest,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("remoteName", &req.remote_name)?;
    validate_tag_name("tagName", &req.tag_name)?;
    validate_required_token("operationId", &req.operation_id)?;
    Ok(())
}

/// 校验删除远端标签请求
pub fn validate_tag_delete_remote_request(req: &TagDeleteRemoteRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_remote_name("remoteName", &req.remote_name)?;
    validate_required_push_url("expectedPushUrl", &req.expected_push_url)?;
    validate_tag_name("tagName", &req.tag_name)?;
    validate_required_commit_oid("expectedRemoteObjectOid", &req.expected_remote_object_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}
