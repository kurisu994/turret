//! 身份配置写入安全核验：仓库共享 gitdir、文件安全与配置版本计算。

use super::identity_config_guard::VerifiedLocalConfigTarget;
use super::identity_config_safety::verify_local_config_file_safe_sync;
use super::identity_core::{current_identity_write_epoch, IdentitySha256};
use crate::ipc::{AppError, RepoIdentityGitConfigKey};
use crate::platform;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

pub(super) async fn verify_local_config_file_safe_async(
    git_dir: &Path,
    common_dir: &Path,
    operation_id: Option<&str>,
    key: Option<RepoIdentityGitConfigKey>,
    require_writable: bool,
) -> Result<VerifiedLocalConfigTarget, AppError> {
    let git_dir_owned = git_dir.to_path_buf();
    let common_dir_owned = common_dir.to_path_buf();
    let op_owned = operation_id.map(ToString::to_string);
    tokio::task::spawn_blocking(move || {
        verify_local_config_file_safe_sync(
            &git_dir_owned,
            &common_dir_owned,
            op_owned.as_deref(),
            key,
            require_writable,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining local config safety verification: {err}"
        ))
    })?
}

/// 判定当前仓库是否与其他工作树共享公共 `.git/config`：
/// - linked worktree（`git_dir != common_dir`）直接返回 `true`；
/// - 主工作树（`git_dir == common_dir`）若 `<common_dir>/worktrees/` 下存在含合法 `gitdir` 文件的关联 worktree 亦返回 `true`，
///   让主仓也能清晰告知用户修改公共本地配置会影响关联工作树。
pub(super) async fn compute_shares_git_dir_async(git_dir: &Path, common_dir: &Path) -> bool {
    if git_dir != common_dir {
        return true;
    }
    let worktrees_dir = common_dir.join("worktrees");
    tokio::task::spawn_blocking(move || {
        let Ok(wt_meta) = fs::symlink_metadata(&worktrees_dir) else {
            return false;
        };
        if wt_meta.file_type().is_symlink() || !wt_meta.file_type().is_dir() {
            return false;
        }
        let Ok(entries) = fs::read_dir(&worktrees_dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let Ok(entry_meta) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            if entry_meta.file_type().is_symlink() || !entry_meta.file_type().is_dir() {
                continue;
            }
            let gitdir_file = entry_path.join("gitdir");
            if fs::symlink_metadata(&gitdir_file)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file())
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

/// 基于单调写代次、底层文件身份、链接状态以及 `common_dir/config` 与 `git_dir/config.worktree` 的完整原始字节计算确定性 SHA-256 `configVersion`，
/// 防止等长同 mtime 外部改写、写入后清除回原字节的 ABA 碰撞以及配置文件被替换为符号链接；除 `NotFound` 外的元数据、身份或读取错误直接显式上报
pub(super) async fn compute_identity_config_version_async(
    git_dir: &Path,
    common_dir: &Path,
) -> Result<String, AppError> {
    let common_config_path = common_dir.join("config");
    let worktree_config_path = git_dir.join("config.worktree");
    let write_epoch = current_identity_write_epoch(common_dir);

    tokio::task::spawn_blocking(move || -> Result<String, AppError> {
        let mut hasher = IdentitySha256::new();
        hasher.update(b"turret-repo-identity-config-v1\0");
        hasher.update(b"write-epoch\0");
        hasher.update(&write_epoch.to_be_bytes());

        for (label, path) in [
            (b"\0common-config\0".as_slice(), &common_config_path),
            (b"\0worktree-config\0".as_slice(), &worktree_config_path),
        ] {
            hasher.update(label);
            match fs::symlink_metadata(path) {
                Ok(meta) => {
                    let identity = platform::symlink_file_identity(path).map_err(|err| {
                        AppError::io_error(format!(
                            "获取仓库配置文件 '{}' 底层文件身份失败: {err}",
                            path.display()
                        ))
                    })?;
                    let is_reparse = platform::is_symlink_or_reparse_point(path).unwrap_or(true);
                    if is_reparse {
                        // D-R2-P0-01：符号链接或重解析点绝不跟随读取目标文件内容，仅将链接节点身份与目标路径字面量纳入版本哈希
                        hasher.update(b"L\0ID\0");
                        hasher.update(&identity.volume_id.to_be_bytes());
                        hasher.update(&identity.file_id_high.to_be_bytes());
                        hasher.update(&identity.file_id_low.to_be_bytes());
                        match fs::read_link(path) {
                            Ok(target) => {
                                let target_bytes = target.as_os_str().as_encoded_bytes();
                                hasher.update(b"T\0");
                                hasher.update(&(target_bytes.len() as u64).to_be_bytes());
                                hasher.update(target_bytes);
                            }
                            Err(_) => {
                                hasher.update(b"REPARSE\0");
                            }
                        }
                    } else if meta.file_type().is_file() {
                        let bytes =
                            platform::read_regular_file_nonblocking(path).map_err(|err| {
                                AppError::io_error(format!(
                                    "读取仓库配置文件 '{}' 失败: {err}",
                                    path.display()
                                ))
                            })?;
                        hasher.update(b"P\0ID\0");
                        hasher.update(&identity.volume_id.to_be_bytes());
                        hasher.update(&identity.file_id_high.to_be_bytes());
                        hasher.update(&identity.file_id_low.to_be_bytes());
                        hasher.update(&(bytes.len() as u64).to_be_bytes());
                        hasher.update(&bytes);
                    } else {
                        return Err(AppError::io_error(format!(
                            "仓库配置文件 '{}' 不是普通文件，无法计算配置版本",
                            path.display()
                        )));
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    hasher.update(b"M\0");
                }
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "检查仓库配置文件 '{}' 元数据失败: {err}",
                        path.display()
                    )));
                }
            }
        }

        Ok(format!("cfg-v1-sha256:{}", hasher.finalize_hex()))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining identity config version calculation: {err}"
        ))
    })?
}

/// 核对调用方传入的 `expectedCommonGitDirPath` 是否与目标仓库规范 `common_dir` 一致
pub(super) async fn common_git_dir_matches_async(expected: &str, actual_canonical: &Path) -> bool {
    if expected == actual_canonical.to_string_lossy() {
        return true;
    }
    let expected_path = PathBuf::from(expected);
    let actual_owned = actual_canonical.to_path_buf();
    tokio::task::spawn_blocking(move || {
        fs::canonicalize(&expected_path).is_ok_and(|canon| canon == actual_owned)
    })
    .await
    .unwrap_or(false)
}
