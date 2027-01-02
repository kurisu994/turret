//! Milestone 2 Wave 1A 仓库级撤销 IPC 请求参数前置校验
//!
//! 校验规则与前端 `src/lib/ipc/m2-undo.ts` 保持严格逐码点对称。

use super::{
    AppError, ExecuteUndoRequest, UndoPreviewRequest, UndoStateRequest, MAX_JS_SAFE_INT,
    MIN_EXPECTED_STATE_VERSION, UNDO_REVALIDATION_TOKEN_PREFIX,
};

/// 统一判断字符是否为 Unicode 空白或零宽不换行空格/BOM（U+FEFF），与前端 `/[\p{White_Space}\uFEFF]/u` 对齐
fn is_unicode_whitespace_or_bom(ch: char) -> bool {
    ch.is_whitespace() || ch == '\u{FEFF}'
}

/// 校验必填严格令牌（非空、无首尾 Unicode 空白/BOM、不含控制字符或 U+FEFF）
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

/// 校验撤销预览签发的重验令牌格式（`undo-reval-<64位小写或大写十六进制SHA-256>`）
fn validate_revalidation_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    validate_required_token(field_name, raw)?;
    let Some(hex_part) = raw.strip_prefix(UNDO_REVALIDATION_TOKEN_PREFIX) else {
        return Err(AppError::invalid_input(format!(
            "{field_name} 格式非法，必须以 '{UNDO_REVALIDATION_TOKEN_PREFIX}' 开头"
        )));
    };
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 格式非法，必须为 '{UNDO_REVALIDATION_TOKEN_PREFIX}<64位十六进制指纹>'"
        )));
    }
    Ok(())
}

/// 校验查询仓库撤销栈状态请求
pub fn validate_undo_state_request(req: &UndoStateRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    Ok(())
}

/// 校验撤销预览请求
pub fn validate_undo_preview_request(req: &UndoPreviewRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    if let Some(ref entry_id) = req.expected_entry_id {
        validate_required_token("expectedEntryId", entry_id)?;
    }
    Ok(())
}

/// 校验执行撤销请求
pub fn validate_execute_undo_request(req: &ExecuteUndoRequest) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_required_token("entryId", &req.entry_id)?;
    validate_revalidation_token("revalidationToken", &req.revalidation_token)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    if let Some(idx_ver) = req.expected_index_version {
        validate_expected_version("expectedIndexVersion", idx_ver)?;
    }
    Ok(())
}
