//! 中断克隆遗留暂存仓库探测与递归内容快照。

use super::clone_crypto::{sha256_bytes_hex, Sha256Hasher};
use super::clone_git_files::{
    has_valid_zlib_header, is_valid_git_ref_bytes, read_open_file_bounded_exact_sync,
    verify_open_git_binary_trailing_sha1_and_sha256_sync,
};
use super::clone_inventory::CloneGitConfigAudit;
use super::clone_manifest::{
    is_lowercase_hex_str, ManifestEntryKind, ManifestEntrySnapshot, TrackedIndexBlob,
};
use super::clone_staging::CloneStagingContext;
use super::ignored_tree_check::is_valid_git_oid_hex;
use super::stage_state::insert_parent_dir_prefixes;
use crate::platform;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 解析 `git ls-files -s -z` 输出为精确索引 `(mode, oid)` 映射（拒绝任何冲突 stage != 0 或 gitlink）
// git ls-files -s -z 解析结果：精确索引 (mode, oid) 映射与已跟踪目录前缀集合
type CloneTrackedIndexBlobs = (HashMap<Vec<u8>, TrackedIndexBlob>, HashSet<Vec<u8>>);

pub(super) fn parse_clone_tracked_index_blobs_z(stdout: &[u8]) -> Option<CloneTrackedIndexBlobs> {
    let mut tracked_files: HashMap<Vec<u8>, TrackedIndexBlob> = HashMap::new();
    let mut tracked_dir_prefixes: HashSet<Vec<u8>> = HashSet::new();

    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let tab_idx = record.iter().position(|&b| b == b'\t')?;
        let meta = &record[..tab_idx];
        let raw_path = &record[tab_idx + 1..];
        if raw_path.is_empty() {
            return None;
        }
        let mut meta_parts = meta.split(|&b| b == b' ');
        let mode_bytes = meta_parts.next()?;
        let oid_bytes = meta_parts.next()?;
        let stage_bytes = meta_parts.next()?;
        if meta_parts.next().is_some() || stage_bytes != b"0" {
            return None;
        }
        let mode_str = std::str::from_utf8(mode_bytes).ok()?;
        let mode = u32::from_str_radix(mode_str, 8).ok()?;
        if mode == 0o160000 {
            return None;
        }
        let oid_str = std::str::from_utf8(oid_bytes).ok()?;
        if !matches!(oid_str.len(), 40 | 64) || !oid_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        insert_parent_dir_prefixes(raw_path, &mut tracked_dir_prefixes);
        tracked_files.insert(
            raw_path.to_vec(),
            TrackedIndexBlob {
                mode,
                oid: oid_str.to_ascii_lowercase(),
            },
        );
    }

    Some((tracked_files, tracked_dir_prefixes))
}

