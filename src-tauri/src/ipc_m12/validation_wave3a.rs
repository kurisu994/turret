//! M1.2（Wave 3A）Stash、History（Revert / Reset）与独立安全 Force-Push 的前置参数校验
//!
//! 校验规则与前端 `src/lib/ipc/m12-stash.ts` / `m12-history.ts` 保持严格对称。

use super::validation::validate_and_decode_repo_path_arg_for_target;
use super::{
    AppError, ForcePushWithLeaseRequest, ResetCommitRequest, RevertAbortRequest,
    RevertCommitRequest, RevertContinueRequest, StashApplyRequest, StashDetailRequest,
    StashDropRequest, StashListRequest, StashPopRequest, StashSaveRequest, MAX_JS_SAFE_INT,
    MIN_EXPECTED_STATE_VERSION,
};
use crate::ipc_m11::validate_plain_branch_name;
use crate::platform::{self, PlatformTarget};

/// Stash 自定义备注最大允许字节数（防止异常超大文本塞入 reflog）
const MAX_STASH_MESSAGE_BYTES: usize = 4_096;

/// 统一判断字符是否为 Unicode 空白或零宽不换行空格/BOM（U+FEFF），与前端 `/[\p{White_Space}\uFEFF]/u` 严格逐码点等价（W3A-R2-P1-11）
fn is_unicode_whitespace_or_bom(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{FEFF}'
}

/// 校验必填标识字符串非空、无首尾 Unicode 空白/BOM 且不含任何控制字符或 U+FEFF（与前端 `validateStrictTokenField` 严格逐码点对称）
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

/// 校验写前乐观并发版本号位于 `1..=MAX_JS_SAFE_INT` 合法区间
fn validate_expected_version(field_name: &str, value: u64) -> Result<(), AppError> {
    if !(MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT).contains(&value) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 {MIN_EXPECTED_STATE_VERSION}..={MAX_JS_SAFE_INT} 范围内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 校验必填的 40 位 SHA-1 或 64 位 SHA-256 完整十六进制提交 OID（拒绝空串、空白、控制字符、短 SHA、非十六进制字符及全零空 OID）
pub fn validate_required_commit_oid(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} 为必填完整提交 OID，不能为空"
        )));
    }
    if raw
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\u{FEFF}')
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含空白或控制字符"
        )));
    }
    if !matches!(raw.len(), 40 | 64) || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为 40 位或 64 位十六进制完整提交 OID（收到 '{raw}'）"
        )));
    }
    if raw.bytes().all(|b| b == b'0') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得为全零空 OID（空引用标识不可作为已确认提交身份）"
        )));
    }
    Ok(())
}

/// 校验必填远端别名（非空、无空白/控制字符/BOM、不以 `'-'` 开头，且拒绝 `.`、`..`、URL 与文件系统路径语义）
fn validate_required_remote_name(field_name: &str, raw: &str) -> Result<(), AppError> {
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
            "{field_name} 不得以 '-' 开头"
        )));
    }
    if raw == "."
        || raw == ".."
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with('/')
        || raw.starts_with('\\')
        || raw.contains("://")
        || raw.contains('\\')
    {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为已配置的远端别名，禁止传入本地路径或 URL（收到 '{raw}'）"
        )));
    }
    Ok(())
}

/// 将 URL 编码字符串中的 ASCII `%XX` 百分号序列轻量解码（用于识别 `access%5Ftoken` 或 `%3A` 等编码绕过）
fn percent_decode_ascii_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                let decoded = ((h << 4) | l) as u8;
                out.push(decoded);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 判定 URL 查询参数/片段键名是否属于敏感认证参数（与 `ipc::sanitize::keys::is_sensitive_key_name` 同源，
