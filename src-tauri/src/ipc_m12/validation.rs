//! M1.2（Wave 2A）IPC 请求参数前置校验（与前端 TS 契约校验保持严格对称）

use super::{
    AppError, AppendGitignoreRequest, ApplyHunkRequest, DiffBasis, DiscardExpectedTarget,
    DiscardFilesRequest, DiscardTargetKind, HunkAction, IgnoreRuleMode, PrepareDiscardFilesRequest,
    MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION,
};
use crate::platform::{self, PlatformTarget};
use std::collections::{HashMap, HashSet};

/// 校验必填标识符非空且不含任何 Unicode 控制字符
fn validate_required_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含控制字符或 NUL 字节"
        )));
    }
    Ok(())
}

/// 校验 `.gitignore` 规则文本：允许文件名中的合法字面制表符 TAB（`\t`），继续严格拒绝空串、NUL、CR、LF 及其他控制字符（P1-R6-11）
fn validate_expected_gitignore_rule(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw.contains('\0') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含 NUL 字节"
        )));
    }
    if raw.contains('\n') || raw.contains('\r') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含换行符"
        )));
    }
    if raw.chars().any(|ch| ch.is_control() && ch != '\t') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含除制表符（TAB）外的控制字符"
        )));
    }
    Ok(())
}

/// 校验版本号位于 `1..=MAX_JS_SAFE_INT` 合法区间
fn validate_expected_version(field_name: &str, value: u64) -> Result<(), AppError> {
    if !(MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT).contains(&value) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须位于 {MIN_EXPECTED_STATE_VERSION}..={MAX_JS_SAFE_INT} 范围内（收到 {value}）"
        )));
    }
    Ok(())
}

/// 按目标平台校验仓内相对路径词法安全性并返回解码后的原始字节（P1-R5-05）：
/// - 全平台：拦截空串、NUL、前导 `/`、按 `/` 切分的空段/`.`/`..`/`.git`；
/// - 仅 Windows：将 `\` 视为路径分隔符并拦截前导 `\`、盘符前缀（如 `C:`）及按 `\` 切分的空段/`.`/`..`/`.git`；
/// - POSIX：保留 `\` 为合法普通文件名字符（如 `\draft.txt`、`cache\..\empty` 可正常完成正式 IPC 往返）。
pub(crate) fn validate_and_decode_repo_path_arg_for_target(
    field_name: &str,
    raw: &str,
    target: PlatformTarget,
) -> Result<Vec<u8>, AppError> {
    if raw.is_empty() {
        return Err(AppError::invalid_input(format!("{field_name} 不能为空")));
    }
    if raw.contains('\0') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含 NUL 字节"
        )));
    }

    let decoded = crate::git::reader::decode_repo_path_bytes(raw)?;
    if decoded.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} 解码后的路径不能为空"
        )));
    }
    if decoded.contains(&0) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含 NUL 字节"
        )));
    }

    let is_windows = target == PlatformTarget::Windows;
    if decoded[0] == b'/' || (is_windows && decoded[0] == b'\\') {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为仓库内相对路径，禁止绝对路径"
        )));
    }
    if is_windows && decoded.len() >= 2 && decoded[0].is_ascii_alphabetic() && decoded[1] == b':' {
        return Err(AppError::invalid_input(format!(
            "{field_name} 不得包含盘符前缀"
        )));
    }

    for seg in decoded.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(AppError::invalid_input(format!(
                "{field_name} 包含非法路径段或父目录穿越（..）"
            )));
        }
        if seg.eq_ignore_ascii_case(b".git") {
            return Err(AppError::invalid_input(format!(
                "{field_name} 禁止指向 .git 管理目录"
            )));
        }
    }
    if is_windows {
        for seg in decoded.split(|&b| b == b'/' || b == b'\\') {
            if seg.is_empty() || seg == b"." || seg == b".." {
                return Err(AppError::invalid_input(format!(
                    "{field_name} 禁止包含父目录穿越（..）或空路径段"
                )));
            }
            if seg.eq_ignore_ascii_case(b".git") {
                return Err(AppError::invalid_input(format!(
                    "{field_name} 禁止指向 .git 管理目录"
                )));
            }
        }
    }

    Ok(decoded)
}

fn validate_repo_path_arg_for_target(
    field_name: &str,
    raw: &str,
    target: PlatformTarget,
) -> Result<(), AppError> {
    let _ = validate_and_decode_repo_path_arg_for_target(field_name, raw, target)?;
    Ok(())
}

