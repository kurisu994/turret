//! Tags 只读读取引擎（12D.2，对应 c06 / c09）：
//! - 严格仅扫描 `refs/tags/*`，与同名分支 `refs/heads/*` 彻底隔离；
//! - 区分轻量标签（`Lightweight`）与附注标签（`Annotated`），完整递归解引用多层嵌套附注标签至最终对象（commit/tree/blob），保留外层 `objectOid`（W4A-R1-P1-14）；
//! - 验签直接使用冻结的 `rec.object_oid` 执行 `git verify-tag --raw -- <object_oid>`，彻底绑定验签对象与展示对象（W4A-R1-P1-12）；
//! - 逐行解析 GPG `[GNUPG:]` 互斥状态码，在 `GOODSIG` 之前独立处理 `BADSIG`、`NO_PUBKEY`/`ERRSIG` 及过期/吊销状态 `EXPSIG`/`EXPKEYSIG`/`REVKEYSIG` -> `SignedUntrusted`（W4A-R1-P1-13）。

use super::{
    is_valid_oid_bytes, make_stale_state_error, run_readonly_git_c_locale, trim_ascii_bytes,
    validate_handle_repo_id, verify_active_repo_session, verify_live_handle_paths_and_binding,
    GitRepoBinding, MAX_SCAN_CONSISTENCY_RETRIES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::git::cli_writer::{
    git_version_supports_reliable_no_lazy_fetch, parse_git_version_major_minor,
};
use crate::ipc::{
    sanitize_diagnostic, validate_tag_list_request, AppError, TagEntry, TagKind, TagListRequest,
    TagListResponse, TagSignatureStatus,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::time::Duration;

/// 测试专用确定性钩子：允许模拟 Git 2.40–2.44 或版本未知场景以验证 `W4A-R5-P1-03` 部分克隆离线保护
#[cfg(test)]
#[derive(Default)]
pub(crate) struct TagListTestHooks {
    pub simulated_git_version: Option<Option<(u32, u32)>>,
}

#[cfg(not(test))]
#[derive(Default)]
struct TagListTestHooks {}

/// 单条标签签名只读核验超时上限（5 秒，防止异常 GPG/SSH 环境长时间阻塞列表）
const TAG_VERIFY_TIMEOUT: Duration = Duration::from_secs(5);

/// 无法无损表示为 UTF-8 的本地标签在列表项中的明确不可写身份前缀与后缀（W4A-R5-P1-02）：
/// 包含 Git `check-ref-format` 与双端 `validate_tag_name` / `validateTagNameField` 永久禁止的 `[` 与 `:` 字符，
/// 永不与任何合法 UTF-8 标签（含真实 `U+FFFD` 标签）碰撞，且无法直接构造合法写请求。
pub(crate) const NON_UTF8_TAG_DISPLAY_PREFIX: &str = "[non-utf8:";
pub(crate) const NON_UTF8_TAG_DISPLAY_SUFFIX: &str = "]";

/// 将无法无损表示为 UTF-8 的原始标签短名字节编码为严格单射且明确不可写的列表身份 `(name, full_name)`（W4A-R5-P1-02）：
/// - 对 `\` 转义为 `\\`，对非法 UTF-8 字节、结构分隔符（`:`、`[`、`]`）及控制字符逐字节编码为 `\xHH`，确保任意两个不同字节串无碰撞；
/// - 输出 `[non-utf8:<escaped>]` 与 `refs/tags/[non-utf8:<escaped>]`，被双端标签名校验器直接拒绝，防止与同 OID 的真实 `U+FFFD` 标签混淆。
pub(crate) fn format_unwritable_non_utf8_tag_identity(raw_short_name: &[u8]) -> (String, String) {
    use std::fmt::Write as _;

    let mut escaped = String::with_capacity(raw_short_name.len().saturating_add(8));
    for chunk in raw_short_name.utf8_chunks() {
        for ch in chunk.valid().chars() {
            match ch {
                '\\' => escaped.push_str("\\\\"),
                ':' | '[' | ']' => {
                    let mut buf = [0u8; 4];
                    for byte in ch.encode_utf8(&mut buf).as_bytes() {
                        let _ = write!(escaped, "\\x{byte:02x}");
                    }
                }
                c if c.is_control() => {
                    let mut buf = [0u8; 4];
                    for byte in c.encode_utf8(&mut buf).as_bytes() {
                        let _ = write!(escaped, "\\x{byte:02x}");
                    }
                }
                c => escaped.push(c),
            }
        }
        for &byte in chunk.invalid() {
            let _ = write!(escaped, "\\x{byte:02x}");
        }
    }
    let short_name =
        format!("{NON_UTF8_TAG_DISPLAY_PREFIX}{escaped}{NON_UTF8_TAG_DISPLAY_SUFFIX}");
    let full_name = format!("refs/tags/{short_name}");
    (short_name, full_name)
}

/// 判断标签名是否为 `repo_list_tags` 为非 UTF-8 原始字节标签生成的不可写只读占位身份（W4A-R5-P1-02）
pub(crate) fn is_unwritable_non_utf8_tag_identity(name: &str) -> bool {
    name.starts_with(NON_UTF8_TAG_DISPLAY_PREFIX)
        && name.ends_with(NON_UTF8_TAG_DISPLAY_SUFFIX)
        && name.len() > NON_UTF8_TAG_DISPLAY_PREFIX.len() + NON_UTF8_TAG_DISPLAY_SUFFIX.len()
}

/// `git for-each-ref` 标签列表格式模板（每条记录严格 11 个 `\0` 终止字段 + 末尾换行）
const TAG_FOR_EACH_REF_FORMAT: &str = "%(refname)%00%(objecttype)%00%(objectname)%00%(*objecttype)%00%(*objectname)%00%(taggername)%00%(taggeremail:trim)%00%(taggerdate:unix)%00%(contents:subject)%00%(contents)%00%(contents:signature)%00";

/// 从 `git for-each-ref` 原始输出解析出的单条原始标签记录（严格分离原始字节身份与展示文本，W4A-R5-P1-02）
#[derive(Debug, Clone)]
struct RawTagRecord {
    /// 未经 `from_utf8_lossy` 转换的完整引用名原始字节（用于无损精确比对，绝不混淆非 UTF-8 名与真实 `U+FFFD` 名）
    raw_full_name: Vec<u8>,
    full_name: String,
    short_name: String,
    object_type: String,
    object_oid: String,
    peeled_type: String,
    peeled_oid: String,
    tagger_name: String,
    tagger_email: String,
    tagger_date_unix: String,
    subject: String,
    contents: String,
    signature: String,
}

/// 逐字节无损解析 11 字段 NUL 终止记录（完全兼容含多行换行、特殊符号与签名块的附注标签）
fn parse_raw_tag_records(stdout: &[u8]) -> Result<Vec<RawTagRecord>, AppError> {
    const FIELD_COUNT: usize = 11;
    let mut records = Vec::new();
    let mut cursor = 0usize;

    while cursor < stdout.len() {
        while cursor < stdout.len() && matches!(stdout[cursor], b'\n' | b'\r') {
            cursor += 1;
        }
        if cursor >= stdout.len() {
            break;
        }

        let mut fields: [&[u8]; FIELD_COUNT] = [&[]; FIELD_COUNT];
        for slot in &mut fields {
            let Some(rel_nul) = stdout[cursor..].iter().position(|&b| b == 0) else {
                return Err(AppError::git_error(
                    "解析 git for-each-ref 标签记录失败：字段数量不足或缺少 NUL 分隔符",
                    None,
                    None,
                    None,
                    None,
                    None,
                ));
            };
            *slot = &stdout[cursor..cursor + rel_nul];
            cursor += rel_nul + 1;
        }

        if cursor < stdout.len() && stdout[cursor] == b'\r' {
            cursor += 1;
        }
        if cursor < stdout.len() && stdout[cursor] == b'\n' {
            cursor += 1;
        }

        let Some(raw_short_name) = fields[0].strip_prefix(b"refs/tags/") else {
            continue;
        };
        let raw_full_name = fields[0].to_vec();
        // W4A-R5-P1-02：合法 UTF-8 标签（含真实 U+FFFD 标签）保留原名无损可写；
        // 非 UTF-8 原始字节标签生成明确不可写且单射无碰撞的列表身份，绝不经 `from_utf8_lossy` 伪装成同 OID 的真实 U+FFFD 标签
        let (short_name, full_name) = match std::str::from_utf8(raw_short_name) {
            Ok(valid_short) => (valid_short.to_string(), format!("refs/tags/{valid_short}")),
            Err(_) => format_unwritable_non_utf8_tag_identity(raw_short_name),
        };
        let object_type = String::from_utf8_lossy(trim_ascii_bytes(fields[1])).to_ascii_lowercase();
        let object_oid = String::from_utf8_lossy(trim_ascii_bytes(fields[2])).to_ascii_lowercase();
        if !is_valid_oid_bytes(object_oid.as_bytes()) {
            continue;
        }
        let peeled_type = String::from_utf8_lossy(trim_ascii_bytes(fields[3])).to_ascii_lowercase();
        let peeled_oid = String::from_utf8_lossy(trim_ascii_bytes(fields[4])).to_ascii_lowercase();
        let tagger_name = String::from_utf8_lossy(fields[5]).into_owned();
        let tagger_email = String::from_utf8_lossy(fields[6]).into_owned();
        let tagger_date_unix = String::from_utf8_lossy(trim_ascii_bytes(fields[7])).into_owned();
        let subject = String::from_utf8_lossy(fields[8]).into_owned();
        let contents = String::from_utf8_lossy(fields[9]).into_owned();
        let signature = String::from_utf8_lossy(fields[10]).into_owned();

        records.push(RawTagRecord {
            raw_full_name,
            full_name,
            short_name,
            object_type,
            object_oid,
            peeled_type,
            peeled_oid,
            tagger_name,
            tagger_email,
            tagger_date_unix,
            subject,
            contents,
            signature,
        });
    }

    Ok(records)
}

/// 逐行解析 `git verify-tag --raw` 输出中的 `[GNUPG:] <KEYWORD>` 状态令牌集合（对齐 Git 2.40 `gpg-interface.c`，W4A-R1-P1-13）
fn parse_gnupg_status_keywords(raw: &str) -> HashSet<String> {
    let mut keywords = HashSet::new();
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        let Some(rest) = line.strip_prefix("[GNUPG:]") else {
            continue;
        };
        if let Some(keyword) = rest.split_ascii_whitespace().next() {
            if !keyword.is_empty() {
                keywords.insert(keyword.to_ascii_uppercase());
            }
        }
    }
    keywords
}

/// 将 `git verify-tag --raw` 输出归类为结构化签名核验状态（同时支持 GPG 与 SSH 签名，W4A-R1-P1-13）：
/// - 在 GPG `--raw` 路径下，`GOODSIG` / `EXPSIG` / `EXPKEYSIG` / `REVKEYSIG` / `BADSIG` / `ERRSIG` 彼此互斥；
/// - 优先逐行识别 `BADSIG` -> `SignedInvalid`，其次 `NO_PUBKEY` / 独立 `ERRSIG` -> `SignedUnknownKey`，
///   其次 `EXPSIG` / `EXPKEYSIG` / `REVKEYSIG` -> `SignedUntrusted`，最后再处理 `GOODSIG`（结合 `TRUST_*` 与进程退出状态）。
pub(crate) fn classify_verify_tag_output(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> (TagSignatureStatus, Option<String>) {
    let combined = match (stderr.trim().is_empty(), stdout.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stderr.trim().to_string(),
        (true, false) => stdout.trim().to_string(),
        (false, false) => format!("{}\n{}", stderr.trim(), stdout.trim()),
    };
    let clean_detail = {
        let s = sanitize_diagnostic(&combined);
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    };
    let lower = combined.to_ascii_lowercase();

    // 1. 优先逐行解析 GPG `--raw` 状态码行
    let gpg_keywords = parse_gnupg_status_keywords(&combined);
    if !gpg_keywords.is_empty() {
        if gpg_keywords.contains("BADSIG") {
            return (TagSignatureStatus::SignedInvalid, clean_detail);
        }
        let has_expired_or_revoked = gpg_keywords.contains("EXPSIG")
            || gpg_keywords.contains("EXPKEYSIG")
            || gpg_keywords.contains("REVKEYSIG");
        let has_good_sig = gpg_keywords.contains("GOODSIG");

        // `NO_PUBKEY` 或未伴随有效/过期/吊销签名的 `ERRSIG` 归为未知公钥
        if gpg_keywords.contains("NO_PUBKEY")
            || (gpg_keywords.contains("ERRSIG") && !has_good_sig && !has_expired_or_revoked)
        {
            return (TagSignatureStatus::SignedUnknownKey, clean_detail);
        }

        // Git 2.40 中 `EXPSIG`/`EXPKEYSIG`/`REVKEYSIG` 与 `GOODSIG` 互斥，必须在 `GOODSIG` 之前独立归为 `SignedUntrusted`
        if has_expired_or_revoked {
            return (TagSignatureStatus::SignedUntrusted, clean_detail);
        }

        if has_good_sig {
            let untrusted_trust = gpg_keywords.contains("TRUST_NEVER")
                || gpg_keywords.contains("TRUST_UNDEFINED")
                || gpg_keywords.contains("TRUST_MARGINAL");
            if success && !untrusted_trust {
                return (TagSignatureStatus::SignedValid, clean_detail);
            }
            return (TagSignatureStatus::SignedUntrusted, clean_detail);
        }

        return (TagSignatureStatus::SignedInvalid, clean_detail);
    }

    // 2. 识别 SSH 签名核验输出（`gpg.format=ssh`）
    if lower.contains("signature verification failed")
        || lower.contains("incorrect signature")
        || lower.contains("invalid signature")
        || lower.contains("bad signature")
    {
        return (TagSignatureStatus::SignedInvalid, clean_detail);
    }

    if lower.contains("no principal matched")
        || lower.contains("allowedsignersfile needs to be configured")
        || lower.contains("unable to open allowed keys file")
        || lower.contains("no public key")
        || lower.contains("public key not found")
    {
        return (TagSignatureStatus::SignedUnknownKey, clean_detail);
    }

    if success {
        return (TagSignatureStatus::SignedValid, clean_detail);
    }

    if lower.contains("good \"git\" signature") || lower.contains("good signature") {
        return (TagSignatureStatus::SignedUntrusted, clean_detail);
    }

    (TagSignatureStatus::SignedInvalid, clean_detail)
}

/// 纯只读非交互核验单条附注标签的 GPG/SSH 签名：
/// 直接使用已冻结的标签对象 OID（`object_oid`），确保验签结论与展示对象严格绑定，不受并发重打标签干扰（W4A-R1-P1-12）。
async fn verify_tag_signature_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tag_object_oid: &str,
    extra_global_args: &[OsString],
) -> Result<(TagSignatureStatus, Option<String>), AppError> {
    let args = [
        OsString::from("--no-replace-objects"),
        OsString::from("verify-tag"),
        OsString::from("--raw"),
        OsString::from("--"),
        OsString::from(tag_object_oid),
    ];
    let output = run_readonly_git_c_locale(
        runner,
        binding,
        extra_global_args,
        &args,
        None,
        TAG_VERIFY_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(None, "核验标签签名已取消", None, None));
    }
    if output.timed_out {
        return Ok((
            TagSignatureStatus::Unverified,
            Some("签名核验超时，已中止以防阻塞".to_string()),
        ));
    }
    Ok(classify_verify_tag_output(
        output.success,
        &output.stdout_lossy(),
        &output.stderr_lossy(),
    ))
}