/// 校验 Git `mkstemp` 生成的 6 字符随机后缀（仅用于活跃中断会话实时快照，绝不用于静态 `GitStartedNoManifest`）
fn is_six_char_git_mkstemp_suffix(suffix: &str) -> bool {
    suffix.len() == 6
        && suffix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 校验中断 `index-pack` 写出的部分 `tmp_pack_XXXXXX` 前缀（兼容 0 字节刚创建、12 字节 PACK v2/v3 头部、以及首个 pack 对象头 + zlib 压缩流头部）
fn is_valid_partial_pack_prefix(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    if bytes.len() < 4 {
        return b"PACK".starts_with(bytes);
    }
    if &bytes[0..4] != b"PACK" {
        return false;
    }
    if bytes.len() < 8 {
        return bytes[4..bytes.len().min(7)].iter().all(|&b| b == 0);
    }
    let version = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if !matches!(version, 2 | 3) {
        return false;
    }
    if bytes.len() < 12 {
        return true;
    }
    let num_objects = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if num_objects == 0 {
        return false;
    }
    if bytes.len() == 12 {
        return true;
    }
    let b0 = bytes[12];
    let obj_type = (b0 >> 4) & 0x07;
    if !matches!(obj_type, 1..=4 | 6 | 7) {
        return false;
    }
    let mut pos = 13usize;
    let mut c = b0;
    let mut varint_steps = 0usize;
    while (c & 0x80) != 0 {
        if pos >= bytes.len() {
            return true;
        }
        varint_steps += 1;
        if varint_steps > 10 {
            return false;
        }
        c = bytes[pos];
        pos += 1;
    }
    if obj_type == 6 {
        // OFS_DELTA 负偏移变长编码
        let mut ofs_steps = 0usize;
        loop {
            if pos >= bytes.len() {
                return true;
            }
            let b = bytes[pos];
            pos += 1;
            ofs_steps += 1;
            if ofs_steps > 10 {
                return false;
            }
            if (b & 0x80) == 0 {
                break;
            }
        }
    } else if obj_type == 7 {
        // REF_DELTA 基对象 20 字节 OID
        if pos + 20 > bytes.len() {
            return true;
        }
        pos += 20;
    }
    if pos + 2 <= bytes.len() {
        return has_valid_zlib_header(&bytes[pos..pos + 2]);
    }
    true
}

/// 校验活跃中断会话无引用阶段允许出现的 `.git` 骨架与传输临时目录白名单
fn is_allowed_interrupted_unborn_git_dir(rel_components: &[&str]) -> bool {
    match rel_components {
        ["branches"]
        | ["hooks"]
        | ["info"]
        | ["objects"]
        | ["refs"]
        | ["logs"]
        | ["objects", "info"]
        | ["objects", "pack"]
        | ["refs", "heads"]
        | ["refs", "tags"]
        | ["refs", "remotes"]
        | ["refs", "remotes", "origin"]
        | ["logs", "refs"]
        | ["logs", "refs", "heads"]
        | ["logs", "refs", "tags"]
        | ["logs", "refs", "remotes"]
        | ["logs", "refs", "remotes", "origin"] => true,
        ["objects", shard] if shard.len() == 2 && is_lowercase_hex_str(shard) => true,
        ["objects", inc] => inc
            .strip_prefix("incoming-")
            .is_some_and(is_six_char_git_mkstemp_suffix),
        ["objects", inc, "pack"] => inc
            .strip_prefix("incoming-")
            .is_some_and(is_six_char_git_mkstemp_suffix),
        ["objects", inc, shard] => {
            inc.strip_prefix("incoming-")
                .is_some_and(is_six_char_git_mkstemp_suffix)
                && shard.len() == 2
                && is_lowercase_hex_str(shard)
        }
        _ => false,
    }
}

/// 在单一已打开受保护句柄上流式读取前 `prefix_cap` 字节与完整 SHA-256（验证总字节数严格等于 `expected_len`）
fn stream_prefix_and_sha256_sync(
    open_file: &mut fs::File,
    expected_len: u64,
    prefix_cap: usize,
) -> Option<(Vec<u8>, String)> {
    let mut prefix = Vec::with_capacity(prefix_cap.min(expected_len as usize));
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total_read = 0u64;
    loop {
        let n = open_file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        let slice = &buf[..n];
        if prefix.len() < prefix_cap {
            let take = (prefix_cap - prefix.len()).min(n);
            prefix.extend_from_slice(&slice[..take]);
        }
        hasher.update(slice);
        total_read = total_read.saturating_add(n as u64);
        if total_read > expected_len {
            return None;
        }
    }
    if total_read != expected_len {
        return None;
    }
    Some((prefix, hasher.finalize_hex()))
}

/// 活跃中断会话无引用阶段单流校验单个 `.git` 文件并产出 SHA-256（仅覆盖初始化/Receiving/Resolving 中断与 `remove_junk_on_signal` 残骸）：
/// 支持模板文件、标准 `config`、`HEAD`、`index-pack` 临时/完整 pack 文件，以及 `unpack-objects` 写出的松散对象与 `tmp_obj_XXXXXX`。
fn verify_open_interrupted_unborn_git_file_and_sha256_sync(
    rel_components: &[&str],
    open_file: &mut fs::File,
    len: u64,
    nlink: u64,
    template_hashes: Option<&HashMap<String, String>>,
    config_audit: &CloneGitConfigAudit,
) -> Option<String> {
    if nlink != 1
        || rel_components
            .last()
            .is_some_and(|leaf| leaf.ends_with(".lock"))
    {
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
        ["config"] => {
            if !config_audit.config_valid {
                return None;
            }
            if config_audit.observed_remote_url.is_some() && !config_audit.bound_to_expected_remote
            {
                return None;
            }
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 128 * 1024)?;
            let sha = sha256_bytes_hex(&bytes);
            if config_audit.config_sha256.as_deref() != Some(sha.as_str()) {
                return None;
            }
            Some(sha)
        }
        ["HEAD"] => {
            let bytes = read_open_file_bounded_exact_sync(open_file, len, 512)?;
            is_valid_git_ref_bytes(&bytes).then(|| sha256_bytes_hex(&bytes))
        }
        ["objects", "pack", name] | ["objects", _, "pack", name]
            if rel_components.len() == 3
                || rel_components[1]
                    .strip_prefix("incoming-")
                    .is_some_and(is_six_char_git_mkstemp_suffix) =>
        {
            if let Some(sfx) = name.strip_prefix("tmp_pack_") {
                if !is_six_char_git_mkstemp_suffix(sfx) {
                    return None;
                }
                let (prefix, sha) = stream_prefix_and_sha256_sync(open_file, len, 128)?;
                is_valid_partial_pack_prefix(&prefix).then_some(sha)
            } else if let Some(sfx) = name.strip_prefix("tmp_idx_") {
                if !is_six_char_git_mkstemp_suffix(sfx) {
                    return None;
                }
                let (prefix, sha) = stream_prefix_and_sha256_sync(open_file, len, 8)?;
                let valid = prefix.is_empty() || b"\xfftOc\x00\x00\x00\x02".starts_with(&prefix);
                valid.then_some(sha)
            } else if let Some(sfx) = name.strip_prefix("tmp_rev_") {
                if !is_six_char_git_mkstemp_suffix(sfx) {
                    return None;
                }
                let (prefix, sha) = stream_prefix_and_sha256_sync(open_file, len, 8)?;
                let valid = prefix.is_empty() || b"RIDX\x00\x00\x00\x01".starts_with(&prefix);
                valid.then_some(sha)
            } else if let Some(stem) = name.strip_suffix(".pack") {
                let hex = stem.strip_prefix("pack-")?;
                if !is_valid_git_oid_hex(hex) {
                    return None;
                }
                verify_open_git_binary_trailing_sha1_and_sha256_sync(
                    open_file, len, 32, b"PACK", true,
                )
            } else if let Some(stem) = name.strip_suffix(".idx") {
                let hex = stem.strip_prefix("pack-")?;
                if !is_valid_git_oid_hex(hex) {
                    return None;
                }
                verify_open_git_binary_trailing_sha1_and_sha256_sync(
                    open_file, len, 40, b"\xfftOc", false,
                )
            } else if let Some(stem) = name.strip_suffix(".rev") {
                let hex = stem.strip_prefix("pack-")?;
                if !is_valid_git_oid_hex(hex) {
                    return None;
                }
                verify_open_git_binary_trailing_sha1_and_sha256_sync(
                    open_file, len, 32, b"RIDX", false,
                )
            } else {
                None
            }
        }
        ["objects", shard, name] | ["objects", _, shard, name]
            if shard.len() == 2
                && is_lowercase_hex_str(shard)
                && (rel_components.len() == 3
                    || rel_components[1]
                        .strip_prefix("incoming-")
                        .is_some_and(is_six_char_git_mkstemp_suffix)) =>
        {
            if let Some(sfx) = name.strip_prefix("tmp_obj_") {
                if !is_six_char_git_mkstemp_suffix(sfx) {
                    return None;
                }
                let (prefix, sha) = stream_prefix_and_sha256_sync(open_file, len, 2)?;
                let valid = prefix.is_empty()
                    || (prefix.len() == 1 && (prefix[0] & 0x0f) == 8)
                    || has_valid_zlib_header(&prefix);
                valid.then_some(sha)
            } else if matches!(name.len(), 38 | 62) && is_lowercase_hex_str(name) {
                if len < 2 {
                    return None;
                }
                let (prefix, sha) = stream_prefix_and_sha256_sync(open_file, len, 2)?;
                has_valid_zlib_header(&prefix).then_some(sha)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// 递归单流审计并冻结活跃中断会话的无引用 `repo/.git` 现场为 `StagingContentManifest`
#[allow(clippy::too_many_arguments)]
pub(super) fn capture_interrupted_unborn_git_dir_recursive_sync(
    staging_root: &Path,
    dir: &Path,
    expected_dir_identity: platform::FileIdentity,
    rel_components: &mut Vec<String>,
    template_hashes: Option<&HashMap<String, String>>,
    config_audit: &CloneGitConfigAudit,
    entries_out: &mut HashMap<PathBuf, ManifestEntrySnapshot>,
) -> bool {
    let Ok(dir_pin) = platform::open_pinned_directory_nofollow(dir) else {
        return false;
    };
    if dir_pin.identity() != expected_dir_identity {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry_res in entries {
        let Ok(entry) = entry_res else {
            return false;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
        let name_os = entry.file_name();
        let Some(name_str) = name_os.to_str().map(ToString::to_string) else {
            return false;
        };
        let Ok(identity) = platform::symlink_file_identity(&path) else {
            return false;
        };
        let Ok(rel_from_staging) = path.strip_prefix(staging_root) else {
            return false;
        };

        rel_components.push(name_str);
        let rel_refs: Vec<&str> = rel_components.iter().map(String::as_str).collect();
        let ok = if meta.is_dir() {
            is_allowed_interrupted_unborn_git_dir(&rel_refs) && {
                entries_out.insert(
                    rel_from_staging.to_path_buf(),
                    ManifestEntrySnapshot {
                        kind: ManifestEntryKind::Dir,
                        identity,
                        len: 0,
                        sha256: None,
                    },
                );
                capture_interrupted_unborn_git_dir_recursive_sync(
                    staging_root,
                    &path,
                    identity,
                    rel_components,
                    template_hashes,
                    config_audit,
                    entries_out,
                )
            }
        } else if meta.is_file() {
            match dir_pin.open_child_regular_file_nofollow_os(&name_os, false) {
                Ok(Some((reg_info, mut open_file))) => {
                    let Ok(open_meta) = open_file.metadata() else {
                        rel_components.pop();
                        return false;
                    };
                    let len = open_meta.len();
                    if reg_info.identity != identity || !open_meta.is_file() {
                        false
                    } else if let Some(sha) =
                        verify_open_interrupted_unborn_git_file_and_sha256_sync(
                            &rel_refs,
                            &mut open_file,
                            len,
                            reg_info.nlink,
                            template_hashes,
                            config_audit,
                        )
                    {
                        if platform::symlink_file_identity(&path).ok() == Some(identity) {
                            entries_out.insert(
                                rel_from_staging.to_path_buf(),
                                ManifestEntrySnapshot {
                                    kind: ManifestEntryKind::File,
                                    identity,
                                    len,
                                    sha256: Some(sha),
                                },
                            );
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
                _ => false,
            }
        } else {
            false
        };
        rel_components.pop();
        if !ok {
            return false;
        }
    }
    true
}

/// 仅检查 `repo/.git` 内是否已落盘任何引用/日志/索引文件或非法符号链接（用于活跃中断会话分流）
pub(super) enum InterruptedGitProbeKind {
    EmptyRepoOnly,
    UnbornDotGit { has_config: bool },
    RefOrWorktreePresent,
    InvalidOrForeign,
}

pub(super) fn probe_interrupted_staging_repo_kind_sync(
    ctx: &CloneStagingContext,
) -> InterruptedGitProbeKind {
    let Ok(repo_entries) = fs::read_dir(&ctx.clone_work_dir) else {
        return InterruptedGitProbeKind::InvalidOrForeign;
    };
    let mut saw_dotgit = false;
    let mut saw_non_git = false;
    for entry_res in repo_entries {
        let Ok(entry) = entry_res else {
            return InterruptedGitProbeKind::InvalidOrForeign;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return InterruptedGitProbeKind::InvalidOrForeign;
        };
        if entry.file_name() == OsStr::new(".git") {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return InterruptedGitProbeKind::InvalidOrForeign;
            }
            saw_dotgit = true;
        } else {
            saw_non_git = true;
        }
    }
    if !saw_dotgit && !saw_non_git {
        return InterruptedGitProbeKind::EmptyRepoOnly;
    }
    if saw_non_git {
        return if saw_dotgit {
            InterruptedGitProbeKind::RefOrWorktreePresent
        } else {
            InterruptedGitProbeKind::InvalidOrForeign
        };
    }

    let dot_git = ctx.clone_work_dir.join(".git");
    let mut stack: Vec<(PathBuf, Vec<String>)> = vec![(dot_git, Vec::new())];
    let mut has_config = false;
    while let Some((dir, rel_parts)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return InterruptedGitProbeKind::InvalidOrForeign;
        };
        for entry_res in entries {
            let Ok(entry) = entry_res else {
                return InterruptedGitProbeKind::InvalidOrForeign;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                return InterruptedGitProbeKind::InvalidOrForeign;
            };
            if meta.file_type().is_symlink() {
                return InterruptedGitProbeKind::InvalidOrForeign;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                return InterruptedGitProbeKind::InvalidOrForeign;
            };
            let mut next_parts = rel_parts.clone();
            next_parts.push(name);
            if meta.is_dir() {
                stack.push((path, next_parts));
            } else if meta.is_file() {
                let first = next_parts.first().map(String::as_str);
                if next_parts.len() == 1 && first == Some("config") {
                    has_config = true;
                } else if matches!(first, Some("refs" | "logs" | "packed-refs" | "index")) {
                    return InterruptedGitProbeKind::RefOrWorktreePresent;
                }
            } else {
                return InterruptedGitProbeKind::InvalidOrForeign;
            }
        }
    }
    InterruptedGitProbeKind::UnbornDotGit { has_config }
}