/// 判定 `ancestor` 是否为 `descendant` 的严格父目录路径前缀（支持区分大小写与大小写折叠两种模式）
fn is_strict_ancestor_path(ancestor: &[u8], descendant: &[u8], case_insensitive: bool) -> bool {
    if descendant.len() <= ancestor.len() || descendant.get(ancestor.len()) != Some(&b'/') {
        return false;
    }
    if case_insensitive {
        descendant[..ancestor.len()].eq_ignore_ascii_case(ancestor)
    } else {
        &descendant[..ancestor.len()] == ancestor
    }
}

/// 将解码后的仓库相对路径按平台分隔符与大小写模式归一化为前缀查询键（Windows 将 `\` 归一为 `/`，POSIX 保留字面 `\`，P2-R6-02）
fn normalize_overlap_key_for_target(
    raw: &[u8],
    case_insensitive: bool,
    target: PlatformTarget,
) -> Vec<u8> {
    let sep_norm: Vec<u8> = if target == PlatformTarget::Windows {
        raw.iter()
            .map(|&b| if b == b'\\' { b'/' } else { b })
            .collect()
    } else {
        raw.to_vec()
    };
    if !case_insensitive {
        return sep_norm;
    }
    match std::str::from_utf8(&sep_norm) {
        Ok(s) => s.to_lowercase().into_bytes(),
        Err(_) => sep_norm.iter().map(u8::to_ascii_lowercase).collect(),
    }
}

/// 按指定平台与大小写语义以 O(总字节数) 路径前缀集合校验不存在重叠父子路径（消除 O(N²) 二次复杂度，P1-05 / P2-R6-02）
pub(crate) fn check_no_overlapping_repo_paths_for_target(
    decoded_paths: &[Vec<u8>],
    case_insensitive: bool,
    target: PlatformTarget,
) -> Result<(), AppError> {
    if decoded_paths.len() < 2 {
        return Ok(());
    }
    let normalized: Vec<Vec<u8>> = decoded_paths
        .iter()
        .map(|p| normalize_overlap_key_for_target(p, case_insensitive, target))
        .collect();
    let mut index_by_key: HashMap<&[u8], usize> = HashMap::with_capacity(normalized.len());
    for (idx, key) in normalized.iter().enumerate() {
        index_by_key.entry(key.as_slice()).or_insert(idx);
    }

    for (desc_idx, key) in normalized.iter().enumerate() {
        for (slash_pos, &byte) in key.iter().enumerate() {
            if byte == b'/' {
                if let Some(&anc_idx) = index_by_key.get(&key[..slash_pos]) {
                    let left_disp = String::from_utf8_lossy(&decoded_paths[anc_idx]);
                    let right_disp = String::from_utf8_lossy(&decoded_paths[desc_idx]);
                    return Err(AppError::invalid_input(format!(
                        "待 Discard 路径列表包含重叠的父子路径（'{left_disp}' 与 '{right_disp}'），请去重后重试"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// 校验解码后的路径集合不包含任何重叠父子路径（例如同时选择 `dir` 与 `dir/a`，O(总字节数) 线性前缀集合，P1-05 / P2-R6-02）
pub fn check_no_overlapping_repo_paths(
    decoded_paths: &[Vec<u8>],
    case_insensitive: bool,
) -> Result<(), AppError> {
    check_no_overlapping_repo_paths_for_target(
        decoded_paths,
        case_insensitive,
        platform::current_platform(),
    )
}

/// 校验形如 `sha256:<64位十六进制>` 的内容指纹字符串
fn validate_sha256_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    validate_required_token(field_name, raw)?;
    let Some(hex) = raw.strip_prefix("sha256:") else {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须以 'sha256:' 开头"
        )));
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为 64 位十六进制 SHA-256 摘要"
        )));
    }
    Ok(())
}

/// 校验底层文件节点身份令牌 `<volume>:<high>:<low>`（全无符号 64 位十进制三段，P0-04）
fn validate_identity_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    validate_required_token(field_name, raw)?;
    let mut parts = raw.split(':');
    let (Some(p0), Some(p1), Some(p2), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须为 <volume>:<high>:<low> 三段节点身份格式"
        )));
    };
    for part in [p0, p1, p2] {
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || part.parse::<u64>().is_err()
        {
            return Err(AppError::invalid_input(format!(
                "{field_name} 各段必须为合法非负 u64 整数"
            )));
        }
    }
    Ok(())
}

