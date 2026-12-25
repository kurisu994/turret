//! 克隆 `.git` 元数据文件格式、魔法数、尾 SHA-1 与整文件 SHA-256 校验。

use super::clone_crypto::{sha256_bytes_hex, Sha1Hasher, Sha256Hasher};
use super::clone_inventory::{
    clone_remote_urls_match, CloneGitConfigAudit, LocalTrustedCloneInventory,
};
use super::clone_manifest::{is_lowercase_hex_str, StagingContentManifest};
use std::collections::HashMap;
use std::fs;
use std::io::Read;

/// 在单一已打开句柄上同步流式校验 Git 二进制元数据文件魔数、尾部 20 字节完整 SHA-1 并计算整文件 SHA-256（零二次打开空窗，RES-R2-P0-03）
pub(super) fn verify_open_git_binary_trailing_sha1_and_sha256_sync(
    file: &mut fs::File,
    len: u64,
    min_len: u64,
    expected_magic: &[u8],
    require_nonzero_pack_objects: bool,
) -> Option<String> {
    if len < min_len || len < (expected_magic.len() as u64 + 20) {
        return None;
    }
    let payload_len = len - 20;
    let mut sha1_hasher = Sha1Hasher::new();
    let mut sha256_hasher = Sha256Hasher::new();
    let header_need = if require_nonzero_pack_objects {
        expected_magic.len().max(12)
    } else {
        expected_magic.len()
    };
    let mut header_buf = Vec::with_capacity(header_need);
    let mut remaining = payload_len;
    let mut chunk = [0u8; 16 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(chunk.len());
        let n = file.read(&mut chunk[..to_read]).ok()?;
        if n == 0 {
            return None;
        }
        let slice = &chunk[..n];
        if header_buf.len() < header_need {
            let need = header_need - header_buf.len();
            let take = need.min(n);
            header_buf.extend_from_slice(&slice[..take]);
        }
        sha1_hasher.update(slice);
        sha256_hasher.update(slice);
        remaining -= n as u64;
    }
    if header_buf.len() < expected_magic.len()
        || &header_buf[..expected_magic.len()] != expected_magic
    {
        return None;
    }
    if require_nonzero_pack_objects {
        if header_buf.len() < 12 {
            return None;
        }
        let obj_count =
            u32::from_be_bytes([header_buf[8], header_buf[9], header_buf[10], header_buf[11]]);
        if obj_count == 0 {
            return None;
        }
    }
    let mut trailer = [0u8; 20];
    file.read_exact(&mut trailer).ok()?;
    let mut extra = [0u8; 1];
    if file.read(&mut extra).unwrap_or(1) != 0 {
        return None;
    }
    sha256_hasher.update(&trailer);
    if sha1_hasher.finalize_bytes() != trailer {
        return None;
    }
    Some(sha256_hasher.finalize_hex())
}

fn is_hex_oid_slice(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

pub(super) fn has_valid_zlib_header(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    let cmf = bytes[0];
    let flg = bytes[1];
    (cmf & 0x0f) == 8 && ((u16::from(cmf) << 8) | u16::from(flg)).is_multiple_of(31)
}

/// 校验 `.git/refs/**` / `HEAD` 原始字节是否为合法 Git 引用内容（OID 或 `ref:` 符号引用），避免二次按路径重读
pub(super) fn is_valid_git_ref_bytes(raw: &[u8]) -> bool {
    if raw.len() > 512 {
        return false;
    }
    let trimmed = raw.trim_ascii();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with(b"ref:") {
        return trimmed.len() > 4 && !trimmed.contains(&0);
    }
    (trimmed.len() == 40 || trimmed.len() == 64) && trimmed.iter().all(u8::is_ascii_hexdigit)
}

/// 从已打开句柄读取受有界大小约束的完整字节（精确核对读取字节数等于 `expected_len`）
pub(super) fn read_open_file_bounded_exact_sync(
    file: &mut fs::File,
    expected_len: u64,
    max_len: u64,
) -> Option<Vec<u8>> {
    if expected_len > max_len {
        return None;
    }
    let mut out = Vec::with_capacity(expected_len as usize);
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if (out.len() as u64).saturating_add(n as u64) > expected_len {
            return None;
        }
        out.extend_from_slice(&buf[..n]);
    }
    if out.len() as u64 != expected_len {
        return None;
    }
    Some(out)
}

