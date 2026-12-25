//! 全新克隆 `.git` 目录递归白名单审计与有效清单核验。

use super::clone_git_files::verify_open_clone_git_file_and_sha256_sync;
use super::clone_inventory::{CloneGitConfigAudit, LocalTrustedCloneInventory};
use super::clone_manifest::{
    is_lowercase_hex_str, AuditedStagingDeletePlan, AuditedStagingDir, AuditedStagingFile,
    ManifestEntryKind, StagingContentManifest,
};
use crate::platform;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// 严格白名单校验全新 `git clone` 允许出现在 `repo/.git` 内的目录与文件（RES-R2-P0-03 / NARROW-P0-05）：
/// 彻底拒绝 `*.lock`、`tmp_pack_*`、`tmp_idx_*`、`tmp_rev_*`、`tmp_obj_*`、`incoming-*`、
/// `FETCH_HEAD`、`info/refs`、`shallow`、`commit-graph*`、`multi-pack-index`、`*.bitmap`、`reftable/*` 与任意外来文件。
fn is_allowed_fresh_clone_git_metadata_entry(rel_components: &[&str], is_dir: bool) -> bool {
    if rel_components.is_empty() {
        return false;
    }
    if is_dir {
        return match rel_components {
            ["branches"]
            | ["hooks"]
            | ["info"]
            | ["objects"]
            | ["refs"]
            | ["logs"]
            | ["objects", "info"]
            | ["objects", "pack"] => true,
            ["objects", shard] => shard.len() == 2 && is_lowercase_hex_str(shard),
            ["refs", "heads", ..] | ["refs", "tags", ..] => true,
            ["refs", "remotes"] => true,
            ["refs", "remotes", "origin", ..] => true,
            ["logs", "refs"] => true,
            ["logs", "refs", "heads", ..] | ["logs", "refs", "tags", ..] => true,
            ["logs", "refs", "remotes"] => true,
            ["logs", "refs", "remotes", "origin", ..] => true,
            _ => false,
        };
    }

    if rel_components
        .last()
        .is_some_and(|leaf| leaf.ends_with(".lock"))
    {
        return false;
    }

    match rel_components {
        [name] => matches!(
            *name,
            "HEAD" | "config" | "description" | "index" | "packed-refs"
        ),
        ["hooks", name] => name.ends_with(".sample"),
        ["info", name] => matches!(*name, "exclude" | "attributes"),
        ["objects", "pack", name] => {
            name.starts_with("pack-")
                && (name.ends_with(".pack") || name.ends_with(".idx") || name.ends_with(".rev"))
        }
        ["objects", shard, name] if shard.len() == 2 && is_lowercase_hex_str(shard) => {
            (name.len() == 38 || name.len() == 62) && is_lowercase_hex_str(name)
        }
        ["refs", ns, rest @ ..]
            if !rest.is_empty()
                && (matches!(*ns, "heads" | "tags")
                    || (*ns == "remotes"
                        && rest.first() == Some(&"origin")
                        && rest.len() >= 2)) =>
        {
            true
        }
        ["logs", "HEAD"] => true,
        ["logs", "refs", ns, rest @ ..]
            if !rest.is_empty()
                && (matches!(*ns, "heads" | "tags")
                    || (*ns == "remotes"
                        && rest.first() == Some(&"origin")
                        && rest.len() >= 2)) =>
        {
            true
        }
        _ => false,
    }
}

/// 核验单个暂存目录项是否命中可信内容清单或具备独立可信本地归属证据（RES-R2-P0-03 / NARROW-P0-05）：
/// - 存在 `StagingContentManifest` 时，逐条目严格匹配 `(kind, identity, len, sha256)`；
/// - 无 `StagingContentManifest` 时，绝不再按 `inventory.is_some()` 泛放行，必须同时持有 `LocalTrustedCloneInventory`
///   且调用方对该具体条目给出独立核验通过的 `evidenced_by_local_inv == true`。
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_entry_against_effective_inventory(
    staging_root: &Path,
    path: &Path,
    kind: ManifestEntryKind,
    identity: platform::FileIdentity,
    len: u64,
    precomputed_sha256: Option<&str>,
    manifest: Option<&StagingContentManifest>,
    local_inventory: Option<&LocalTrustedCloneInventory>,
    evidenced_by_local_inv: bool,
) -> bool {
    let Some(manifest) = manifest else {
        return local_inventory.is_some() && evidenced_by_local_inv;
    };
    let Ok(rel) = path.strip_prefix(staging_root) else {
        return false;
    };
    let Some(expected) = manifest.entries.get(rel) else {
        return false;
    };
    if expected.kind != kind || expected.identity != identity || expected.len != len {
        return false;
    }
    match kind {
        ManifestEntryKind::Dir => true,
        ManifestEntryKind::File | ManifestEntryKind::Symlink => {
            precomputed_sha256.is_some_and(|sha| expected.sha256.as_deref() == Some(sha))
        }
    }
}