/// 并补充 URL 查询串常见认证键如 `auth`/`sig`/`signature`/`pwd`/`pass`/`pat`/`jwt`/`sas`/`access_key`，与前端严格对称，W3A-R6-P1-03）
fn is_sensitive_url_query_key(raw_key: &str) -> bool {
    let decoded = percent_decode_ascii_lossy(raw_key.trim());
    let trimmed = decoded.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    if crate::ipc::is_sensitive_key_name(trimmed.as_bytes()) {
        return true;
    }
    let lowered = trimmed.to_ascii_lowercase();
    const URL_EXACT_AUTH_KEYS: &[&str] = &[
        "auth",
        "authn",
        "authz",
        "sig",
        "signature",
        "pwd",
        "pass",
        "pat",
        "jwt",
        "bearer",
        "access_key",
        "accesskey",
        "access-key",
        "sas",
        "oauth",
        "x-amz-signature",
        "x-amz-credential",
        "x-amz-security-token",
        "x-goog-signature",
        "x-goog-credential",
    ];
    if URL_EXACT_AUTH_KEYS.contains(&lowered.as_str()) {
        return true;
    }
    const URL_AUTH_SUFFIXES: &[&str] = &[
        "sig",
        "signature",
        "auth",
        "authn",
        "authz",
        "pwd",
        "pass",
        "pat",
        "jwt",
    ];
    for &suffix in URL_AUTH_SUFFIXES {
        if let Some(prefix) = lowered.strip_suffix(suffix) {
            if !prefix.is_empty() && (prefix.ends_with('_') || prefix.ends_with('-')) {
                return true;
            }
        }
    }
    false
}

/// 检查 URL 查询字符串（`?...`）或片段（`#...`）中是否包含敏感认证参数键值对（W3A-R6-P1-03）
fn url_query_or_fragment_contains_sensitive_params(raw: &str) -> bool {
    let Some(start) = raw.find(['?', '#']) else {
        return false;
    };
    let tail = &raw[start + 1..];
    for part in tail.split(['&', ';', '?', '#']) {
        if let Some((key, _val)) = part.split_once('=') {
            if is_sensitive_url_query_key(key) {
                return true;
            }
        }
    }
    false
}