/// 校验必填准备代次凭据 `prep-<32位十六进制nonce>-<正整数>-<正整数>` 格式（P1-R5-03 / P1-R7-01）
fn validate_preparation_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    validate_required_token(field_name, raw)?;
    let Some(rest) = raw.strip_prefix("prep-") else {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须符合 prep-<32位十六进制nonce>-<会话代次>-<准备代次> 格式"
        )));
    };
    let mut parts = rest.split('-');
    let (Some(nonce), Some(p0), Some(p1), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(AppError::invalid_input(format!(
            "{field_name} 必须符合 prep-<32位十六进制nonce>-<会话代次>-<准备代次> 格式"
        )));
    };
    if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} 的随机 nonce 段必须为 32 位十六进制字符"
        )));
    }
    for part in [p0, p1] {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::invalid_input(format!(
                "{field_name} 代次段必须为正整数"
            )));
        }
        let parsed = part.parse::<u64>().map_err(|_| {
            AppError::invalid_input(format!("{field_name} 代次段超出 u64 范围"))
        })?;
        if parsed == 0 {
            return Err(AppError::invalid_input(format!(
                "{field_name} 代次段必须大于 0"
            )));
        }
    }
    Ok(())
}

/// 校验用户确认 Discard 时携带的必填预期目标锚点列表（P0-04 / P1-04 / P1-R5-03 / P1-R5-05）
fn validate_expected_discard_targets_for_target(
    targets: &[DiscardExpectedTarget],
    deduped_requested_paths: &[Vec<u8>],
    platform_target: PlatformTarget,
) -> Result<(), AppError> {
    if targets.is_empty() {
        return Err(AppError::invalid_input(
            "expectedTargets 为必填确认锚点列表，不能为空数组",
        ));
    }

    let requested_set: HashSet<&[u8]> = deduped_requested_paths
        .iter()
        .map(Vec::as_slice)
        .collect();
    let mut seen_targets: HashSet<Vec<u8>> = HashSet::with_capacity(targets.len());

    for (idx, target) in targets.iter().enumerate() {
        let prefix = format!("expectedTargets[{idx}]");
        let decoded = validate_and_decode_repo_path_arg_for_target(
            &format!("{prefix}.repoPath"),
            &target.repo_path,
            platform_target,
        )?;
        if !requested_set.contains(decoded.as_slice()) {
            return Err(AppError::invalid_input(format!(
                "{prefix}.repoPath 不在本次请求的 paths 列表中"
            )));
        }
        if !seen_targets.insert(decoded.clone()) {
            return Err(AppError::invalid_input(format!(
                "{prefix}.repoPath 在 expectedTargets 中重复出现"
            )));
        }
        validate_preparation_token(&format!("{prefix}.preparationToken"), &target.preparation_token)?;

        match target.kind {
            DiscardTargetKind::Missing => {
                if target.content_sha256.is_some()
                    || target.byte_len.is_some()
                    || target.identity_token.is_some()
                    || target.directory_entries.is_some()
                {
                    return Err(AppError::invalid_input(format!(
                        "{prefix} 为 Missing 时不得携带内容指纹、长度、节点身份或目录成员清单"
                    )));
                }
            }
            DiscardTargetKind::RegularFile | DiscardTargetKind::Symlink => {
                let Some(ref fp) = target.content_sha256 else {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.contentSha256 为必填完整内容哈希，不得省略"
                    )));
                };
                validate_sha256_token(&format!("{prefix}.contentSha256"), fp)?;

                let Some(len) = target.byte_len else {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.byteLen 在 RegularFile/Symlink 目标下为必填字段，不得省略"
                    )));
                };
                if len > MAX_JS_SAFE_INT {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.byteLen 超出安全整数范围"
                    )));
                }

                let Some(ref id_tok) = target.identity_token else {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.identityToken 为必填节点身份锚点，不得省略"
                    )));
                };
                validate_identity_token(&format!("{prefix}.identityToken"), id_tok)?;

                if target.directory_entries.is_some() {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.directoryEntries 仅允许在 kind=Directory 时提供"
                    )));
                }
            }
            DiscardTargetKind::Directory => {
                let Some(ref fp) = target.content_sha256 else {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.contentSha256 在 Directory 目标下为必填完整聚合哈希，不得省略"
                    )));
                };
                validate_sha256_token(&format!("{prefix}.contentSha256"), fp)?;

                if target.byte_len.is_some() {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.byteLen 在 Directory 目标下不得提供"
                    )));
                }

                let Some(ref id_tok) = target.identity_token else {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.identityToken 在 Directory 目标下为必填节点身份锚点，不得省略"
                    )));
                };
                validate_identity_token(&format!("{prefix}.identityToken"), id_tok)?;

                let Some(ref entries) = target.directory_entries else {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.directoryEntries 在 Directory 目标下为必填完整成员清单，不得省略"
                    )));
                };
                if entries.is_empty() {
                    return Err(AppError::invalid_input(format!(
                        "{prefix}.directoryEntries 不能为空数组（空目录不在 Git 可见状态范围内）"
                    )));
                }
                let mut seen_entries: HashSet<Vec<u8>> = HashSet::with_capacity(entries.len());
                for (e_idx, entry_path) in entries.iter().enumerate() {
                    let entry_decoded = validate_and_decode_repo_path_arg_for_target(
                        &format!("{prefix}.directoryEntries[{e_idx}]"),
                        entry_path,
                        platform_target,
                    )?;
                    if !is_strict_ancestor_path(&decoded, &entry_decoded, false) {
                        return Err(AppError::invalid_input(format!(
                            "{prefix}.directoryEntries[{e_idx}] 不位于目录 '{}' 内部",
                            target.repo_path
                        )));
                    }
                    if !seen_entries.insert(entry_decoded) {
                        return Err(AppError::invalid_input(format!(
                            "{prefix}.directoryEntries[{e_idx}] 存在重复成员路径"
                        )));
                    }
                }
            }
        }
    }

    if seen_targets.len() != requested_set.len() {
        return Err(AppError::invalid_input(
            "expectedTargets 必须完整覆盖请求中的所有待 Discard 路径",
        ));
    }

    Ok(())
}

