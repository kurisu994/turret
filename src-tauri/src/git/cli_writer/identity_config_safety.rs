//! 本地 Git 配置文件符号链接与安全路径校验。

use super::identity_config_guard::{
    collect_ancestors_and_dir_identities_sync, read_pinned_regular_config_child_sync,
    verify_git_dir_config_entries_safe_sync, VerifiedLocalConfigTarget,
};
use super::identity_core::sha256_bytes_32;
use crate::ipc::{AppError, RepoIdentityGitConfigKey};
use crate::platform;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 写前严格核验 `<common_dir>/config` 及锁文件自身（经平台适配层绝不跟随符号链接与 Windows 任意重解析点）：
/// - 拒绝 `common_dir` / `git_dir` 非规范目录或重解析点、`config.lock` 为符号链接/重解析点或非普通文件、`config` 为符号链接/重解析点/非常规文件/规范路径与父目录身份越出 `common_dir`；
/// - 使用 `platform::open_regular_file_identity_nofollow` 做句柄级常规文件身份绑定校验；
/// - 当 `require_writable == true` 时额外拒绝只读属性，防止 POSIX 上 `git config` 借 lockfile+rename 绕过用户显式只读保护。
pub(super) fn verify_local_config_file_safe_sync(
    git_dir: &Path,
    common_dir: &Path,
    operation_id: Option<&str>,
    key: Option<RepoIdentityGitConfigKey>,
    require_writable: bool,
) -> Result<VerifiedLocalConfigTarget, AppError> {
    let key_str = key.map(|k| k.as_str());
    let attach_op = |mut err: AppError| {
        if let Some(op) = operation_id {
            err.operation_id = Some(op.to_string());
        }
        err.sanitize()
    };

    let common_meta = fs::symlink_metadata(common_dir).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "校验仓库公共 Git 目录 '{}' 元数据失败: {err}",
                common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "common_dir_metadata_error",
                "commonGitDirPath": common_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    let common_is_reparse = platform::is_symlink_or_reparse_point(common_dir).unwrap_or(true);
    if common_is_reparse || !common_meta.file_type().is_dir() {
        return Err(attach_op(
            AppError::io_error(format!(
                "仓库公共 Git 目录 '{}' 为符号链接/重解析点或非目录，拒绝写入本地身份配置",
                common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "common_dir_not_regular_dir",
                "commonGitDirPath": common_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }
    let common_dir_identity = platform::symlink_file_identity(common_dir).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "获取仓库公共 Git 目录 '{}' 底层节点身份失败: {err}",
                common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "common_dir_identity_unavailable",
                "commonGitDirPath": common_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    let canonical_common_dir = fs::canonicalize(common_dir).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "规范化仓库公共 Git 目录 '{}' 失败: {err}",
                common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "common_dir_canonicalize_error",
                "commonGitDirPath": common_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    let canon_common_identity =
        platform::symlink_file_identity(&canonical_common_dir).map_err(|err| {
            attach_op(
                AppError::io_error(format!(
                    "核验规范仓库公共 Git 目录 '{}' 身份失败: {err}",
                    canonical_common_dir.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "common_dir_identity_unavailable",
                    "commonGitDirPath": common_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            )
        })?;
    if canonical_common_dir != common_dir || canon_common_identity != common_dir_identity {
        return Err(attach_op(
            AppError::io_error(format!(
                "仓库公共 Git 目录 '{}' 规范路径或底层节点已发生偏移（实际 '{}'），拒绝写入本地身份配置",
                common_dir.display(),
                canonical_common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "common_dir_canonical_mismatch",
                "commonGitDirPath": common_dir.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }

    verify_git_dir_config_entries_safe_sync(git_dir, common_dir, operation_id, key_str)?;

    // 禁止跟随已存在的符号链接/重解析点、硬链接或非普通文件 `config.lock`（绝不删除外部普通锁文件）
    let config_lock_path = common_dir.join("config.lock");
    match fs::symlink_metadata(&config_lock_path) {
        Ok(lock_meta) => {
            if platform::is_symlink_or_reparse_point(&config_lock_path).unwrap_or(true) {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库配置锁文件 '{}' 为符号链接或重解析点，拒绝写入本地身份配置以防越界修改",
                        config_lock_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_lock_symlink",
                        "lockPath": config_lock_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            if !lock_meta.file_type().is_file() {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库配置锁文件 '{}' 不是普通文件，拒绝写入本地身份配置",
                        config_lock_path.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_lock_invalid_type",
                        "lockPath": config_lock_path.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            let lock_info =
                platform::inspect_regular_file_nofollow(&config_lock_path).map_err(|err| {
                    attach_op(
                        AppError::io_error(format!(
                            "句柄级校验仓库配置锁文件 '{}' 失败: {err}",
                            config_lock_path.display()
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "local_config_lock_metadata_error",
                            "lockPath": config_lock_path.to_string_lossy(),
                            "gitConfigKey": key_str,
                        })),
                    )
                })?;
            if lock_info.nlink > 1 {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库配置锁文件 '{}' 存在异常硬链接（nlink={}），拒绝写入以防越界修改",
                        config_lock_path.display(),
                        lock_info.nlink
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_lock_hardlinked",
                        "lockPath": config_lock_path.to_string_lossy(),
                        "nlink": lock_info.nlink,
                        "gitConfigKey": key_str,
                    })),
                ));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(attach_op(
                AppError::io_error(format!(
                    "检查仓库配置锁文件 '{}' 元数据失败: {err}",
                    config_lock_path.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "local_config_lock_metadata_error",
                    "lockPath": config_lock_path.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            ));
        }
    }

    let git_dir_identity = if git_dir == common_dir {
        common_dir_identity
    } else {
        platform::symlink_file_identity(git_dir).map_err(|err| {
            attach_op(
                AppError::io_error(format!(
                    "获取工作树 Git 目录 '{}' 底层节点身份失败: {err}",
                    git_dir.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "git_dir_metadata_error",
                    "gitDirPath": git_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            )
        })?
    };

    let _ancestors = collect_ancestors_and_dir_identities_sync(common_dir, operation_id, key_str)?;

    // 经钉住的 git_dir（或 common_dir）读取可选 config.worktree 身份与内容摘要
    let (worktree_config_identity, worktree_config_sha256) = {
        let wt_dir_handle = platform::open_pinned_directory_nofollow(git_dir).map_err(|err| {
            attach_op(
                AppError::io_error(format!(
                    "打开工作树 Git 目录 '{}' 句柄以校验 config.worktree 失败: {err}",
                    git_dir.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "git_dir_pin_failed",
                    "gitDirPath": git_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            )
        })?;
        match read_pinned_regular_config_child_sync(
            &wt_dir_handle,
            git_dir,
            "config.worktree",
            git_dir_identity.volume_id,
            false,
            false,
            operation_id,
            key_str,
        )? {
            Some((wt_info, wt_bytes)) => (Some(wt_info.identity), Some(sha256_bytes_32(&wt_bytes))),
            None => (None, None),
        }
    };

    let config_path = common_dir.join("config");
    let meta = match fs::symlink_metadata(&config_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(VerifiedLocalConfigTarget {
                common_dir_identity,
                git_dir_identity,
                config_identity: None,
                config_sha256: None,
                worktree_config_identity,
                worktree_config_sha256,
            });
        }
        Err(err) => {
            return Err(attach_op(
                AppError::io_error(format!(
                    "检查仓库本地配置文件 '{}' 元数据失败: {err}",
                    config_path.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "local_config_metadata_error",
                    "configPath": config_path.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            ));
        }
    };

    if platform::is_symlink_or_reparse_point(&config_path).unwrap_or(true) {
        return Err(attach_op(
            AppError::io_error(format!(
                "仓库本地配置文件 '{}' 是符号链接或重解析点，拒绝写入以防修改仓库外配置",
                config_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "local_config_symlink",
                "configPath": config_path.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }

    if !meta.file_type().is_file() {
        return Err(attach_op(
            AppError::io_error(format!(
                "仓库本地配置文件 '{}' 不是普通文件，拒绝写入本地身份配置",
                config_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "local_config_invalid_file_type",
                "configPath": config_path.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }

    // 经钉住目录句柄非跟随打开普通文件并直接读取内容计算摘要（消除 check-then-read 窗口，I-R2-P0-01）
    let common_dir_handle =
        platform::open_pinned_directory_nofollow(common_dir).map_err(|err| {
            attach_op(
                AppError::io_error(format!(
                    "打开仓库公共目录 '{}' 句柄以校验本地配置失败: {err}",
                    common_dir.display()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "common_dir_pin_failed",
                    "commonGitDirPath": common_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            )
        })?;
    let Some((file_info, config_bytes)) = read_pinned_regular_config_child_sync(
        &common_dir_handle,
        common_dir,
        "config",
        common_dir_identity.volume_id,
        true,
        require_writable,
        operation_id,
        key_str,
    )?
    else {
        return Ok(VerifiedLocalConfigTarget {
            common_dir_identity,
            git_dir_identity,
            config_identity: None,
            config_sha256: None,
            worktree_config_identity,
            worktree_config_sha256,
        });
    };
    let identity = file_info.identity;

    // 双重防线：核验规范路径与规范父目录节点身份均严格归属于 `canonical_common_dir`，拦截重解析点/挂载点重定向
    let canonical_config = fs::canonicalize(&config_path).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "规范化仓库本地配置文件 '{}' 失败: {err}",
                config_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "local_config_canonicalize_error",
                "configPath": config_path.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    let canon_parent_identity = canonical_config
        .parent()
        .and_then(|p| platform::symlink_file_identity(p).ok());
    let canon_identity = platform::symlink_file_identity(&canonical_config).map_err(|err| {
        attach_op(
            AppError::io_error(format!(
                "校验规范配置文件 '{}' 身份失败: {err}",
                canonical_config.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "local_config_identity_unavailable",
                "configPath": config_path.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        )
    })?;
    if canonical_config.parent() != Some(canonical_common_dir.as_path())
        || canon_parent_identity != Some(common_dir_identity)
        || canonical_config.file_name() != Some(OsStr::new("config"))
        || canon_identity != identity
        || identity.volume_id != common_dir_identity.volume_id
    {
        return Err(attach_op(
            AppError::io_error(format!(
                "仓库本地配置文件 '{}' 实际指向仓库公共目录之外（'{}'），拒绝写入",
                config_path.display(),
                canonical_config.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "local_config_escaped_common_dir",
                "configPath": config_path.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }

    if require_writable && (file_info.readonly || meta.permissions().readonly()) {
        let key_label = key_str.unwrap_or("identity");
        return Err(attach_op(
            AppError::io_error(format!(
                "仓库本地配置文件 '{}' 为只读，拒绝更新配置键 '{key_label}'",
                config_path.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "readonly_local_config",
                "configPath": config_path.to_string_lossy(),
                "gitConfigKey": key_str,
            })),
        ));
    }

    Ok(VerifiedLocalConfigTarget {
        common_dir_identity,
        git_dir_identity,
        config_identity: Some(identity),
        config_sha256: Some(sha256_bytes_32(&config_bytes)),
        worktree_config_identity,
        worktree_config_sha256,
    })
}