/// 使用冻结的标签对象 OID 完整剥离多层嵌套附注标签，返回最终非 tag 目标 `(target_oid, target_type)`（W4A-R1-P1-14）
async fn peel_nested_tag_object_fully(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tag_object_oid: &str,
    extra_global_args: &[OsString],
) -> Result<Option<(String, String)>, AppError> {
    let peeled_spec = format!("{tag_object_oid}^{{}}");
    let rev_args = [
        OsString::from("--no-replace-objects"),
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("--quiet"),
        OsString::from(&peeled_spec),
    ];
    let rev_out = run_readonly_git_c_locale(
        runner,
        binding,
        extra_global_args,
        &rev_args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if rev_out.cancelled {
        return Err(AppError::cancelled(None, "解引用嵌套标签已取消", None, None));
    }
    if !rev_out.success {
        return Ok(None);
    }
    let final_oid = rev_out.stdout_lossy().trim().to_ascii_lowercase();
    if !is_valid_oid_bytes(final_oid.as_bytes()) {
        return Ok(None);
    }

    let type_args = [
        OsString::from("--no-replace-objects"),
        OsString::from("cat-file"),
        OsString::from("-t"),
        OsString::from("--"),
        OsString::from(&final_oid),
    ];
    let type_out = run_readonly_git_c_locale(
        runner,
        binding,
        extra_global_args,
        &type_args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if type_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "查询嵌套标签目标类型已取消",
            None,
            None,
        ));
    }
    if !type_out.success {
        return Ok(None);
    }
    let final_type = type_out.stdout_lossy().trim().to_ascii_lowercase();
    if final_type.is_empty() || final_type == "tag" {
        return Ok(None);
    }
    Ok(Some((final_oid, final_type)))
}