/// 校验 Diff 基准与 Hunk 动作的语义组合是否合法
///
/// 规则：
/// - `Unstaged` 仅允许 `Stage` 或 `Discard`；
/// - `Staged` 仅允许 `Unstage`；
/// - `Commit` 只读基准与其余组合一律拒绝。
pub fn validate_hunk_basis_action(basis: DiffBasis, action: HunkAction) -> Result<(), AppError> {
    match (basis, action) {
        (DiffBasis::Unstaged, HunkAction::Stage | HunkAction::Discard) => Ok(()),
        (DiffBasis::Staged, HunkAction::Unstage) => Ok(()),
        (DiffBasis::Unstaged, HunkAction::Unstage) => Err(AppError::invalid_input(
            "Unstaged 基准仅允许执行 Stage 或 Discard，禁止执行 Unstage",
        )),
        (DiffBasis::Staged, HunkAction::Stage) => Err(AppError::invalid_input(
            "Staged 基准仅允许执行 Unstage，禁止执行 Stage",
        )),
        (DiffBasis::Staged, HunkAction::Discard) => Err(AppError::invalid_input(
            "Staged 基准仅允许执行 Unstage，禁止直接 Discard 已暂存块",
        )),
        (DiffBasis::Commit, _) => Err(AppError::invalid_input(
            "Commit 历史只读基准不支持执行 Hunk 局部写入操作",
        )),
    }
}

