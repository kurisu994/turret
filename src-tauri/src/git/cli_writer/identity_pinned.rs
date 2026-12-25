//! 固定目录/文件句柄下的本地配置会话读取与核验。

use super::identity_config_guard::{
    collect_ancestors_and_dir_identities_sync, compute_config_version_from_pinned_parts,
    read_pinned_regular_config_child_sync, verify_ancestors_unchanged_sync,
    VerifiedLocalConfigTarget,
};
use super::identity_config_safety::verify_local_config_file_safe_sync;
use super::identity_core::{current_identity_write_epoch, sha256_bytes_32};
use crate::ipc::{sanitize_diagnostic, AppError, RepoIdentityGitConfigKey};
use crate::platform;
use crate::repo_manager::resolve_canonical_repo_paths;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 贯穿单次 `git config --local` 写入与写后复核周期的目录句柄钉住会话（I-R2-P0-01）：
/// - 写前以非跟随方式打开并持有 `common_dir`（及 linked worktree `git_dir`）的内核目录句柄并采集全祖先链物理身份；
/// - 携带初始已核验目标身份与配置版本直达 `pre_spawn_check` 与子进程执行边界（POSIX `pre_exec(fchdir + 全祖先链/config/config.lock 核验)`；Windows 无 `FILE_SHARE_DELETE` 全祖先链与目录句柄保护）；
/// - 同步提供紧邻 `spawn` 前预期比对核验与子进程退出后的归属与版本复核，直至写后复核完成后才释放句柄。
pub(super) struct PinnedLocalConfigSession {
    pub(super) common_dir_handle: platform::PinnedDirectoryHandle,
    git_dir_handle: Option<platform::PinnedDirectoryHandle>,
    pub(super) common_dir_ancestors: Vec<(PathBuf, platform::FileIdentity)>,
    pub(super) git_dir: PathBuf,
    pub(super) common_dir: PathBuf,
}