/// 校验新鲜 `git clone` 产出的单行 reflog（`<全0 old_oid> <expected_oid> ...\tclone: from <url>`）
fn verify_clone_reflog_bytes(bytes: &[u8], expected_oid: &str, origin_url: &str) -> bool {
    let mut non_empty_lines = bytes
        .split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !line.is_empty());
    let Some(only_line) = non_empty_lines.next() else {
        return false;
    };
    if non_empty_lines.next().is_some() {
        return false;
    }
    let Some(tab_idx) = only_line.iter().position(|&b| b == b'\t') else {
        return false;
    };
    let prefix = &only_line[..tab_idx];
    let msg = &only_line[tab_idx + 1..];
    let Some(from_rest) = msg.strip_prefix(b"clone: from ") else {
        return false;
    };
    let Ok(from_src) = std::str::from_utf8(from_rest) else {
        return false;
    };
    let from_src = from_src.trim();
    if from_src.is_empty() {
        return false;
    }
    // 未含 `@` 凭据脱敏差异时，严格比对 reflog 来源地址与本地 `.git/config` 的 `remote.origin.url`
    if !origin_url.contains('@') && !clone_remote_urls_match(from_src, origin_url) {
        return false;
    }
    let mut parts = prefix.splitn(3, |&b| b == b' ');
    let (Some(old_oid), Some(new_oid), Some(ident)) = (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if ident.is_empty() || !is_hex_oid_slice(old_oid) || !is_hex_oid_slice(new_oid) {
        return false;
    }
    if !old_oid.iter().all(|&b| b == b'0') {
        return false;
    }
    std::str::from_utf8(new_oid).is_ok_and(|s| s.eq_ignore_ascii_case(expected_oid))
}

/// 校验 `.git/packed-refs` 中每一条引用均精确命中 `LocalTrustedCloneInventory`，且 peeled OID 均可达
fn verify_clone_packed_refs_bytes(bytes: &[u8], inv: &LocalTrustedCloneInventory) -> bool {
    let mut saw_ref = false;
    let mut last_was_tag = false;
    for line in bytes.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if let Some(rest) = line.strip_prefix(b"^") {
            if !last_was_tag || !is_hex_oid_slice(rest) {
                return false;
            }
            let Ok(peeled_str) = std::str::from_utf8(rest) else {
                return false;
            };
            if !inv
                .verified_reachable_oids
                .contains(&peeled_str.to_ascii_lowercase())
            {
                return false;
            }
            last_was_tag = false;
            continue;
        }
        let Some(sp_idx) = line.iter().position(|&b| b == b' ') else {
            return false;
        };
        let oid_bytes = &line[..sp_idx];
        let ref_bytes = &line[sp_idx + 1..];
        if !is_hex_oid_slice(oid_bytes) || ref_bytes.is_empty() {
            return false;
        }
        let (Ok(oid_str), Ok(ref_name)) = (
            std::str::from_utf8(oid_bytes),
            std::str::from_utf8(ref_bytes),
        ) else {
            return false;
        };
        if inv.verified_refs.get(ref_name).map(String::as_str)
            != Some(oid_str.to_ascii_lowercase().as_str())
        {
            return false;
        }
        saw_ref = true;
        last_was_tag = ref_name.starts_with("refs/tags/");
    }
    saw_ref
}

/// 校验 `.git/refs/**` 单个松散引用文件内容精确命中 `LocalTrustedCloneInventory`
fn verify_clone_loose_ref_bytes(
    rel_components: &[&str],
    bytes: &[u8],
    inv: &LocalTrustedCloneInventory,
) -> bool {
    if !is_valid_git_ref_bytes(bytes) {
        return false;
    }
    let Ok(trimmed) = std::str::from_utf8(bytes.trim_ascii()) else {
        return false;
    };
    let ref_name = rel_components.join("/");
    if ref_name == "refs/remotes/origin/HEAD" {
        if let Some(rest) = trimmed.strip_prefix("ref:") {
            return inv.origin_head_symref_target.as_deref() == Some(rest.trim());
        }
        return inv
            .verified_refs
            .get("refs/remotes/origin/HEAD")
            .is_some_and(|oid| oid.eq_ignore_ascii_case(trimmed));
    }
    if trimmed.starts_with("ref:") {
        return false;
    }
    inv.verified_refs
        .get(&ref_name)
        .is_some_and(|oid| oid.eq_ignore_ascii_case(trimmed))
}