/// 判断 `.git` 内目录在无原始清单模式下是否具备独立本地归属证据
fn is_git_dir_entry_evidenced_by_local_inventory(
    rel_components: &[&str],
    inv: &LocalTrustedCloneInventory,
) -> bool {
    match rel_components {
        ["objects", "info"] | ["objects", "pack"] => true,
        ["objects", shard] => {
            shard.len() == 2
                && is_lowercase_hex_str(shard)
                && inv.reachable_object_shards.contains(*shard)
        }
        _ => is_allowed_fresh_clone_git_metadata_entry(rel_components, true),
    }
}

/// 递归审计 `repo/.git` 管理目录：基于已钉住目录句柄单次受保护打开每个文件，在单流内同步完成内容归属核验与 SHA-256 基线建立（RES-R2-P0-03）
#[allow(clippy::too_many_arguments)]
pub(super) fn audit_clone_git_dir_recursive_sync(
    staging_root: &Path,
    dir: &Path,
    expected_dir_identity: platform::FileIdentity,
    rel_components: &mut Vec<String>,
    depth: usize,
    manifest: Option<&StagingContentManifest>,
    template_hashes: Option<&HashMap<String, String>>,
    config_audit: &CloneGitConfigAudit,
    plan: &mut AuditedStagingDeletePlan,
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
    let local_inv = config_audit.local_inventory.as_ref();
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

        rel_components.push(name_str);
        let rel_refs: Vec<&str> = rel_components.iter().map(String::as_str).collect();
        let ok = if meta.is_dir() {
            let dir_evidenced = local_inv
                .is_some_and(|inv| is_git_dir_entry_evidenced_by_local_inventory(&rel_refs, inv));
            is_allowed_fresh_clone_git_metadata_entry(&rel_refs, true)
                && verify_entry_against_effective_inventory(
                    staging_root,
                    &path,
                    ManifestEntryKind::Dir,
                    identity,
                    0,
                    None,
                    manifest,
                    local_inv,
                    dir_evidenced,
                )
                && {
                    plan.dirs.push(AuditedStagingDir {
                        path: path.clone(),
                        identity,
                        depth,
                    });
                    audit_clone_git_dir_recursive_sync(
                        staging_root,
                        &path,
                        identity,
                        rel_components,
                        depth + 1,
                        manifest,
                        template_hashes,
                        config_audit,
                        plan,
                    )
                }
        } else if meta.is_file() {
            is_allowed_fresh_clone_git_metadata_entry(&rel_refs, false)
                && match dir_pin.open_child_regular_file_nofollow_os(&name_os, false) {
                    Ok(Some((reg_info, mut open_file))) => {
                        let Ok(open_meta) = open_file.metadata() else {
                            rel_components.pop();
                            return false;
                        };
                        let len = open_meta.len();
                        let allow_hardlink =
                            rel_refs.first().copied() == Some("objects") && reg_info.nlink >= 1;
                        if reg_info.identity != identity
                            || !open_meta.is_file()
                            || (!allow_hardlink && reg_info.nlink != 1)
                        {
                            false
                        } else if let Some(actual_sha256) =
                            verify_open_clone_git_file_and_sha256_sync(
                                &rel_refs,
                                &mut open_file,
                                len,
                                template_hashes,
                                config_audit,
                                manifest,
                            )
                        {
                            // verify_open_clone_git_file_and_sha256_sync 已对该具体文件完成基于 local_inv/template_hashes 的独立逐条目验证
                            let inv_ok = verify_entry_against_effective_inventory(
                                staging_root,
                                &path,
                                ManifestEntryKind::File,
                                identity,
                                len,
                                Some(&actual_sha256),
                                manifest,
                                local_inv,
                                local_inv.is_some(),
                            );
                            let id_stable =
                                platform::symlink_file_identity(&path).ok() == Some(identity);
                            if inv_ok && id_stable {
                                plan.files.push(AuditedStagingFile {
                                    path: path.clone(),
                                    identity,
                                    expected_len: len,
                                    is_symlink: false,
                                    expected_sha256: actual_sha256,
                                });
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