impl PinnedLocalConfigSession {
    pub(super) fn open_and_verify_sync(
        git_dir: &Path,
        common_dir: &Path,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        require_writable: bool,
    ) -> Result<(Self, VerifiedLocalConfigTarget), AppError> {
        let attach_op = |mut err: AppError| {
            if let Some(op) = operation_id {
                err.operation_id = Some(op.to_string());
            }
            err.sanitize()
        };

        let verified = verify_local_config_file_safe_sync(
            git_dir,
            common_dir,
            operation_id,
            Some(key),
            require_writable,
        )?;
        let common_dir_ancestors = collect_ancestors_and_dir_identities_sync(
            common_dir,
            operation_id,
            Some(key.as_str()),
        )?;

        let common_dir_handle =
            platform::open_pinned_directory_nofollow(common_dir).map_err(|err| {
                attach_op(
                    AppError::io_error(format!(
                        "打开并钉住仓库公共目录 '{}' 句柄失败: {err}",
                        common_dir.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "common_dir_pin_failed",
                        "commonGitDirPath": common_dir.to_string_lossy(),
                        "gitConfigKey": key.as_str(),
                    })),
                )
            })?;
        if common_dir_handle.identity() != verified.common_dir_identity {
            return Err(attach_op(
                AppError::io_error(format!(
                    "钉住仓库公共目录 '{}' 期间检测到目录底层身份漂移，拒绝写入配置键 '{}'",
                    common_dir.display(),
                    key.as_str()
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": "common_dir_canonical_mismatch",
                    "commonGitDirPath": common_dir.to_string_lossy(),
                    "gitConfigKey": key.as_str(),
                })),
            ));
        }

        let git_dir_handle = if git_dir != common_dir {
            let gd_handle = platform::open_pinned_directory_nofollow(git_dir).map_err(|err| {
                attach_op(
                    AppError::io_error(format!(
                        "打开并钉住工作树 Git 目录 '{}' 句柄失败: {err}",
                        git_dir.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "git_dir_pin_failed",
                        "gitDirPath": git_dir.to_string_lossy(),
                        "gitConfigKey": key.as_str(),
                    })),
                )
            })?;
            Some(gd_handle)
        } else {
            None
        };

        let session = Self {
            common_dir_handle,
            git_dir_handle,
            common_dir_ancestors,
            git_dir: git_dir.to_path_buf(),
            common_dir: common_dir.to_path_buf(),
        };
        let pinned_verified =
            session.verify_entries_sync(operation_id, key, require_writable, false)?;
        Ok((session, pinned_verified))
    }

    /// 打开钉住目录会话并立即强制核验实时目标身份与 `configVersion` 精确匹配此前确认的预期目标（I-R2-P0-01）
    pub(super) fn open_and_verify_expected_sync(
        git_dir: &Path,
        common_dir: &Path,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        require_writable: bool,
        expected_target: &VerifiedLocalConfigTarget,
        expected_version: &str,
    ) -> Result<(Self, VerifiedLocalConfigTarget, String), AppError> {
        let (session, _) =
            Self::open_and_verify_sync(git_dir, common_dir, operation_id, key, require_writable)?;
        let (live_target, live_version) = session.verify_entries_matching_expected_sync(
            operation_id,
            key,
            require_writable,
            expected_target,
            expected_version,
        )?;
        Ok((session, live_target, live_version))
    }

    pub(super) fn common_dir_handle(&self) -> &platform::PinnedDirectoryHandle {
        &self.common_dir_handle
    }

    pub(super) fn common_dir_ancestors(&self) -> &[(PathBuf, platform::FileIdentity)] {
        &self.common_dir_ancestors
    }

    /// 通过已钉住目录句柄零 TOCTOU 读取当前 `config` 节点身份与完整原始字节（供 `pre_exec` 逐字节核验与锚定回滚使用）
    #[allow(clippy::type_complexity)]
    pub(super) fn read_pinned_config_identity_and_bytes_sync(
        &self,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        require_writable: bool,
    ) -> Result<Option<(platform::FileIdentity, Arc<[u8]>)>, AppError> {
        let expected_vol = self.common_dir_handle.identity().volume_id;
        let part = read_pinned_regular_config_child_sync(
            &self.common_dir_handle,
            &self.common_dir,
            "config",
            expected_vol,
            true,
            require_writable,
            operation_id,
            Some(key.as_str()),
        )?;
        Ok(part.map(|(info, bytes)| (info.identity, Arc::<[u8]>::from(bytes))))
    }

    /// 供事务锁提交边界调用：核验 `common_dir`、全部祖先路径、`git_dir` 及 `worktree_root` 均未漂移或变为重解析点
    pub(super) fn verify_target_paths_and_ancestors_sync(
        &self,
        worktree_root: &Path,
        expected_git_dir: &Path,
        expected_common_dir: &Path,
    ) -> Result<(), String> {
        let expected_common_id = self.common_dir_handle.identity();
        if platform::is_symlink_or_reparse_point(&self.common_dir).unwrap_or(true)
            || platform::symlink_file_identity(&self.common_dir).ok() != Some(expected_common_id)
            || fs::canonicalize(&self.common_dir).ok().as_deref() != Some(self.common_dir.as_path())
        {
            return Err("common_dir path or identity drifted during write".to_string());
        }
        for (anc_path, expected_id) in &self.common_dir_ancestors {
            if platform::is_symlink_or_reparse_point(anc_path).unwrap_or(true)
                || platform::symlink_file_identity(anc_path).ok() != Some(*expected_id)
            {
                return Err(format!(
                    "common_dir ancestor '{}' drifted during write",
                    anc_path.display()
                ));
            }
        }
        if let Some(ref gd_handle) = self.git_dir_handle {
            let expected_gd_id = gd_handle.identity();
            if platform::is_symlink_or_reparse_point(&self.git_dir).unwrap_or(true)
                || platform::symlink_file_identity(&self.git_dir).ok() != Some(expected_gd_id)
                || fs::canonicalize(&self.git_dir).ok().as_deref() != Some(self.git_dir.as_path())
            {
                return Err("git_dir path or identity drifted during write".to_string());
            }
        }
        let resolved = resolve_canonical_repo_paths(worktree_root)
            .map_err(|err| format!("worktree git paths invalid: {}", err.message))?;
        if resolved.git_dir != expected_git_dir || resolved.common_dir != expected_common_dir {
            return Err("worktree git_dir/common_dir target drifted during write".to_string());
        }
        Ok(())
    }

    /// 锚定在已钉住目录句柄上同步执行非跟随安全校验、全祖先链核验并直接从句柄读取配置内容计算 `configVersion`（零 check-then-read TOCTOU，I-R2-P0-01）
    pub(super) fn compute_target_and_version_from_pinned_sync(
        &self,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        require_writable: bool,
        reject_regular_lock: bool,
        is_post_write: bool,
    ) -> Result<(VerifiedLocalConfigTarget, String), AppError> {
        let key_str = key.as_str();
        let attach_op = |mut err: AppError| {
            if let Some(op) = operation_id {
                err.operation_id = Some(op.to_string());
            }
            err.sanitize()
        };

        let expected_common_id = self.common_dir_handle.identity();
        let live_common_reparse =
            platform::is_symlink_or_reparse_point(&self.common_dir).unwrap_or(true);
        let live_common_id = platform::symlink_file_identity(&self.common_dir).ok();
        let live_common_canon = fs::canonicalize(&self.common_dir).ok();
        if live_common_reparse
            || live_common_id != Some(expected_common_id)
            || live_common_canon.as_deref() != Some(self.common_dir.as_path())
        {
            let reason = if is_post_write {
                "post_write_common_dir_identity_changed"
            } else {
                "common_dir_canonical_mismatch"
            };
            return Err(attach_op(
                AppError::io_error(format!(
                    "仓库公共目录 '{}' 底层节点身份或路径已发生变更，拒绝采纳配置键 '{}' 写入",
                    self.common_dir.display(),
                    key_str
                ))
                .with_sanitized_details(serde_json::json!({
                    "reason": reason,
                    "commonGitDirPath": self.common_dir.to_string_lossy(),
                    "gitConfigKey": key_str,
                })),
            ));
        }

        // 核验全部祖先目录路径均未变为重解析点或被替换
        verify_ancestors_unchanged_sync(
            &self.common_dir_ancestors,
            &self.common_dir,
            operation_id,
            Some(key_str),
            is_post_write,
        )?;

        let git_dir_identity = if let Some(ref gd_handle) = self.git_dir_handle {
            let expected_gd_id = gd_handle.identity();
            let live_gd_reparse =
                platform::is_symlink_or_reparse_point(&self.git_dir).unwrap_or(true);
            let live_gd_id = platform::symlink_file_identity(&self.git_dir).ok();
            let live_gd_canon = fs::canonicalize(&self.git_dir).ok();
            if live_gd_reparse
                || live_gd_id != Some(expected_gd_id)
                || live_gd_canon.as_deref() != Some(self.git_dir.as_path())
            {
                let reason = if is_post_write {
                    "post_write_git_dir_identity_changed"
                } else {
                    "git_dir_canonical_mismatch"
                };
                return Err(attach_op(
                    AppError::io_error(format!(
                        "工作树 Git 目录 '{}' 底层节点身份或路径已发生变更，拒绝配置键 '{}' 写入",
                        self.git_dir.display(),
                        key_str
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": reason,
                        "gitDirPath": self.git_dir.to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            for wt_entry in [
                "config",
                "config.lock",
                "config.worktree",
                "config.worktree.lock",
            ] {
                match gd_handle.inspect_child_entry_nofollow(wt_entry) {
                    Ok(Some(platform::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                        let reason = if wt_entry.ends_with(".lock") {
                            "local_config_lock_symlink"
                        } else {
                            "local_config_symlink"
                        };
                        return Err(attach_op(
                            AppError::io_error(format!(
                                "工作树配置文件 '{}/{wt_entry}' 为符号链接或重解析点，拒绝写入",
                                self.git_dir.display()
                            ))
                            .with_sanitized_details(
                                serde_json::json!({
                                    "reason": reason,
                                    "configPath": self.git_dir.join(wt_entry).to_string_lossy(),
                                    "gitConfigKey": key_str,
                                }),
                            ),
                        ));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        return Err(attach_op(
                            AppError::io_error(format!(
                                "锚定校验工作树配置文件 '{}/{wt_entry}' 失败: {err}",
                                self.git_dir.display()
                            ))
                            .with_sanitized_details(
                                serde_json::json!({
                                    "reason": "local_config_metadata_error",
                                    "configPath": self.git_dir.join(wt_entry).to_string_lossy(),
                                    "gitConfigKey": key_str,
                                }),
                            ),
                        ));
                    }
                }
            }
            expected_gd_id
        } else {
            expected_common_id
        };

        // 锚定在已钉住的 common_dir 句柄上校验 config.lock
        match self
            .common_dir_handle
            .inspect_child_entry_nofollow("config.lock")
        {
            Ok(None) => {}
            Ok(Some(platform::PinnedChildEntryInfo::SymlinkOrReparse)) => {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库配置锁文件 '{}/config.lock' 为符号链接或重解析点，拒绝写入以防越界修改",
                        self.common_dir.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_lock_symlink",
                        "lockPath": self.common_dir.join("config.lock").to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            Ok(Some(platform::PinnedChildEntryInfo::OtherFileType)) => {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "仓库配置锁文件 '{}/config.lock' 不是普通文件，拒绝写入",
                        self.common_dir.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_lock_invalid_type",
                        "lockPath": self.common_dir.join("config.lock").to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
            Ok(Some(platform::PinnedChildEntryInfo::RegularFile(lock_info))) => {
                if lock_info.nlink > 1 {
                    return Err(attach_op(
                        AppError::io_error(format!(
                            "仓库配置锁文件 '{}/config.lock' 存在异常硬链接（nlink={}），拒绝写入",
                            self.common_dir.display(),
                            lock_info.nlink
                        ))
                        .with_sanitized_details(serde_json::json!({
                            "reason": "local_config_lock_hardlinked",
                            "lockPath": self.common_dir.join("config.lock").to_string_lossy(),
                            "nlink": lock_info.nlink,
                            "gitConfigKey": key_str,
                        })),
                    ));
                }
                if reject_regular_lock {
                    let lock_path_str =
                        sanitize_diagnostic(&self.common_dir.join("config.lock").to_string_lossy());
                    let mut err = AppError::external_lock(
                        format!(
                            "Unable to acquire .git/config.lock while updating {key_str}: lock file already exists"
                        ),
                        Some(lock_path_str),
                    );
                    if let Some(op) = operation_id {
                        err.operation_id = Some(op.to_string());
                    }
                    return Err(err.sanitize());
                }
            }
            Err(err) => {
                return Err(attach_op(
                    AppError::io_error(format!(
                        "锚定校验仓库配置锁文件 '{}/config.lock' 失败: {err}",
                        self.common_dir.display()
                    ))
                    .with_sanitized_details(serde_json::json!({
                        "reason": "local_config_lock_metadata_error",
                        "lockPath": self.common_dir.join("config.lock").to_string_lossy(),
                        "gitConfigKey": key_str,
                    })),
                ));
            }
        }

        // 锚定在已钉住的 common_dir 句柄上零 TOCTOU 打开、校验并读取 config
        let common_cfg_part = read_pinned_regular_config_child_sync(
            &self.common_dir_handle,
            &self.common_dir,
            "config",
            expected_common_id.volume_id,
            true,
            require_writable,
            operation_id,
            Some(key_str),
        )?;

        // 锚定在已钉住的 git_dir（或 common_dir）句柄上零 TOCTOU 读取 config.worktree
        let wt_dir_handle = self
            .git_dir_handle
            .as_ref()
            .unwrap_or(&self.common_dir_handle);
        let worktree_cfg_part = read_pinned_regular_config_child_sync(
            wt_dir_handle,
            &self.git_dir,
            "config.worktree",
            git_dir_identity.volume_id,
            false,
            false,
            operation_id,
            Some(key_str),
        )?;

        let write_epoch = current_identity_write_epoch(&self.common_dir);
        let config_version = compute_config_version_from_pinned_parts(
            write_epoch,
            common_cfg_part.as_ref(),
            worktree_cfg_part.as_ref(),
        );
        let verified = VerifiedLocalConfigTarget {
            common_dir_identity: expected_common_id,
            git_dir_identity,
            config_identity: common_cfg_part.as_ref().map(|(info, _)| info.identity),
            config_sha256: common_cfg_part
                .as_ref()
                .map(|(_, bytes)| sha256_bytes_32(bytes)),
            worktree_config_identity: worktree_cfg_part.as_ref().map(|(info, _)| info.identity),
            worktree_config_sha256: worktree_cfg_part
                .as_ref()
                .map(|(_, bytes)| sha256_bytes_32(bytes)),
        };

        Ok((verified, config_version))
    }

    /// 锚定在已钉住目录句柄上同步执行非跟随安全校验（兼容既有测试调用）
    fn verify_entries_sync(
        &self,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        require_writable: bool,
        is_post_write: bool,
    ) -> Result<VerifiedLocalConfigTarget, AppError> {
        self.compute_target_and_version_from_pinned_sync(
            operation_id,
            key,
            require_writable,
            false,
            is_post_write,
        )
        .map(|(target, _)| target)
    }

    /// 紧邻 `spawn` 前核验锚定目录内文件安全、无外部锁且目标身份与 `configVersion` 严格匹配此前已确认的预期（绝不丢弃预期比对，I-R2-P0-01）
    pub(super) fn verify_entries_matching_expected_sync(
        &self,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        require_writable: bool,
        expected_target: &VerifiedLocalConfigTarget,
        expected_version: &str,
    ) -> Result<(VerifiedLocalConfigTarget, String), AppError> {
        let (live_target, live_version) = self.compute_target_and_version_from_pinned_sync(
            operation_id,
            key,
            require_writable,
            true,
            false,
        )?;
        if &live_target != expected_target || live_version != expected_version {
            return Err(AppError::stale_state(
                format!(
                    "在配置键 '{}' 实际启动写入前检测到本地配置目标或内容已发生外部漂移，拒绝继续写入",
                    key.as_str()
                ),
                operation_id.map(ToString::to_string),
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "mid_write_external_config_drift",
                "gitConfigKey": key.as_str(),
                "expectedConfigVersion": expected_version,
                "actualConfigVersion": live_version,
            }))
            .sanitize());
        }
        Ok((live_target, live_version))
    }

    pub(super) fn verify_after_exec_with_version_sync(
        &self,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        expect_file_present: bool,
    ) -> Result<(VerifiedLocalConfigTarget, String), AppError> {
        let (verified, version) = self.compute_target_and_version_from_pinned_sync(
            operation_id,
            key,
            false,
            false,
            true,
        )?;
        if expect_file_present && verified.config_identity.is_none() {
            let mut err = AppError::io_error(format!(
                "写入配置键 '{}' 后未在仓库公共目录 '{}' 内观察到预期本地配置文件",
                key.as_str(),
                self.common_dir.display()
            ))
            .with_sanitized_details(serde_json::json!({
                "reason": "post_write_local_config_missing",
                "commonGitDirPath": self.common_dir.to_string_lossy(),
                "gitConfigKey": key.as_str(),
            }));
            if let Some(op) = operation_id {
                err.operation_id = Some(op.to_string());
            }
            return Err(err.sanitize());
        }
        Ok((verified, version))
    }

    #[cfg(test)]
    pub(super) fn verify_after_exec_sync(
        &self,
        operation_id: Option<&str>,
        key: RepoIdentityGitConfigKey,
        expect_file_present: bool,
    ) -> Result<VerifiedLocalConfigTarget, AppError> {
        self.verify_after_exec_with_version_sync(operation_id, key, expect_file_present)
            .map(|(target, _)| target)
    }
}