/// 判定是否为显式本地文件系统路径（不按 SCP `[user@]host:path` 规则解析）
fn is_explicit_local_fs_path(raw: &str) -> bool {
    if raw.starts_with('/')
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with("\\\\")
        || raw.starts_with(".\\")
        || raw.starts_with("..\\")
    {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

/// 判定推送地址是否在 URL authority、SCP userinfo 或查询字符串/片段中嵌入了敏感认证/用户信息（W3A-R6-P1-03）：
/// - 对 `http://`、`https://`、`ftp://`、`ftps://`（含 `helper::https://...` 前缀形式，大小写无关）：
///   authority 边界严格与 `ipc/sanitize/url.rs` 对齐（仅在 `/`、`?`、`#` 处终止，绝不在 `\` 处提前截断），
///   完整拦截 `DOMAIN\user:pass@`、`DOMAIN\user@`、`user:pass@`、`token@`、`user@` 等所有形式；
/// - 对其他非 `file` 网络 `scheme://`（如 `ssh://`、`git+ssh://`）：当 userinfo（含 `%3A` 百分号编码）包含 `:` 嵌入密码时拒绝，
///   保留 `ssh://git@host/repo.git` 正常无密码 SSH 路径；
/// - 对无 `://` 的 SCP 风格地址：当 `@` 之前的 userinfo 包含 `:`（如 `alice:secret@host:repo.git` 或 `DOMAIN\alice:secret@host:repo.git`）时拒绝，
///   保留无密码 SCP 地址（`git@github.com:org/repo.git`）与本地路径；
/// - 对所有含查询字符串或片段的地址：凡包含已被脱敏规则或 URL 认证规则认定为敏感的键（如 `access_token`、`token`、`api_key`、`password`、`auth`、`sig` 等）一律拒绝。
pub fn push_url_contains_embedded_credentials(raw: &str) -> bool {
    if let Some((scheme, after_scheme)) = raw.split_once("://") {
        let effective_scheme = scheme.rsplit_once("::").map_or(scheme, |(_, inner)| inner);
        let scheme_lower = effective_scheme.to_ascii_lowercase();

        // 与 `ipc/sanitize/url.rs` 对齐：不在 `\` 处截断 authority，防止 `https://DOMAIN\user:pass@host` 绕过
        if scheme_lower != "file" {
            let authority_end = after_scheme
                .find(['/', '?', '#'])
                .unwrap_or(after_scheme.len());
            let authority = &after_scheme[..authority_end];
            if let Some(at_pos) = authority.rfind('@') {
                let userinfo = &authority[..at_pos];
                if matches!(scheme_lower.as_str(), "http" | "https" | "ftp" | "ftps") {
                    return true;
                }
                if userinfo.contains(':') || percent_decode_ascii_lossy(userinfo).contains(':') {
                    return true;
                }
            }
        }

        if url_query_or_fragment_contains_sensitive_params(after_scheme) {
            return true;
        }
        return false;
    }

    if is_explicit_local_fs_path(raw) {
        return false;
    }

    // 无 `://` 的 SCP 风格 `[user[:pass]@]host:path[?query]`
    let before_delim_end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
    let before_delim = &raw[..before_delim_end];
    if let Some(at_pos) = before_delim.rfind('@') {
        let after_at = &before_delim[at_pos + 1..];
        let userinfo = &before_delim[..at_pos];
        if after_at.contains(':')
            && (userinfo.contains(':') || percent_decode_ascii_lossy(userinfo).contains(':'))
        {
            return true;
        }
    }

    url_query_or_fragment_contains_sensitive_params(raw)
}

/// 面向错误消息与结构化详情的推送地址脱敏（同步遮蔽 URL authority 凭据、SCP 密码与所有敏感查询参数值，W3A-R6-P1-03）
pub(crate) fn redact_push_url_for_error(raw: &str) -> String {
    let mut base = raw.to_string();
    // 1. 脱敏查询字符串与片段中的敏感参数值（覆盖 `auth`/`sig` 等 URL 专用认证键）
    if let Some(q_pos) = base.find(['?', '#']) {
        let prefix = &base[..q_pos];
        let suffix = &base[q_pos..];
        let mut rebuilt = String::with_capacity(base.len() + 16);
        rebuilt.push_str(prefix);
        let mut seg_start = 0usize;
        let bytes = suffix.as_bytes();
        while seg_start < bytes.len() {
            if matches!(bytes[seg_start], b'?' | b'#' | b'&' | b';') {
                rebuilt.push(bytes[seg_start] as char);
                seg_start += 1;
                continue;
            }
            let mut seg_end = seg_start;
            while seg_end < bytes.len() && !matches!(bytes[seg_end], b'?' | b'#' | b'&' | b';') {
                seg_end += 1;
            }
            let part = &suffix[seg_start..seg_end];
            if let Some((k, _v)) = part.split_once('=') {
                if is_sensitive_url_query_key(k) {
                    rebuilt.push_str(k);
                    rebuilt.push_str("=[REDACTED]");
                } else {
                    rebuilt.push_str(part);
                }
            } else {
                rebuilt.push_str(part);
            }
            seg_start = seg_end;
        }
        base = rebuilt;
    }
    // 2. 脱敏无 `://` SCP 风格嵌入密码（如 `alice:secret@host:org/repo.git`）
    if !base.contains("://") && !is_explicit_local_fs_path(&base) {
        let before_delim_end = base.find(['/', '?', '#']).unwrap_or(base.len());
        let before_delim = &base[..before_delim_end];
        if let Some(at_pos) = before_delim.rfind('@') {
            let userinfo = &before_delim[..at_pos];
            let after_at = &before_delim[at_pos + 1..];
            if after_at.contains(':')
                && (userinfo.contains(':') || percent_decode_ascii_lossy(userinfo).contains(':'))
            {
                base = format!("***:***@{}", &base[at_pos + 1..]);
            }
        }
    }
    crate::ipc::sanitize_diagnostic(&base)
}

/// 校验必填的已确认远端推送地址（非空、无首尾 Unicode 空白/BOM、不含控制字符或零宽 BOM，
/// 且禁止在 URL 中嵌入明文凭据/HTTP 用户信息，与前端严格对称，W3A-R6-P1-03）
pub fn validate_required_push_url(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim_matches(is_unicode_whitespace_or_bom);
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} 为必填已确认推送地址，不能为空"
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
    if push_url_contains_embedded_credentials(raw) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得在推送地址中嵌入明文凭据或 HTTP(S) 用户信息，请移除地址中的认证信息并改用系统凭据管理器或 SSH 密钥认证"
        ))
        .with_sanitized_details(serde_json::json!({
            "reason": "push_url_embedded_credentials_not_allowed",
        })));
    }
    Ok(())
}

/// 严格校验并规范化 Force-Push 的目标远端分支完整引用（仅允许合法 `refs/heads/<branch>`，拒绝非 `refs/heads/`、通配符、`:` 与 `+`）
pub fn validate_canonical_remote_head_ref(field_name: &str, raw: &str) -> Result<String, AppError> {
    if raw.trim_matches(is_unicode_whitespace_or_bom).is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不能为空，必须为 refs/heads/<branch> 格式"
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
    let Some(short_branch) = raw.strip_prefix("refs/heads/") else {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为完整远端分支引用 'refs/heads/<branch>'（收到 '{raw}'）"
        )));
    };
    validate_plain_branch_name(field_name, short_branch, false)?;
    Ok(format!("refs/heads/{short_branch}"))
}