/// 内部带全局只读扩展参数（如 Git >= 2.45 部分克隆 `--no-lazy-fetch`）的冻结附注标签完整解引用实现
async fn resolve_frozen_tag_final_target_with_global_args(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tag_name_for_diag: &str,
    tag_object_oid: &str,
    first_peeled_oid: &str,
    first_peeled_type: &str,
    extra_global_args: &[OsString],
) -> Result<(String, String), AppError> {
    if !first_peeled_type.is_empty()
        && first_peeled_type != "tag"
        && is_valid_oid_bytes(first_peeled_oid.as_bytes())
    {
        return Ok((first_peeled_oid.to_string(), first_peeled_type.to_string()));
    }

    match peel_nested_tag_object_fully(runner, binding, tag_object_oid, extra_global_args).await? {
        Some((deep_oid, deep_type)) if deep_type != "tag" => Ok((deep_oid, deep_type)),
        _ => Err(AppError::git_error(
            format!(
                "无法将附注标签 '{tag_name_for_diag}'（对象 {tag_object_oid}）完整解引用至最终非标签目标，目标对象可能缺失或损坏"
            ),
            None,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "tag_peel_target_unavailable",
            "tagName": tag_name_for_diag,
            "tagObjectOid": tag_object_oid,
        }))),
    }
}