/// 按指定目标平台校验单 Hunk 局部写请求参数（供跨平台契约测试与运行时共用，P1-R5-05）
pub(crate) fn validate_apply_hunk_request_for_target(
    req: &ApplyHunkRequest,
    target: PlatformTarget,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_repo_path_arg_for_target("repoPath", &req.repo_path, target)?;
    validate_hunk_basis_action(req.basis, req.action)?;

    if req.ignore_whitespace {
        return Err(AppError::invalid_input(
            "开启忽略空白（Ignore Whitespace）时禁止执行 Hunk 局部写入，请关闭忽略空白后重试",
        ));
    }

    if let Some(ref hunk_id) = req.hunk_id {
        validate_required_token("hunkId", hunk_id)?;
        let expected_id = format!("hunk-{}", req.hunk_index);
        if hunk_id != &expected_id {
            return Err(AppError::invalid_input(format!(
                "hunkId（'{hunk_id}'）与 hunkIndex（{}，期望 '{expected_id}'）不一致",
                req.hunk_index
            )));
        }
    }

    validate_required_token("sourceFingerprint", &req.source_fingerprint)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验单 Hunk 局部写请求参数（含基准动作组合、忽略空白禁写、hunkId 一致性与来源指纹非空）
pub fn validate_apply_hunk_request(req: &ApplyHunkRequest) -> Result<(), AppError> {
    validate_apply_hunk_request_for_target(req, platform::current_platform())
}

/// 按指定目标平台校验文件 Discard 只读预览/准备请求参数（P1-R3-05 / P1-R5-05）
pub(crate) fn validate_prepare_discard_files_request_for_target(
    req: &PrepareDiscardFilesRequest,
    target: PlatformTarget,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    if req.paths.is_empty() {
        return Err(AppError::invalid_input("待准备 Discard 的路径列表不能为空"));
    }
    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(req.paths.len());
    let mut deduped: Vec<Vec<u8>> = Vec::with_capacity(req.paths.len());
    for (idx, path) in req.paths.iter().enumerate() {
        let decoded =
            validate_and_decode_repo_path_arg_for_target(&format!("paths[{idx}]"), path, target)?;
        if seen.insert(decoded.clone()) {
            deduped.push(decoded);
        }
    }
    check_no_overlapping_repo_paths_for_target(&deduped, false, target)?;
    Ok(())
}

/// 校验文件 Discard 只读预览/准备请求参数（含路径安全与重叠父子路径拦截，P1-R3-05）
pub fn validate_prepare_discard_files_request(
    req: &PrepareDiscardFilesRequest,
) -> Result<(), AppError> {
    validate_prepare_discard_files_request_for_target(req, platform::current_platform())
}

/// 按指定目标平台校验工作区文件 Discard 请求参数（P1-R5-03 / P1-R5-05 / P2-R6-02）
pub(crate) fn validate_discard_files_request_for_target(
    req: &DiscardFilesRequest,
    target: PlatformTarget,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    if req.paths.is_empty() {
        return Err(AppError::invalid_input("待 Discard 的路径列表不能为空"));
    }
    let mut seen: HashSet<Vec<u8>> = HashSet::with_capacity(req.paths.len());
    let mut deduped: Vec<Vec<u8>> = Vec::with_capacity(req.paths.len());
    for (idx, path) in req.paths.iter().enumerate() {
        let decoded =
            validate_and_decode_repo_path_arg_for_target(&format!("paths[{idx}]"), path, target)?;
        if seen.insert(decoded.clone()) {
            deduped.push(decoded);
        }
    }
    check_no_overlapping_repo_paths_for_target(&deduped, false, target)?;
    validate_expected_discard_targets_for_target(&req.expected_targets, &deduped, target)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验工作区文件 Discard 请求参数（含重叠父子路径拦截与必填确认目标锚点一致性校验）
pub fn validate_discard_files_request(req: &DiscardFilesRequest) -> Result<(), AppError> {
    validate_discard_files_request_for_target(req, platform::current_platform())
}

/// 按指定目标平台校验追加 `.gitignore` 规则请求参数（P1-08 / P1-R5-05 / P1-R6-11）
pub(crate) fn validate_append_gitignore_request_for_target(
    req: &AppendGitignoreRequest,
    target: PlatformTarget,
) -> Result<(), AppError> {
    validate_required_token("repoId", &req.repo_id)?;
    validate_repo_path_arg_for_target("repoPath", &req.repo_path, target)?;
    if req.mode == IgnoreRuleMode::Extension && req.expected_is_directory {
        return Err(AppError::invalid_input(
            "目录不支持按扩展名忽略，请改用精确路径或目录忽略规则",
        ));
    }
    validate_expected_gitignore_rule("expectedRule", &req.expected_rule)?;
    validate_required_token("operationId", &req.operation_id)?;
    validate_expected_version("expectedStateVersion", req.expected_state_version)?;
    validate_expected_version("expectedIndexVersion", req.expected_index_version)?;
    Ok(())
}

/// 校验追加 `.gitignore` 规则请求参数（强制目录类型与预期规则必填绑定校验，P1-08）
pub fn validate_append_gitignore_request(req: &AppendGitignoreRequest) -> Result<(), AppError> {
    validate_append_gitignore_request_for_target(req, platform::current_platform())
}