/// 校验 Stash 列表查询请求
pub fn validate_stash_list_request(req: &StashListRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    Ok(())
}

/// 按指定平台校验 Stash 详情与 Diff 预览请求（严格要求 40/64 位非全零 `expectedStashOid` 并核验可选 `previewPath` 词法安全）
pub(crate) fn validate_stash_detail_request_for_target(
    req: &StashDetailRequest,
    target: PlatformTarget,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_commit_oid("expectedStashOid", &req.expected_stash_oid)?;
    if let Some(ref preview_path) = req.preview_path {
        let _ = validate_and_decode_repo_path_arg_for_target("previewPath", preview_path, target)?;
    } else if req.preview_source.is_some() {
        return Err(AppError::invalid_input(
            "指定 previewSource 时必须同时提供 previewPath",
        ));
    }
    Ok(())
}

/// 校验 Stash 详情与 Diff 预览请求
pub fn validate_stash_detail_request(req: &StashDetailRequest) -> Result<(), AppError> {
    validate_stash_detail_request_for_target(req, platform::current_platform())
}

/// 校验创建 Stash 请求（可选 `message` 拒绝 NUL、换行及其他控制字符与超长文本）
pub fn validate_stash_save_request(req: &StashSaveRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    if let Some(ref msg) = req.message {
        if msg.len() > MAX_STASH_MESSAGE_BYTES {
            return Err(AppError::invalid_input(format!(
                "message 长度超出上限（最大 {MAX_STASH_MESSAGE_BYTES} 字节）"
            )));
        }
        if msg.chars().any(char::is_control) {
            return Err(AppError::invalid_input(
                "message 不得包含换行符、NUL 或其他控制字符",
            ));
        }
    }
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验应用 Stash 请求
pub fn validate_stash_apply_request(req: &StashApplyRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_commit_oid("expectedStashOid", &req.expected_stash_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验弹出 Stash 请求
pub fn validate_stash_pop_request(req: &StashPopRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_commit_oid("expectedStashOid", &req.expected_stash_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验删除 Stash 请求
pub fn validate_stash_drop_request(req: &StashDropRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_commit_oid("expectedStashOid", &req.expected_stash_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验历史提交 Revert 请求（强校验 `targetCommitOid`、`expectedHeadOid` 与可选 `mainline >= 1`）
pub fn validate_revert_commit_request(req: &RevertCommitRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_commit_oid("targetCommitOid", &req.target_commit_oid)?;
    validate_required_commit_oid("expectedHeadOid", &req.expected_head_oid)?;
    if let Some(mainline) = req.mainline {
        if mainline == 0 {
            return Err(AppError::invalid_input(
                "mainline 为 1-based 父提交序号，必须大于等于 1",
            ));
        }
    }
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}

/// 校验继续进行中 Revert 请求
pub fn validate_revert_continue_request(req: &RevertContinueRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    if let Some(idx_ver) = req.expected_index_version {
        validate_expected_version("expectedIndexVersion", idx_ver)?;
    }
    Ok(())
}

/// 校验中止进行中 Revert 请求
pub fn validate_revert_abort_request(req: &RevertAbortRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    if let Some(idx_ver) = req.expected_index_version {
        validate_expected_version("expectedIndexVersion", idx_ver)?;
    }
    Ok(())
}

/// 校验历史提交 Reset 请求（强校验 `targetCommitOid`、`expectedHeadOid` 与双版本号）
pub fn validate_reset_commit_request(req: &ResetCommitRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_commit_oid("targetCommitOid", &req.target_commit_oid)?;
    validate_required_commit_oid("expectedHeadOid", &req.expected_head_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验独立安全 Force-Push（显式 lease）请求：
/// 严格要求必填合法已配置远端别名、`expectedPushUrl`、`localBranch`、非全零 `expectedLocalOid`、
/// `refs/heads/<branch>` 目标、非全零 `expectedRemoteOid` 与无首尾空白 `operationId`
pub fn validate_force_push_with_lease_request(
    req: &ForcePushWithLeaseRequest,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_remote_name("remoteName", &req.remote_name)?;
    validate_required_push_url("expectedPushUrl", &req.expected_push_url)?;
    validate_plain_branch_name("localBranch", &req.local_branch, true)?;
    validate_required_commit_oid("expectedLocalOid", &req.expected_local_oid)?;
    let _ = validate_canonical_remote_head_ref("remoteRef", &req.remote_ref)?;
    validate_required_commit_oid("expectedRemoteOid", &req.expected_remote_oid)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    Ok(())
}
