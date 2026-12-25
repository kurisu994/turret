//! 身份配置写后归属守卫共用底层：父目录/配置版本与安全项核验。

use super::identity_core::IdentitySha256;
use crate::ipc::AppError;
use crate::platform;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::path::{Path, PathBuf};

/// 写前/写后经非跟随校验确认归属于当前仓库 `common_dir` 与 `git_dir` 的完整本地配置目标身份与内容摘要（I-R2-P0-01）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct VerifiedLocalConfigTarget {
    pub(super) common_dir_identity: platform::FileIdentity,
    pub(super) git_dir_identity: platform::FileIdentity,
    pub(super) config_identity: Option<platform::FileIdentity>,
    pub(super) config_sha256: Option<[u8; 32]>,
    pub(super) worktree_config_identity: Option<platform::FileIdentity>,
    pub(super) worktree_config_sha256: Option<[u8; 32]>,
}

/// 沿规范目录收集从根到该目录本体的全部祖先路径及其底层节点身份（拒绝任意祖先为符号链接/重解析点，I-R2-P0-01）
pub(super) fn collect_ancestors_and_dir_identities_sync(
    canonical_dir: &Path,
    operation_id: Option<&str>,
    key_str: Option<&str>,
) -> Result<Vec<(PathBuf, platform::FileIdentity)>, AppError> {
    let attach_op = |mut err: AppError| {
        if let Some(op) = operation_id {
            err.operation_id = Some(op.to_string());
        }
        err.sanitize()
    };

    let mut raw_ancestors: Vec<&Path> = canonical_dir.ancestors().collect();
    raw_ancestors.reverse();
    let mut out = Vec::with_capacity(raw_ancestors.len());
    for anc in raw_ancestors {
        if anc.as_os_str().is_empty() {
            continue;
        }
        let is_reparse = platform::is_symlink_or_reparse_point(anc).unwrap_or(true);
        if is_reparse {
            return Err(attach_op(
                AppError::io_error(format!(
                    "仓库公共目录祖先路径 '{}' 为符号链接或重解析点，拒绝写入本地身份配置",
                    anc.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "common_dir_ancestor_symlink",
                    "ancestorPath": anc.to_string_lossy(),
                    "commonGitDirPath": canonical_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            ));
        }
        let id = platform::symlink_file_identity(anc).map_err(|err| {
            attach_op(
                AppError::io_error(format!(
                    "获取仓库公共目录祖先 '{}' 底层节点身份失败: {err}",
                    anc.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "common_dir_ancestor_identity_unavailable",
                    "ancestorPath": anc.to_string_lossy(),
                    "commonGitDirPath": canonical_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            )
        })?;
        out.push((anc.to_path_buf(), id));
    }
    Ok(out)
}

/// 复核此前钉住的全部祖先目录路径均未变为符号链接/重解析点且底层节点身份完全未漂移（I-R2-P0-01）
pub(super) fn verify_ancestors_unchanged_sync(
    ancestors: &[(PathBuf, platform::FileIdentity)],
    common_dir: &Path,
    operation_id: Option<&str>,
    key_str: Option<&str>,
    is_post_write: bool,
) -> Result<(), AppError> {
    let attach_op = |mut err: AppError| {
        if let Some(op) = operation_id {
            err.operation_id = Some(op.to_string());
        }
        err.sanitize()
    };

    for (anc_path, expected_id) in ancestors {
        let is_reparse = platform::is_symlink_or_reparse_point(anc_path).unwrap_or(true);
        let live_id = platform::symlink_file_identity(anc_path).ok();
        if is_reparse || live_id != Some(*expected_id) {
            let reason = if is_post_write {
                "post_write_common_dir_ancestor_changed"
            } else {
                "common_dir_canonical_mismatch"
            };
            return Err(attach_op(
                AppError::io_error(format!(
                    "仓库公共目录祖先路径 '{}' 底层节点身份或链接状态已发生变更，拒绝采纳配置键 '{}' 写入",
                    anc_path.display(),
                    key_str.unwrap_or("identity")
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": reason,
                    "ancestorPath": anc_path.to_string_lossy(),
                    "commonGitDirPath": common_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            ));
        }
    }
    Ok(())
}

/// 通过已钉住目录句柄零 TOCTOU 读取常规子文件（不跟随符号链接/重解析点）并立即关闭句柄，返回 `(info, bytes)`
#[allow(clippy::too_many_arguments)]
pub(super) fn read_pinned_regular_config_child_sync(
    dir_handle: &platform::PinnedDirectoryHandle,
    dir_path: &Path,
    child_name: &str,
    expected_volume_id: u64,
    require_single_link: bool,
    require_writable: bool,
    operation_id: Option<&str>,
    key_str: Option<&str>,
) -> Result<Option<(platform::RegularFileNoFollowInfo, Vec<u8>)>, AppError> {
    let attach_op = |mut err: AppError| {
        if let Some(op) = operation_id {
            err.operation_id = Some(op.to_string());
        }
        err.sanitize()
    };
    let full_path = dir_path.join(child_name);

    match dir_handle.open_child_regular_file_nofollow(child_name, false) {
        Ok(None) => Ok(None),
        Ok(Some((info, mut file))) => {
            if require_single_link && info.nlink > 1 {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库本地配置文件 '{}' 存在异常硬链接（nlink={}），拒绝写入以防影响仓库外文件",
                        full_path.display(),
                        info.nlink
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_hardlinked",
                        "configPath": full_path.to_string_lossy(),
                        "nlink": info.nlink,
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            if info.identity.volume_id != expected_volume_id {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库本地配置文件 '{}' 所在卷与仓库目录不一致，拒绝写入",
                        full_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_escaped_common_dir",
                        "configPath": full_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            if require_writable && info.readonly {
                let key_label = key_str.unwrap_or("identity");
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库本地配置文件 '{}' 为只读，拒绝更新配置键 '{key_label}'",
                        full_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "readonly_local_config",
                        "configPath": full_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(|err| {
                attach_op(
                    AppError::io_error(format!(
                        "经钉住句柄读取仓库本地配置文件 '{}' 失败: {err}",
                        full_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_metadata_error",
                        "configPath": full_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                )
            })?;
            Ok(Some((info, bytes)))
        }
        Err(open_err) => {
            // 区分符号链接/重解析点与目录/FIFO 等非常规类型，保留精确拒绝原因
            match dir_handle.inspect_child_entry_nofollow(child_name) {
                Ok(Some(platform::PinnedChildEntryInfo::SymlinkOrReparse)) => Err(attach_op(
                    AppError::io_error(format!(
                        "仓库本地配置文件 '{}' 是符号链接或重解析点，拒绝写入以防修改仓库外配置",
                        full_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_symlink",
                        "configPath": full_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                )),
                Ok(Some(platform::PinnedChildEntryInfo::OtherFileType)) => Err(attach_op(
                    AppError::io_error(format!(
                        "仓库本地配置文件 '{}' 不是普通文件，拒绝写入",
                        full_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_invalid_file_type",
                        "configPath": full_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                )),
                _ => Err(attach_op(
                    AppError::io_error(format!(
                        "经钉住句柄打开仓库本地配置文件 '{}' 失败: {open_err}",
                        full_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_metadata_error",
                        "configPath": full_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                )),
            }
        }
    }
}

/// 基于已钉住句柄直接读取的 `config` 与 `config.worktree` 身份及原始字节计算与 `compute_identity_config_version_async` 字节等价的 `configVersion`
pub(super) fn compute_config_version_from_pinned_parts(
    write_epoch: u64,
    common_cfg: Option<&(platform::RegularFileNoFollowInfo, Vec<u8>)>,
    worktree_cfg: Option<&(platform::RegularFileNoFollowInfo, Vec<u8>)>,
) -> String {
    let mut hasher = IdentitySha256::new();
    hasher.update(b"turret-repo-identity-config-v1\0");
    hasher.update(b"write-epoch\0");
    hasher.update(&write_epoch.to_be_bytes());

    for (label, part) in [
        (b"\0common-config\0".as_slice(), common_cfg),
        (b"\0worktree-config\0".as_slice(), worktree_cfg),
    ] {
        hasher.update(label);
        if let Some((info, bytes)) = part {
            let identity = info.identity;
            hasher.update(b"P\0ID\0");
            hasher.update(&identity.volume_id.to_be_bytes());
            hasher.update(&identity.file_id_high.to_be_bytes());
            hasher.update(&identity.file_id_low.to_be_bytes());
            hasher.update(&(bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        } else {
            hasher.update(b"M\0");
        }
    }

    format!("cfg-v1-sha256:{}", hasher.finalize_hex())
}

/// 辅助校验关联工作树 `git_dir` 及其潜在配置与锁路径不存在符号链接或 Windows 重解析点
pub(super) fn verify_git_dir_config_entries_safe_sync(
    git_dir: &Path,
    common_dir: &Path,
    operation_id: Option<&str>,
    key_str: Option<&str>,
) -> Result<(), AppError> {
    if git_dir == common_dir {
        return Ok(());
    }
    let attach_op = |mut err: AppError| {
        if let Some(op) = operation_id {
            err.operation_id = Some(op.to_string());
        }
        err.sanitize()
    };

    let gd_meta = fs::symlink_metadata(git_dir).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "校验工作树 Git 目录 '{}' 元数据失败: {err}",
                git_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "git_dir_metadata_error",
                "gitDirPath": git_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    let gd_is_reparse = platform::is_symlink_or_reparse_point(git_dir).unwrap_or(true);
    if gd_is_reparse || !gd_meta.file_type().is_dir() {
        return Err(attach_op(
            AppError::io_error(format!(
                "工作树 Git 目录 '{}' 为符号链接/重解析点或非目录，拒绝写入本地身份配置",
                git_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "git_dir_not_regular_dir",
                "gitDirPath": git_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }
    let canonical_gd = fs::canonicalize(git_dir).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "规范化工作树 Git 目录 '{}' 失败: {err}",
                git_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "git_dir_canonicalize_error",
                "gitDirPath": git_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    if canonical_gd != git_dir {
        return Err(attach_op(
            AppError::io_error(format!(
                "工作树 Git 目录 '{}' 规范路径已发生偏移（实际 '{}'），拒绝写入本地身份配置",
                git_dir.display(),
                canonical_gd.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "git_dir_canonical_mismatch",
                "gitDirPath": git_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }

    for name in [
        "config",
        "config.lock",
        "config.worktree",
        "config.worktree.lock",
    ] {
        let candidate = git_dir.join(name);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {
                if platform::is_symlink_or_reparse_point(&candidate).unwrap_or(true) {
                    let reason = if name.ends_with(".lock") {
                        "local_config_lock_symlink"
                    } else {
                        "local_config_symlink"
                    };
                    return Err(attach_op(
                        AppError::io_error(format!(
                            "工作树配置文件 '{}' 为符号链接或重解析点，拒绝写入以防越界修改",
                            candidate.display()
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": reason,
                            "configPath": candidate.to_string_lossy(),
                            "gitConfigKey": key_str,
                        })),
                    ));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "检查工作树配置文件 '{}' 元数据失败: {err}",
                        candidate.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_metadata_error",
                        "configPath": candidate.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
        }
    }

    Ok(())
}