/// 共用的冻结附注标签完整解引用函数（供 `repo_list_tags` 与 `repo_list_refs` 统一调用，W4A-R1-P1-14）：
/// - 单层解引用结果已非 `tag` 且为有效 OID 时直接复用，零额外子进程开销；
/// - 若 `%(*objecttype)` 为 `tag` 或缺失（如多层嵌套附注标签 `A -> B -> C`），使用冻结的外层 `tag_object_oid` 递归剥离至最终非 tag 对象；
/// - 深度解引用失败或结果仍为 `tag` 时明确报错不可用，严禁静默回退将中间标签对象 `B` 冒充为最终目标！
pub(crate) async fn resolve_frozen_tag_final_target(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tag_name_for_diag: &str,
    tag_object_oid: &str,
    first_peeled_oid: &str,
    first_peeled_type: &str,
) -> Result<(String, String), AppError> {
    resolve_frozen_tag_final_target_with_global_args(
        runner,
        binding,
        tag_name_for_diag,
        tag_object_oid,
        first_peeled_oid,
        first_peeled_type,
        &[],
    )
    .await
}

/// 将单条原始 `for-each-ref` 标签记录装配为对外 `TagEntry`（完整解引用嵌套标签 + 绑定 OID 验签）
async fn assemble_tag_entry(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    rec: RawTagRecord,
    verify_signatures: bool,
    extra_global_args: &[OsString],
) -> Result<TagEntry, AppError> {
    if rec.object_type == "tag" {
        // W4A-R1-P1-14：统一走冻结对象完整解引用，深度解析失败时明确报告不可用，禁止将中间标签对象当作最终目标
        let (target_oid, target_type) = resolve_frozen_tag_final_target_with_global_args(
            runner,
            binding,
            &rec.short_name,
            &rec.object_oid,
            &rec.peeled_oid,
            &rec.peeled_type,
            extra_global_args,
        )
        .await?;

        let tagger_name = (!rec.tagger_name.trim().is_empty()).then_some(rec.tagger_name);
        let tagger_email = (!rec.tagger_email.trim().is_empty()).then_some(rec.tagger_email);
        let tagger_timestamp_ms = rec
            .tagger_date_unix
            .parse::<i64>()
            .ok()
            .map(|sec| sec.saturating_mul(1_000));

        // 从完整内容中剥离尾部签名块，完整保留多行换行、`#` 注释行与特殊字符
        let body_without_sig = if !rec.signature.is_empty() {
            rec.contents
                .strip_suffix(&rec.signature)
                .unwrap_or(&rec.contents)
        } else {
            rec.contents.as_str()
        };
        let cleaned_message = body_without_sig.trim_end_matches('\n').to_string();
        let message = (!cleaned_message.is_empty()).then_some(cleaned_message.clone());
        let subject = if !rec.subject.is_empty() {
            Some(rec.subject)
        } else {
            cleaned_message
                .lines()
                .next()
                .map(str::to_string)
                .filter(|line| !line.is_empty())
        };

        let has_signature = !rec.signature.trim().is_empty();
        let (signature_status, signature_detail) = if !has_signature {
            (TagSignatureStatus::Unsigned, None)
        } else if verify_signatures {
            // W4A-R1-P1-12：直接传入已冻结的 `rec.object_oid`，杜绝并发重打标签导致验签对象与展示对象错位
            verify_tag_signature_readonly(runner, binding, &rec.object_oid, extra_global_args)
                .await?
        } else {
            let sig_kind_hint = if rec.signature.contains("BEGIN SSH SIGNATURE") {
                "检测到 SSH 签名（未核验）"
            } else if rec.signature.contains("BEGIN PGP SIGNATURE") {
                "检测到 GPG 签名（未核验）"
            } else {
                "检测到标签签名（未核验）"
            };
            (
                TagSignatureStatus::Unverified,
                Some(sig_kind_hint.to_string()),
            )
        };

        Ok(TagEntry {
            name: rec.short_name,
            full_name: rec.full_name,
            kind: TagKind::Annotated,
            object_oid: rec.object_oid,
            target_oid,
            target_type,
            tagger_name,
            tagger_email,
            tagger_timestamp_ms,
            subject,
            message,
            signature_status,
            signature_detail,
        })
    } else {
        Ok(TagEntry {
            name: rec.short_name,
            full_name: rec.full_name,
            kind: TagKind::Lightweight,
            object_oid: rec.object_oid.clone(),
            target_oid: rec.object_oid,
            target_type: rec.object_type,
            tagger_name: None,
            tagger_email: None,
            tagger_timestamp_ms: None,
            subject: None,
            message: None,
            signature_status: TagSignatureStatus::Unsigned,
            signature_detail: None,
        })
    }
}