/// 在单一已打开受保护句柄上同步完成 `repo/.git` 文件的强归属/内容校验与 SHA-256 基线建立（RES-R1-P0-03 / RES-R2-P0-03 / NARROW-P0-05）：
/// - 彻底禁止无清单放行任何 `*.lock`、`tmp_pack_*`、`tmp_idx_*`、`tmp_rev_*`、`tmp_obj_*`、`incoming-*`
///   以及非全新 clone 产物（如 `FETCH_HEAD`、`info/refs`、`shallow`、`commit-graph*`、`multi-pack-index`、`*.bitmap`、`reftable/*`）；
/// - 完整 `.pack`/`.idx`/`.rev`/`index` 必须在单次流中同步通过尾部 20 字节 SHA-1 与整文件 SHA-256 计算；
/// - 无 `StagingContentManifest` 时必须持有纯本地 `LocalTrustedCloneInventory`，且每一个文件均须命中独立本地归属证据。
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_open_clone_git_file_and_sha256_sync(
    rel_components: &[&str],
    open_file: &mut fs::File,
    len: u64,
    template_hashes: Option<&HashMap<String, String>>,
    config_audit: &CloneGitConfigAudit,
    manifest: Option<&StagingContentManifest>,
) -> Option<String> {
    if rel_components
        .last()
        .is_some_and(|leaf| leaf.ends_with(".lock"))
    {
        return None;
    }
    let local_inv = config_audit.local_inventory.as_ref();
    if manifest.is_none() && local_inv.is_none() {
        return None;
    }

    match rel_components {
        ["description"] => {
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 1024 * 1024)?;
            let sha = sha256_bytes_hex(&bytes);
            template_hashes
                .and_then(|tpl| tpl.get("description"))
                .filter(|h| h.as_str() == sha.as_str())
                .map(|_| sha)
        }
        ["hooks", name] if name.ends_with(".sample") => {
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 1024 * 1024)?;
            let sha = sha256_bytes_hex(&bytes);
            let key = format!("hooks/{name}");
            template_hashes
                .and_then(|tpl| tpl.get(&key))
                .filter(|h| h.as_str() == sha.as_str())
                .map(|_| sha)
        }
        ["info", "exclude"] => {
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 1024 * 1024)?;
            let sha = sha256_bytes_hex(&bytes);
            template_hashes
                .and_then(|tpl| tpl.get("info/exclude"))
                .filter(|h| h.as_str() == sha.as_str())
                .map(|_| sha)
        }
        ["info", "attributes"] => {
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 1024 * 1024)?;
            let sha = sha256_bytes_hex(&bytes);
            template_hashes
                .and_then(|tpl| tpl.get("info/attributes"))
                .filter(|h| h.as_str() == sha.as_str())
                .map(|_| sha)
        }
        ["HEAD"] => {
            if !config_audit.config_valid {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 512)?;
            if !is_valid_git_ref_bytes(&bytes) {
                return None;
            }
            let sha = sha256_bytes_hex(&bytes);
            if let Some(inv) = local_inv {
                if inv.head_sha256 != sha {
                    return None;
                }
            }
            Some(sha)
        }
        ["config"] => {
            if !config_audit.config_valid {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 128 * 1024)?;
            let sha = sha256_bytes_hex(&bytes);
            if let Some(inv) = local_inv {
                if inv.config_sha256 != sha {
                    return None;
                }
            }
            Some(sha)
        }
        ["index"] => {
            if !config_audit.bound_to_expected_remote {
                return None;
            }
            let sha = verify_open_git_binary_trailing_sha1_and_sha256_sync(
                open_file, len, 32, b"DIRC", false,
            )?;
            if let Some(inv) = local_inv {
                if inv.index_sha256.as_deref() != Some(sha.as_str()) {
                    return None;
                }
            }
            Some(sha)
        }
        ["packed-refs"] => {
            if !config_audit.bound_to_expected_remote || len == 0 {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 4 * 1024 * 1024)?;
            let valid = if let Some(inv) = local_inv {
                verify_clone_packed_refs_bytes(&bytes, inv)
            } else {
                bytes.split(|&b| b == b'\n').all(|line| {
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    if line.is_empty() || line.starts_with(b"#") {
                        return true;
                    }
                    if let Some(rest) = line.strip_prefix(b"^") {
                        return is_hex_oid_slice(rest);
                    }
                    line.iter().position(|&b| b == b' ').is_some_and(|idx| {
                        is_hex_oid_slice(&line[..idx]) && !line[idx + 1..].is_empty()
                    })
                })
            };
            valid.then(|| sha256_bytes_hex(&bytes))
        }
        ["objects", "pack", name] => {
            if !config_audit.bound_to_expected_remote {
                return None;
            }
            // RES-R2-P0-03：禁止任何 tmp_pack_* / tmp_idx_* / tmp_rev_* / multi-pack-index / *.bitmap；
            // 无 manifest 时 `.pack`/`.idx`/`.rev` 主干必须严格属于经本地 `fsck --full --strict` 与成对校验确认的集合
            if let Some(stem) = name.strip_suffix(".pack") {
                if !stem.starts_with("pack-")
                    || local_inv.is_some_and(|inv| !inv.paired_pack_stems.contains(stem))
                {
                    return None;
                }
                verify_open_git_binary_trailing_sha1_and_sha256_sync(
                    open_file, len, 32, b"PACK", true,
                )
            } else if let Some(stem) = name.strip_suffix(".idx") {
                if !stem.starts_with("pack-")
                    || local_inv.is_some_and(|inv| !inv.paired_pack_stems.contains(stem))
                {
                    return None;
                }
                verify_open_git_binary_trailing_sha1_and_sha256_sync(
                    open_file, len, 40, b"\xfftOc", false,
                )
            } else if let Some(stem) = name.strip_suffix(".rev") {
                if !stem.starts_with("pack-")
                    || local_inv.is_some_and(|inv| !inv.paired_pack_stems.contains(stem))
                {
                    return None;
                }
                verify_open_git_binary_trailing_sha1_and_sha256_sync(
                    open_file, len, 32, b"RIDX", false,
                )
            } else {
                None
            }
        }
        ["objects", shard, rest_name]
            if shard.len() == 2
                && is_lowercase_hex_str(shard)
                && matches!(rest_name.len(), 38 | 62)
                && is_lowercase_hex_str(rest_name) =>
        {
            if !config_audit.bound_to_expected_remote || len < 2 {
                return None;
            }
            if let Some(inv) = local_inv {
                let full_oid = format!("{shard}{rest_name}");
                if !inv.verified_reachable_oids.contains(&full_oid) {
                    return None;
                }
            }
            // 松散对象在单流内校验合法 zlib 头部并同步计算整文件 SHA-256
            let mut hasher = Sha256Hasher::new();
            let mut header = [0u8; 2];
            let mut header_len = 0usize;
            let mut buf = [0u8; 16 * 1024];
            let mut total_read = 0u64;
            loop {
                let n = open_file.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                let slice = &buf[..n];
                if header_len < 2 {
                    let take = (2 - header_len).min(n);
                    header[header_len..header_len + take].copy_from_slice(&slice[..take]);
                    header_len += take;
                }
                hasher.update(slice);
                total_read = total_read.saturating_add(n as u64);
                if total_read > len {
                    return None;
                }
            }
            if total_read != len || header_len < 2 || !has_valid_zlib_header(&header) {
                return None;
            }
            Some(hasher.finalize_hex())
        }
        ["refs", ns, rest @ ..]
            if !rest.is_empty()
                && (matches!(*ns, "heads" | "tags")
                    || (*ns == "remotes"
                        && rest.first() == Some(&"origin")
                        && rest.len() >= 2)) =>
        {
            if !config_audit.bound_to_expected_remote {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 512)?;
            let valid = if let Some(inv) = local_inv {
                verify_clone_loose_ref_bytes(rel_components, &bytes, inv)
            } else {
                is_valid_git_ref_bytes(&bytes)
            };
            valid.then(|| sha256_bytes_hex(&bytes))
        }
        ["logs", "HEAD"] => {
            if !config_audit.bound_to_expected_remote {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 4 * 1024 * 1024)?;
            let valid = if let Some(inv) = local_inv {
                inv.head_oid
                    .as_deref()
                    .is_some_and(|oid| verify_clone_reflog_bytes(&bytes, oid, &inv.origin_url))
            } else {
                bytes.split(|&b| b == b'\n').all(|line| {
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    if line.is_empty() {
                        return true;
                    }
                    let mut parts = line.splitn(3, |&b| b == b' ');
                    match (parts.next(), parts.next(), parts.next()) {
                        (Some(old_oid), Some(new_oid), Some(_)) => {
                            is_hex_oid_slice(old_oid) && is_hex_oid_slice(new_oid)
                        }
                        _ => false,
                    }
                })
            };
            valid.then(|| sha256_bytes_hex(&bytes))
        }
        ["logs", "refs", ns, rest @ ..]
            if !rest.is_empty()
                && (matches!(*ns, "heads" | "tags")
                    || (*ns == "remotes"
                        && rest.first() == Some(&"origin")
                        && rest.len() >= 2)) =>
        {
            if !config_audit.bound_to_expected_remote {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 4 * 1024 * 1024)?;
            let valid = if let Some(inv) = local_inv {
                let target_ref = rel_components[1..].join("/");
                inv.verified_refs
                    .get(&target_ref)
                    .is_some_and(|oid| verify_clone_reflog_bytes(&bytes, oid, &inv.origin_url))
            } else {
                bytes.split(|&b| b == b'\n').all(|line| {
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    if line.is_empty() {
                        return true;
                    }
                    let mut parts = line.splitn(3, |&b| b == b' ');
                    match (parts.next(), parts.next(), parts.next()) {
                        (Some(old_oid), Some(new_oid), Some(_)) => {
                            is_hex_oid_slice(old_oid) && is_hex_oid_slice(new_oid)
                        }
                        _ => false,
                    }
                })
            };
            valid.then(|| sha256_bytes_hex(&bytes))
        }
        _ => None,
    }
}