/// 纯只读离线判定当前仓库是否启用了部分克隆（partial clone / promisor），全程零对象库对象读取与零网络访问（W4A-R5-P1-03）
async fn is_partial_clone_or_promisor_repo_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<bool, AppError> {
    let pack_dir = binding.common_dir.join("objects").join("pack");
    if let Ok(rd) = fs::read_dir(&pack_dir) {
        for entry in rd.flatten() {
            if entry
                .path()
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("promisor"))
            {
                return Ok(true);
            }
        }
    }

    let cfg_args = [
        OsString::from("config"),
        OsString::from("--includes"),
        OsString::from("--list"),
        OsString::from("--null"),
    ];
    let cfg_out =
        run_readonly_git_c_locale(runner, binding, &[], &cfg_args, None, READONLY_GIT_TIMEOUT)
            .await?;
    if cfg_out.cancelled {
        return Err(AppError::cancelled(None, "检查仓库部分克隆配置已取消", None, None));
    }
    if !cfg_out.success {
        // 无法读取配置时保守按可能启用了 promisor 处理，防止旧版 Git 隐式拉取对象
        return Ok(true);
    }

    for entry in cfg_out.stdout.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let (key_bytes, val_bytes) = match entry.iter().position(|&b| b == b'\n') {
            Some(pos) => (&entry[..pos], &entry[pos + 1..]),
            None => (entry, &b""[..]),
        };
        let key = String::from_utf8_lossy(key_bytes);
        let val = String::from_utf8_lossy(val_bytes);
        let val_trimmed = val.trim();
        if key.eq_ignore_ascii_case("extensions.partialclone") && !val_trimmed.is_empty() {
            return Ok(true);
        }
        if let Some(rest) = key.strip_prefix("remote.") {
            if let Some((_remote_name, var_name)) = rest.rsplit_once('.') {
                if var_name.eq_ignore_ascii_case("promisor") {
                    let is_explicit_false = val_trimmed.eq_ignore_ascii_case("false")
                        || val_trimmed.eq_ignore_ascii_case("no")
                        || val_trimmed.eq_ignore_ascii_case("off")
                        || val_trimmed == "0";
                    if !val_trimmed.is_empty() && !is_explicit_false {
                        return Ok(true);
                    }
                } else if var_name.eq_ignore_ascii_case("partialclonefilter")
                    && !val_trimmed.is_empty()
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// 纯只读探测当前 Git 版本 `(major, minor)`（零 ODB 访问，W4A-R5-P1-03）
async fn probe_git_version_readonly_for_binding(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<Option<(u32, u32)>, AppError> {
    let args = [OsString::from("--version")];
    let out =
        run_readonly_git_c_locale(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if out.cancelled {
        return Err(AppError::cancelled(None, "探测 Git 版本已取消", None, None));
    }
    if !out.success {
        return Ok(None);
    }
    Ok(parse_git_version_major_minor(&out.stdout_lossy()))
}

/// 纯引用层只读统计匹配标签引用数（仅请求 `refname/objectname/symref`，按 Git 2.40 `ref-filter.c` 绝不读取 ODB 对象，W4A-R5-P1-03）
async fn count_matching_tag_refs_ref_only_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    specific_full_ref: Option<&str>,
) -> Result<usize, AppError> {
    let target_pattern = specific_full_ref.unwrap_or("refs/tags");
    let args = [
        OsString::from("for-each-ref"),
        OsString::from("--sort=refname"),
        OsString::from("--format=%(refname)%00%(objectname)%00%(symref)"),
        OsString::from(target_pattern),
    ];
    let out =
        run_readonly_git_c_locale(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if out.cancelled {
        return Err(AppError::cancelled(None, "枚举标签引用已取消", None, None));
    }
    if !out.success {
        return Err(out.to_git_error(
            &format!(
                "读取仓库标签引用（git for-each-ref refs/tags）失败: {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    let mut count = 0usize;
    for raw_line in out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut cols = line.splitn(3, |&b| b == 0);
        let Some(ref_b) = cols.next() else {
            continue;
        };
        if !ref_b.starts_with(b"refs/tags/") {
            continue;
        }
        if let Some(exact) = specific_full_ref {
            if ref_b != exact.as_bytes() {
                continue;
            }
        }
        count += 1;
    }
    Ok(count)
}

/// 纯只读读取给定绑定仓库下的标签列表内部实现（支持旧版 Git 2.40–2.44 部分克隆离线保护与版本注入测试，W4A-R5-P1-02 / W4A-R5-P1-03）
async fn read_tags_readonly_for_binding_internal(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    specific_full_ref: Option<&str>,
    verify_signatures: bool,
    #[cfg(test)] simulated_git_version: Option<Option<(u32, u32)>>,
) -> Result<Vec<TagEntry>, AppError> {
    let mut extra_global_args: Vec<OsString> = Vec::new();
    let is_partial_clone = is_partial_clone_or_promisor_repo_readonly(runner, binding).await?;

    if is_partial_clone {
        // 先在零 ODB 访问的纯引用层核实是否存在标签：若无任何标签直接返回空集，绝不接触对象库
        let ref_count =
            count_matching_tag_refs_ref_only_readonly(runner, binding, specific_full_ref).await?;
        if ref_count == 0 {
            return Ok(Vec::new());
        }

        #[cfg(test)]
        let git_version = match simulated_git_version {
            Some(sim) => sim,
            None => probe_git_version_readonly_for_binding(runner, binding).await?,
        };
        #[cfg(not(test))]
        let git_version = probe_git_version_readonly_for_binding(runner, binding).await?;

        // W4A-R5-P1-03：Git 2.40–2.44 及未知版本缺少 `--no-lazy-fetch` / `GIT_NO_LAZY_FETCH=1`，
        // 请求 `objecttype`/`contents`/`*objectname` 等对象内容字段可能触发 promisor 隐式拉取缺失对象，必须离线拒绝探测！
        if !git_version_supports_reliable_no_lazy_fetch(git_version) {
            return Err(AppError::git_error(
                format!(
                    "当前仓库启用了部分克隆（promisor），且本机 Git 版本（{}）低于 2.45，无法在保证离线零对象拉取的前提下读取 {} 个标签的对象元数据，已拒绝探测以防隐式网络拉取，请升级至 Git 2.45+",
                    git_version
                        .map(|(maj, min)| format!("{maj}.{min}"))
                        .unwrap_or_else(|| "未知".to_string()),
                    ref_count
                ),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "partial_clone_offline_tag_metadata_requires_git_2_45",
                "isPartialClone": true,
                "tagRefCount": ref_count,
                "gitVersion": git_version.map(|(maj, min)| format!("{maj}.{min}")),
            })));
        }

        // Git >= 2.45：同时通过 CLI `--no-lazy-fetch` 与环境变量 `GIT_NO_LAZY_FETCH=1` 双重禁止 promisor 懒加载
        extra_global_args.push(OsString::from("--no-lazy-fetch"));
    }

    let target_pattern = specific_full_ref.unwrap_or("refs/tags");
    let args = [
        OsString::from("for-each-ref"),
        OsString::from("--sort=refname"),
        OsString::from(format!("--format={TAG_FOR_EACH_REF_FORMAT}")),
        OsString::from(target_pattern),
    ];
    let output = run_readonly_git_c_locale(
        runner,
        binding,
        &extra_global_args,
        &args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(None, "读取标签列表已取消", None, None));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!(
                "读取仓库标签列表（git for-each-ref refs/tags）失败: {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }

    let raw_records = parse_raw_tag_records(&output.stdout)?;
    let mut tags = Vec::with_capacity(raw_records.len());
    for rec in raw_records {
        // W4A-R5-P1-02：精确匹配单条引用时必须按原始字节比对，绝不将非 UTF-8 标签名误匹配成含 U+FFFD 的 UTF-8 标签名
        if let Some(exact) = specific_full_ref {
            if rec.raw_full_name.as_slice() != exact.as_bytes() {
                continue;
            }
        }
        tags.push(
            assemble_tag_entry(runner, binding, rec, verify_signatures, &extra_global_args).await?,
        );
    }
    Ok(tags)
}

/// 纯只读读取给定绑定仓库下的标签列表（可选限定单条 `refs/tags/<name>`，供列表查询与写后读回共用）
pub(crate) async fn read_tags_readonly_for_binding(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    specific_full_ref: Option<&str>,
    verify_signatures: bool,
) -> Result<Vec<TagEntry>, AppError> {
    read_tags_readonly_for_binding_internal(
        runner,
        binding,
        specific_full_ref,
        verify_signatures,
        #[cfg(test)]
        None,
    )
    .await
}

/// 纯只读列出当前仓库全部标签元数据（默认共享环境）
pub async fn list_tags(
    handle: &RepoHandle,
    request: TagListRequest,
) -> Result<TagListResponse, AppError> {
    list_tags_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读列出当前仓库全部标签元数据
pub async fn list_tags_with_env(
    handle: &RepoHandle,
    request: TagListRequest,
    env_state: &EnvFixState,
) -> Result<TagListResponse, AppError> {
    let session_token = handle.session_token();
    list_tags_for_session_with_env(handle, &session_token, request, env_state).await
}

/// 测试专用入口：支持注入模拟 Git 版本以验证 Git 2.40–2.44 部分克隆离线保护（W4A-R5-P1-03）
#[cfg(test)]
pub(crate) async fn list_tags_for_session_with_hooks(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: TagListRequest,
    env_state: &EnvFixState,
    hooks: TagListTestHooks,
) -> Result<TagListResponse, AppError> {
    list_tags_for_session_internal(handle, session_token, request, env_state, hooks).await
}

/// 在调用方传入的不可变 `RepoSessionToken` 约束下纯只读列出当前仓库全部标签元数据（12D.2）
pub async fn list_tags_for_session_with_env(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: TagListRequest,
    env_state: &EnvFixState,
) -> Result<TagListResponse, AppError> {
    list_tags_for_session_internal(
        handle,
        session_token,
        request,
        env_state,
        TagListTestHooks::default(),
    )
    .await
}

async fn list_tags_for_session_internal(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    request: TagListRequest,
    env_state: &EnvFixState,
    hooks: TagListTestHooks,
) -> Result<TagListResponse, AppError> {
    #[cfg(not(test))]
    let _ = hooks;
    validate_tag_list_request(&request)?;
    validate_handle_repo_id(handle, &request.repo_id)?;
    verify_active_repo_session(handle, session_token, "list_tags")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let verify_signatures = request.verify_signatures;

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, session_token, "list_tags")?;
        let before_versions = handle.current_versions();
        // W4A-R5-P1-03：仅核验物理仓库身份与路径绑定并使用已发布版本，绝不无条件调用 `handle.refresh_snapshot(None)`
        // 触发完整 `git status`（防止 Git 2.40–2.44 `blob:none` 部分克隆中重命名检测隐式拉取缺失对象写入本地 ODB）
        handle.verify_live_worktree_identity_async(None).await?;
        let (_live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
        verify_active_repo_session(handle, session_token, "list_tags")?;

        let tags = read_tags_readonly_for_binding_internal(
            &runner,
            &binding,
            None,
            verify_signatures,
            #[cfg(test)]
            hooks.simulated_git_version,
        )
        .await?;

        handle.verify_live_worktree_identity_async(None).await?;
        let (_after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let after_versions = handle.current_versions();
        verify_active_repo_session(handle, session_token, "list_tags")?;

        if after_binding != binding || after_versions != before_versions {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "读取仓库 '{}' 标签列表期间仓库状态发生并发变更",
                    handle.repo_id()
                ),
            ));
        }

        return Ok(TagListResponse {
            repo_id: handle.repo_id().to_string(),
            state_version: before_versions.0,
            tags,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "读取仓库 '{}' 标签列表期间仓库状态持续不稳定",
            handle.repo_id()
        ),
    ))
}
