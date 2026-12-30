//! Hunk 写前实时全量原始内容锚点（P1-02）、ITA 双重识别（P0-02）、未跟踪可见性（P1-04）、转换规则/OID 锚定（P1-03）及文件模式对齐（P1-N02）

use super::hunk_conversion::{
    has_configured_filter_driver, normalize_crlf_to_lf, probe_literal_filter_unset_active,
    read_tracked_discard_conversion_attrs_raw, write_bytes_chunked_cancellable,
};
use super::{
    compute_index_fingerprint, encode_repo_path_bytes, hash_open_file_full_cancellable,
    is_path_tracked_in_index, lookup_diff_verified_worktree_target_fp,
    lookup_scan_worktree_target_fp, open_regular_worktree_file_safely,
    parse_ls_files_stage_debug_z, probe_head_state_readonly, probe_live_staged_index_entries,
    probe_worktree_target_fingerprint_cancellable, read_open_file_bounded_cancellable,
    run_readonly_git_checked, verify_bound_source_anchor_required, DiffSourceAnchorKey,
    FixedIndexSnapshot, GitRepoBinding, IndexFingerprint, LiveDiffSourceAnchor,
    LiveDiffTargetAnchor, RawDiffBasis, StagedIndexEntrySig, ValidatedRepoPath,
    WorktreeTargetFingerprint, MAX_READONLY_DIFF_FILE_BYTES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::{AppError, AppErrorCode, HeadKind, RepoSnapshot};
use crate::platform::{self, ExclusiveTempDir, FileIdentity, PlatformTarget};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// 工作区目标文件的实时原始字节锚点（不经过 Git 行尾归一化或过滤器，全量 SHA-256，绝不采样）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RawWorktreeFileAnchor {
    Missing,
    Regular {
        identity: FileIdentity,
        executable: bool,
        byte_len: u64,
        sha256: [u8; 32],
    },
    Symlink {
        identity: FileIdentity,
        target_bytes: Vec<u8>,
    },
    Dir {
        identity: FileIdentity,
    },
    Other,
}

/// 单 Hunk 写前锚定的目标侧真实内容
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HunkWriteTargetAnchor {
    Unstaged(RawWorktreeFileAnchor),
    Staged(Vec<StagedIndexEntrySig>),
}

/// 未跟踪文件局部暂存的转换规则（`.gitattributes` / 配置）、目标 blob OID 与条目模式冻结锚点（P1-03 / P1-N02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UntrackedStageConversionAnchor {
    pub(crate) check_attr_raw: Vec<u8>,
    pub(crate) expected_git_add_blob_oid: String,
    pub(crate) expected_entry_mode: u32,
}

/// Hunk 局部写入队列内全程复核的实时仓库与目标原始字节锚点（P0-R4-01 / P1-02 / P1-03 / P1-04 / P1-N02）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HunkWriteSourceAnchor {
    pub(crate) head_kind: HeadKind,
    pub(crate) head_branch: Option<String>,
    pub(crate) head_oid: Option<String>,
    pub(crate) index_fingerprint: IndexFingerprint,
    pub(crate) target: HunkWriteTargetAnchor,
    pub(crate) untracked_stage_conversion: Option<UntrackedStageConversionAnchor>,
    pub(crate) tracked_discard_conversion_attr_raw: Option<Vec<u8>>,
}

/// 按平台与 `core.filemode` 配置解析未跟踪文件写入 Index 时应使用的文件模式（纯逻辑，供跨平台单测，P1-N02）
pub(crate) fn resolve_untracked_entry_mode_for_config(
    target: PlatformTarget,
    core_filemode: Option<bool>,
    raw_disk_mode: u32,
) -> u32 {
    if target == PlatformTarget::Windows || core_filemode == Some(false) {
        0o100644
    } else if raw_disk_mode == 0o100755 {
        0o100755
    } else {
        0o100644
    }
}

/// 查询仓库当前生效的 `core.filemode` 布尔配置并解析与常规 `git add` 一致的未跟踪条目模式（P1-N02）
pub(crate) async fn resolve_untracked_git_entry_mode(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    raw_disk_mode: u32,
    cancel: Option<&CancellationToken>,
) -> Result<u32, AppError> {
    let target = platform::current_platform();
    if target == PlatformTarget::Windows {
        return Ok(0o100644);
    }
    let cfg_args = [
        OsString::from("config"),
        OsString::from("--type=bool"),
        OsString::from("--get"),
        OsString::from("core.filemode"),
    ];
    let out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &cfg_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "查询仓库 core.filemode 配置已取消",
    )
    .await?;
    let core_filemode = if out.success {
        match String::from_utf8_lossy(&out.stdout).trim() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    } else if out.status_code == Some(1) {
        // 未配置 core.filemode：POSIX 默认为 true
        None
    } else {
        return Err(AppError::git_error(
            "查询仓库 core.filemode 配置失败，无法确认未跟踪文件写入模式",
            out.status_code,
            Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            None,
            None,
            None,
        ));
    };
    Ok(resolve_untracked_entry_mode_for_config(
        target,
        core_filemode,
        raw_disk_mode,
    ))
}

/// 非跟随读取工作区目标文件的精确原始字节锚点（全量流式 SHA-256，绝不退回首尾采样，支持读取期取消，P1-02）
pub(crate) fn probe_raw_worktree_file_anchor_sync(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<RawWorktreeFileAnchor, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("采集工作区目标文件 '{}' 锚点已取消", rel_path.display()),
            None,
            None,
        ));
    }

    let full_path = canonical_worktree_root.join(rel_path);
    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(RawWorktreeFileAnchor::Missing),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "读取工作区目标文件 '{}' 元数据失败: {err}",
                rel_path.display()
            )));
        }
    };

    let is_reparse = platform::is_symlink_or_reparse_point(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "检查目标路径 '{}' 符号链接属性失败: {err}",
            rel_path.display()
        ))
    })?;
    let identity = platform::symlink_file_identity(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "读取目标路径 '{}' 文件节点身份失败: {err}",
            rel_path.display()
        ))
    })?;

    if meta.file_type().is_symlink() || is_reparse {
        let target_bytes = fs::read_link(&full_path)
            .map_err(|err| {
                AppError::io_error(format!(
                    "读取符号链接 '{}' 目标失败: {err}",
                    rel_path.display()
                ))
            })?
            .into_os_string()
            .into_encoded_bytes();
        return Ok(RawWorktreeFileAnchor::Symlink {
            identity,
            target_bytes,
        });
    }

    if meta.file_type().is_dir() {
        return Ok(RawWorktreeFileAnchor::Dir { identity });
    }

    if !meta.file_type().is_file() {
        return Ok(RawWorktreeFileAnchor::Other);
    }

    let Some(mut opened) =
        open_regular_worktree_file_safely(canonical_worktree_root, rel_path, true)?
    else {
        return Ok(RawWorktreeFileAnchor::Missing);
    };
    let byte_len = opened.opened_meta.len();
    let executable = platform::is_git_executable_mode(&opened.opened_meta);
    let label = rel_path.to_string_lossy();
    let sha256 = hash_open_file_full_cancellable(&mut opened.file, byte_len, cancel, &label)?;

    Ok(RawWorktreeFileAnchor::Regular {
        identity,
        executable,
        byte_len,
        sha256,
    })
}

/// 采集单 Hunk 写前实时仓库 HEAD、Index 与目标原始字节锚点（全量哈希 + 取消支持，P1-02）
pub(crate) async fn capture_hunk_write_source_anchor(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    validated: &ValidatedRepoPath,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
    cancel: Option<&CancellationToken>,
) -> Result<HunkWriteSourceAnchor, AppError> {
    let git_dir_owned = binding.git_dir.clone();
    let wt_owned = binding.worktree_root.clone();
    let rel_owned = validated.rel_path.clone();
    let is_unstaged = basis == RawDiffBasis::Unstaged;
    let cancel_owned = cancel.cloned();

    let (index_fingerprint, unstaged_target) = tokio::task::spawn_blocking(move || {
        if cancel_owned
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                None,
                "采集 Hunk 写前来源锚点已取消",
                None,
                None,
            ));
        }
        let idx_fp = compute_index_fingerprint(&git_dir_owned)?;
        let wt_anchor = if is_unstaged {
            Some(probe_raw_worktree_file_anchor_sync(
                &wt_owned,
                &rel_owned,
                cancel_owned.as_ref(),
            )?)
        } else {
            None
        };
        Ok::<_, AppError>((idx_fp, wt_anchor))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("采集写前锚点任务失败: {err}")))??;

    let (head_kind, head_branch, head_oid) =
        probe_head_state_readonly(runner, paths, binding, cancel).await?;

    let target = match basis {
        RawDiffBasis::Unstaged => HunkWriteTargetAnchor::Unstaged(
            unstaged_target.expect("Unstaged anchor always captured"),
        ),
        RawDiffBasis::Staged => {
            let live_sigs = probe_live_staged_index_entries(
                runner,
                binding,
                validated.os_path_spec.as_os_str(),
                canonical_repo_path,
                cancel,
            )
            .await?;
            HunkWriteTargetAnchor::Staged(live_sigs)
        }
    };

    Ok(HunkWriteSourceAnchor {
        head_kind,
        head_branch,
        head_oid,
        index_fingerprint,
        target,
        untracked_stage_conversion: None,
        tracked_discard_conversion_attr_raw: None,
    })
}

/// 核验未跟踪路径在当前实时 Git 视图中依然属于未跟踪且可见（未被 `.gitignore` 忽略、未进入 Index，P1-04）
pub(crate) async fn verify_untracked_path_live_visible(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    os_path_spec: &OsStr,
    canonical_repo_path: &str,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    let tracked = is_path_tracked_in_index(runner, binding, os_path_spec, cancel).await?;
    if tracked {
        return Err(AppError::stale_state(
            format!(
                "路径 '{canonical_repo_path}' 已进入 Git 索引，不再是未跟踪文件，已拒绝按未跟踪局部暂存写入，请刷新后重试"
            ),
            None,
            None,
            None,
        ));
    }

    let args = [
        OsString::from("-c"),
        OsString::from("status.renames=false"),
        OsString::from("-c"),
        OsString::from("diff.renames=false"),
        OsString::from("status"),
        OsString::from("--porcelain=v1"),
        OsString::from("-z"),
        OsString::from("-uall"),
        OsString::from("--no-renames"),
        OsString::from("--"),
        os_path_spec.to_os_string(),
    ];
    let out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
        &format!("实时复核未跟踪文件 '{canonical_repo_path}' 可见性已取消"),
    )
    .await?;
    if !out.success {
        return Err(AppError::git_error(
            format!("实时复核未跟踪文件 '{canonical_repo_path}' 可见性失败"),
            out.status_code,
            Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            None,
            None,
            None,
        ));
    }

    let mut matched = false;
    let mut records = out.stdout.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let x = rec[0];
        let y = rec[1];
        let raw_path = &rec[3..];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            let _ = records.next();
        }
        if x == b'?' && y == b'?' && encode_repo_path_bytes(raw_path) == canonical_repo_path {
            matched = true;
            break;
        }
    }

    if !matched {
        return Err(AppError::stale_state(
            format!(
                "未跟踪文件 '{canonical_repo_path}' 当前不在实时可见未跟踪文件清单中（可能已被 .gitignore 忽略或已被移走），已拒绝局部暂存，请刷新后重试"
            ),
            None,
            None,
            None,
        ));
    }

    Ok(())
}

/// 在启动 `git apply` 紧邻前再次复核工作区全量原始字节、HEAD、Index，以及未跟踪局部暂存的可见性与转换规则/OID/模式（P1-02 / P1-03 / P1-04 / P1-N02）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn verify_hunk_write_source_anchor_unchanged(
    worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    is_linked_worktree: bool,
    env_state: &crate::env_fix::EnvFixState,
    extra_envs: &[(OsString, OsString)],
    repo_path: &str,
    basis: RawDiffBasis,
    expected: &HunkWriteSourceAnchor,
    operation_id: &str,
    base_state_version: u64,
    base_index_version: u64,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    let wt_owned = worktree_root.to_path_buf();
    let path_owned = repo_path.to_string();
    let validated = tokio::task::spawn_blocking(move || {
        super::validate_and_resolve_repo_path(&wt_owned, &path_owned)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("写前路径复核任务失败: {err}")))??;
    let canonical_repo_path = encode_repo_path_bytes(&validated.raw_bytes);

    let binding = GitRepoBinding {
        worktree_root: worktree_root.to_path_buf(),
        git_dir: git_dir.to_path_buf(),
        common_dir: common_dir.to_path_buf(),
        is_linked_worktree,
    };
    let paths = state::RepoGitPaths {
        worktree_root: binding.worktree_root.clone(),
        git_dir: binding.git_dir.clone(),
        common_dir: binding.common_dir.clone(),
        is_linked_worktree,
    };
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());

    let live = capture_hunk_write_source_anchor(
        &runner,
        &paths,
        &binding,
        &validated,
        &canonical_repo_path,
        basis,
        cancel,
    )
    .await?;

    let head_unchanged = live.head_kind == expected.head_kind
        && live.head_branch == expected.head_branch
        && live.head_oid == expected.head_oid;
    let index_unchanged = live
        .index_fingerprint
        .content_equals(&expected.index_fingerprint);
    let target_unchanged = live.target == expected.target;

    if !head_unchanged || !index_unchanged || !target_unchanged {
        return Err(AppError::stale_state(
            format!(
                "目标文件 '{}' 在启动 git apply 前检测到外部变化（工作区原始字节、Index 或 HEAD 已漂移），已中止局部写入，请刷新最新 Diff 后重试",
                repo_path
            ),
            Some(operation_id.to_string()),
            Some(base_state_version),
            Some(base_index_version),
        ));
    }

    // P1-03 / P1-04 / P1-N02：若为未跟踪文件局部暂存，启动 git apply 前再次核验实时可见性、.gitattributes/转换规则、目标 blob OID 与条目模式
    if let Some(ref expected_conv) = expected.untracked_stage_conversion {
        verify_untracked_path_live_visible(
            &runner,
            &binding,
            validated.os_path_spec.as_os_str(),
            &canonical_repo_path,
            cancel,
        )
        .await
        .map_err(|err| {
            if err.code == AppErrorCode::Cancelled {
                err
            } else {
                AppError::stale_state(
                    err.message,
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
            }
        })?;

        let wt_read = binding.worktree_root.clone();
        let rel_read = validated.rel_path.clone();
        let cancel_read = cancel.cloned();
        let expected_byte_len = match &expected.target {
            HunkWriteTargetAnchor::Unstaged(RawWorktreeFileAnchor::Regular { byte_len, .. }) => {
                Some(*byte_len)
            }
            _ => None,
        };
        let (live_mode, live_bytes) = tokio::task::spawn_blocking(move || {
            if cancel_read
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(AppError::cancelled(
                    None,
                    format!("复核未跟踪文件 '{}' 原始字节已取消", rel_read.display()),
                    None,
                    None,
                ));
            }
            let Some(mut opened) = open_regular_worktree_file_safely(&wt_read, &rel_read, true)?
            else {
                return Err(AppError::stale_state(
                    format!("未跟踪文件 '{}' 在启动 git apply 前已消失", rel_read.display()),
                    None,
                    None,
                    None,
                ));
            };
            let opened_len = opened.opened_meta.len();
            if opened_len > MAX_READONLY_DIFF_FILE_BYTES {
                return Err(AppError::invalid_input(format!(
                    "未跟踪文件 '{}' 体积（{opened_len} 字节）超过单块局部暂存上限（{MAX_READONLY_DIFF_FILE_BYTES} 字节），已拒绝读取",
                    rel_read.display()
                )));
            }
            if let Some(exp_len) = expected_byte_len {
                if opened_len != exp_len {
                    return Err(AppError::stale_state(
                        format!(
                            "未跟踪文件 '{}' 在复核前体积已变化（预期 {exp_len} 字节，实际 {opened_len} 字节），请刷新后重试",
                            rel_read.display()
                        ),
                        None,
                        None,
                        None,
                    ));
                }
            }
            let label = rel_read.to_string_lossy();
            let buf = read_open_file_bounded_cancellable(
                &mut opened.file,
                Some(opened_len),
                MAX_READONLY_DIFF_FILE_BYTES,
                cancel_read.as_ref(),
                &label,
            )?;
            Ok::<_, AppError>((opened.mode, buf))
        })
        .await
        .map_err(|err| AppError::internal_error(format!("读取未跟踪文件复核任务失败: {err}")))??;

        let (_, live_conv) = resolve_untracked_stage_equivalent_bytes(
            &runner,
            &binding,
            validated.os_path_spec.as_os_str(),
            live_mode,
            &live_bytes,
            cancel,
        )
        .await
        .map_err(|err| {
            if err.code == AppErrorCode::Cancelled {
                err
            } else {
                AppError::stale_state(
                    format!(
                        "未跟踪文件 '{}' 在启动 git apply 前属性转换规则发生变更或已不再支持局部暂存，已拒绝写入过期转换内容: {}",
                        repo_path, err.message
                    ),
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
            }
        })?;

        if &live_conv != expected_conv {
            return Err(AppError::stale_state(
                format!(
                    "未跟踪文件 '{}' 的 Git 转换属性（.gitattributes / 行尾规则）、目标 blob OID 或文件模式在启动 git apply 前发生变更，已拒绝写入过期转换内容，请刷新后重试",
                    repo_path
                ),
                Some(operation_id.to_string()),
                Some(base_state_version),
                Some(base_index_version),
            ));
        }
    }

    // P0-R4-01：若为已跟踪文件单块 Discard，启动 git apply --reverse 前复核转换属性未发生变更
    if let Some(ref expected_attr_raw) = expected.tracked_discard_conversion_attr_raw {
        let live_attr_raw = read_tracked_discard_conversion_attrs_raw(
            &runner,
            &binding,
            validated.os_path_spec.as_os_str(),
            cancel,
        )
        .await
        .map_err(|err| {
            if err.code == AppErrorCode::Cancelled {
                err
            } else {
                AppError::stale_state(
                    err.message,
                    Some(operation_id.to_string()),
                    Some(base_state_version),
                    Some(base_index_version),
                )
            }
        })?;
        if &live_attr_raw != expected_attr_raw {
            return Err(AppError::stale_state(
                format!(
                    "已跟踪文件 '{}' 的 Git 转换属性在启动 git apply --reverse 前发生变更，已中止单块 Discard，请刷新后重试",
                    repo_path
                ),
                Some(operation_id.to_string()),
                Some(base_state_version),
                Some(base_index_version),
            ));
        }
    }

    Ok(())
}

/// 核验写前实时锚点是否与当前版本已缓存的 Diff 来源锚点及已发布快照/按需 Diff 验证的工作区磁盘指纹一致：
/// 缺失已发布、扫描及 Diff 按需验证指纹或缺失 Diff 来源锚点时一律 fail-closed 拒绝，绝不静默放行（P0-04 / P1-02 / P1-R4-02）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn verify_cached_source_anchors_for_hunk(
    binding: &GitRepoBinding,
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    session_generation: u64,
    published_worktree_targets: &HashMap<String, WorktreeTargetFingerprint>,
    validated: &ValidatedRepoPath,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
    live_anchor: &HunkWriteSourceAnchor,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    let target = match basis {
        RawDiffBasis::Unstaged => {
            let wt_owned = binding.worktree_root.clone();
            let rel_owned = validated.rel_path.clone();
            let cancel_owned = cancel.cloned();
            let wt_fp = tokio::task::spawn_blocking(move || {
                probe_worktree_target_fingerprint_cancellable(
                    &wt_owned,
                    &rel_owned,
                    cancel_owned.as_ref(),
                )
            })
            .await
            .map_err(|err| AppError::internal_error(format!("探测工作区指纹任务失败: {err}")))??;

            let expected_baseline_fp = published_worktree_targets
                .get(canonical_repo_path)
                .cloned()
                .or_else(|| {
                    lookup_scan_worktree_target_fp(
                        snapshot,
                        fixed,
                        &binding.worktree_root,
                        &binding.git_dir,
                        canonical_repo_path,
                    )
                })
                .or_else(|| {
                    lookup_diff_verified_worktree_target_fp(
                        snapshot,
                        fixed,
                        session_generation,
                        &binding.worktree_root,
                        &binding.git_dir,
                        canonical_repo_path,
                    )
                });
            let Some(scan_fp) = expected_baseline_fp else {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{}' 缺少当前已发布快照对应的工作区确认指纹，已拒绝 Hunk 写入，请刷新仓库状态与 Diff 后重试",
                        canonical_repo_path
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            };
            if wt_fp != scan_fp {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{}' 的工作区原始字节或权限自上次已发布快照后已发生外部变动，已拒绝 Hunk 写入，请刷新后重试",
                        canonical_repo_path
                    ),
                    None,
                    Some(snapshot.state_version),
                    Some(snapshot.index_version),
                ));
            }
            LiveDiffTargetAnchor::Unstaged(wt_fp)
        }
        RawDiffBasis::Staged => match &live_anchor.target {
            HunkWriteTargetAnchor::Staged(sigs) => LiveDiffTargetAnchor::Staged(sigs.clone()),
            HunkWriteTargetAnchor::Unstaged(_) => unreachable!(),
        },
    };

    let bound_candidate = LiveDiffSourceAnchor {
        canonical_worktree_root: binding.worktree_root.clone(),
        canonical_git_dir: binding.git_dir.clone(),
        canonical_common_dir: binding.common_dir.clone(),
        is_linked_worktree: binding.is_linked_worktree,
        head_kind: live_anchor.head_kind,
        head_branch: live_anchor.head_branch.clone(),
        head_oid: live_anchor.head_oid.clone(),
        index_exists: live_anchor.index_fingerprint.exists,
        index_byte_len: live_anchor.index_fingerprint.byte_len,
        index_content_hash: live_anchor.index_fingerprint.content_hash.clone(),
        target,
    };
    let anchor_key = DiffSourceAnchorKey {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.to_string(),
        basis,
    };
    if !verify_bound_source_anchor_required(&anchor_key, &bound_candidate) {
        return Err(AppError::stale_state(
            format!(
                "目标文件 '{}' 缺少有效的已绑定 Diff 来源锚点，或原始内容在读取 Diff 后已发生外部变更（含权限、行尾或中段字节变动），已拒绝 Hunk 写入，请先重新读取最新 Diff 后重试",
                canonical_repo_path
            ),
            None,
            Some(snapshot.state_version),
            Some(snapshot.index_version),
        ));
    }

    Ok(())
}

/// 直接读取 Git Index 条目 `ce_flags` 检测指定路径是否属于 `git add -N`（`CE_INTENT_TO_ADD = 0x2000_0000`），
/// 完整覆盖 `assume-unchanged`、`skip-worktree` 与重命名叠加组合；无法解析 flags 时 fail-closed 报错（P0-02）
pub(crate) async fn is_path_intent_to_add(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    path_spec: &OsStr,
    canonical_repo_path: &str,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("--debug"),
        OsString::from("-z"),
        OsString::from("--"),
        path_spec.to_os_string(),
    ];
    let out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
        &format!("检测文件 '{canonical_repo_path}' 的 Index 标志已取消"),
    )
    .await?;
    if !out.success {
        return Err(AppError::git_error(
            format!("读取文件 '{canonical_repo_path}' 的 Index 条目标志失败"),
            out.status_code,
            Some(String::from_utf8_lossy(&out.stderr).into_owned()),
            None,
            None,
            None,
        ));
    }

    let entries = parse_ls_files_stage_debug_z(&out.stdout)?;
    Ok(entries
        .iter()
        .any(|entry| entry.repo_path == canonical_repo_path && entry.is_intent_to_add()))
}

/// 解析 `git check-attr --all -z -- <path>`，检测是否命中非行尾类自定义转换属性、空名称过滤属性、显式 `filter=unspecified` 或歧义 `unset`（P0-R5-01 / P0-R6-01 / P1-R6-02 / P0-R7-01）
fn inspect_untracked_stage_conversion_attrs(
    stdout: &[u8],
) -> (Option<String>, bool, bool, bool) {
    let mut unsupported: Option<String> = None;
    let mut explicit_empty_filter = false;
    let mut explicit_unspecified_filter = false;
    let mut ambiguous_unset_filter = false;
    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx + 2 < parts.len() {
        let attr = parts[idx + 1];
        let value = parts[idx + 2];
        idx += 3;
        match attr {
            b"filter" => {
                if value.is_empty() {
                    explicit_empty_filter = true;
                } else if value == b"unspecified" {
                    // `--all` 输出仅包含显式设置的属性，因此可 100% 确认为显式 `filter=unspecified`
                    explicit_unspecified_filter = true;
                } else if value == b"unset" {
                    // `-filter` 与字面 `filter=unset` 在 `--all` 中均输出 `unset`，交由无副作用探针精确消歧
                    ambiguous_unset_filter = true;
                } else {
                    let val_str = String::from_utf8_lossy(value);
                    unsupported.get_or_insert_with(|| format!("filter={val_str}"));
                }
            }
            b"ident" => {
                if value == b"set" {
                    unsupported.get_or_insert_with(|| "ident".to_string());
                }
            }
            b"working-tree-encoding" => {
                if !value.is_empty() && value != b"unspecified" && value != b"unset" {
                    let val_str = String::from_utf8_lossy(value);
                    unsupported
                        .get_or_insert_with(|| format!("working-tree-encoding={val_str}"));
                }
            }
            _ => {}
        }
    }
    (
        unsupported,
        explicit_empty_filter,
        explicit_unspecified_filter,
        ambiguous_unset_filter,
    )
}

/// 为未跟踪文件构造新增补丁前，验证并解析与常规 `git add` 逐字节一致的 blob 内容，并产出冻结转换规则与模式锚点（P1-03 / P1-N02 / P1-R4-08 / P0-R5-01 / P0-R6-01 / P1-R6-02）
pub(crate) async fn resolve_untracked_stage_equivalent_bytes(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    os_path_spec: &OsStr,
    raw_disk_mode: u32,
    worktree_bytes: &[u8],
    cancel: Option<&CancellationToken>,
) -> Result<(Vec<u8>, UntrackedStageConversionAnchor), AppError> {
    // 1. 使用 `--all -z` 精确检测所有生效转换属性并保留原始输出作为冻结锚点（普通无 filter 文件不会出现 filter，绝不被 filter.unspecified.* 误拒）
    let attr_args = [
        OsString::from("check-attr"),
        OsString::from("--all"),
        OsString::from("-z"),
        OsString::from("--"),
        os_path_spec.to_os_string(),
    ];
    let attr_out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &attr_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "检测未跟踪文件 Git 转换属性已取消",
    )
    .await?;
    if !attr_out.success {
        return Err(AppError::invalid_input(
            "无法检测目标未跟踪文件的 Git 属性转换规则，为防止与常规暂存结果不一致已拒绝局部写入，请改用文件级暂存",
        ));
    }
    let (
        unsupported,
        explicit_empty_filter,
        explicit_unspecified_filter,
        ambiguous_unset_filter,
    ) = inspect_untracked_stage_conversion_attrs(&attr_out.stdout);
    if let Some(hit_attr) = unsupported {
        return Err(AppError::invalid_input(format!(
            "未跟踪文件命中了自定义 Git 转换属性（{hit_attr}），无法保证单块补丁与常规暂存的 blob 一致，请改用文件级暂存"
        )));
    }
    if explicit_empty_filter
        && has_configured_filter_driver(runner, binding, "", cancel).await?
    {
        return Err(AppError::invalid_input(
            "未跟踪文件命中了空名称自定义过滤驱动（filter= / [filter \"\"]），无法保证单块补丁与常规暂存的 blob 一致，请改用文件级暂存",
        ));
    }
    if explicit_unspecified_filter
        && has_configured_filter_driver(runner, binding, "unspecified", cancel).await?
    {
        return Err(AppError::invalid_input(
            "未跟踪文件显式配置了 filter=unspecified 且仓库定义了同名过滤驱动（filter.unspecified.*），无法保证单块补丁与常规暂存的 blob 一致，请改用文件级暂存",
        ));
    }
    if ambiguous_unset_filter
        && has_configured_filter_driver(runner, binding, "unset", cancel).await?
        && probe_literal_filter_unset_active(runner, binding, os_path_spec, cancel).await?
    {
        return Err(AppError::invalid_input(
            "未跟踪文件显式配置了字面属性 filter=unset 且仓库定义了同名过滤驱动（filter.unset.*），无法保证单块补丁与常规暂存的 blob 一致，请改用文件级暂存",
        ));
    }
    let check_attr_raw = attr_out.stdout;

    // 2. 解析与常规 `git add` 一致的条目模式（遵循平台与 core.filemode）
    let expected_entry_mode =
        resolve_untracked_git_entry_mode(runner, binding, raw_disk_mode, cancel).await?;

    // 3. 在隔离临时目录内分块可取消写入只读探针副本，严禁写入用户工作区或 Git 对象库
    let bytes_owned = worktree_bytes.to_vec();
    let lf_bytes = normalize_crlf_to_lf(worktree_bytes);
    let lf_differs = lf_bytes != bytes_owned;
    let lf_owned = lf_bytes.clone();
    let cancel_tmp = cancel.cloned();

    let (tmp_dir, orig_path, lf_path) = tokio::task::spawn_blocking(move || {
        if cancel_tmp
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                None,
                "未跟踪文件转换校验临时副本写入已取消",
                None,
                None,
            ));
        }
        let dir = ExclusiveTempDir::new("turret-untracked-blob-check")
            .map_err(|err| AppError::io_error(format!("创建未跟踪文件转换校验目录失败: {err}")))?;
        let orig = dir.path().join("orig.bin");
        write_bytes_chunked_cancellable(&orig, &bytes_owned, cancel_tmp.as_ref(), "orig.bin")?;
        let lf = if lf_differs {
            let p = dir.path().join("lf.bin");
            write_bytes_chunked_cancellable(&p, &lf_owned, cancel_tmp.as_ref(), "lf.bin")?;
            Some(p)
        } else {
            None
        };
        Ok::<_, AppError>((dir, orig, lf))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待未跟踪校验副本任务失败: {err}")))??;

    let mut path_flag = OsString::from("--path=");
    path_flag.push(os_path_spec);

    // 4. 计算常规 `git add` 会写入 Index 的目标 blob OID（只读，不加 `-w`）
    let expected_args = [
        OsString::from("hash-object"),
        path_flag,
        OsString::from("--"),
        orig_path.as_os_str().to_os_string(),
    ];
    let expected_out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &expected_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "校验未跟踪文件目标对象摘要已取消",
    )
    .await?;
    if !expected_out.success {
        let stderr = String::from_utf8_lossy(&expected_out.stderr);
        drop(tmp_dir);
        return Err(AppError::invalid_input(format!(
            "目标未跟踪文件在按 Git 行尾/安全转换规则校验时被拒绝，无法执行局部暂存（请检查 core.safecrlf 或改用文件级暂存）: {}",
            stderr.trim()
        )));
    }
    let expected_oid = String::from_utf8_lossy(&expected_out.stdout)
        .trim()
        .to_ascii_lowercase();

    let conv_anchor = UntrackedStageConversionAnchor {
        check_attr_raw,
        expected_git_add_blob_oid: expected_oid.clone(),
        expected_entry_mode,
    };

    // 5. 计算原始字节无过滤 OID
    let raw_args = [
        OsString::from("hash-object"),
        OsString::from("--no-filters"),
        OsString::from("--"),
        orig_path.as_os_str().to_os_string(),
    ];
    let raw_out = run_readonly_git_checked(
        runner,
        binding,
        &[],
        &raw_args,
        cancel,
        READONLY_GIT_TIMEOUT,
        "校验未跟踪文件无过滤摘要已取消",
    )
    .await?;
    if raw_out.success
        && String::from_utf8_lossy(&raw_out.stdout)
            .trim()
            .eq_ignore_ascii_case(&expected_oid)
    {
        drop(tmp_dir);
        return Ok((worktree_bytes.to_vec(), conv_anchor));
    }

    // 6. 若存在 CRLF，核验标准 CRLF->LF 归一化字节是否与常规 `git add` 产生的 OID 完全一致
    if let Some(ref lf_file) = lf_path {
        let lf_args = [
            OsString::from("hash-object"),
            OsString::from("--no-filters"),
            OsString::from("--"),
            lf_file.as_os_str().to_os_string(),
        ];
        let lf_out = run_readonly_git_checked(
            runner,
            binding,
            &[],
            &lf_args,
            cancel,
            READONLY_GIT_TIMEOUT,
            "校验未跟踪文件 LF 归一化摘要已取消",
        )
        .await?;
        if lf_out.success
            && String::from_utf8_lossy(&lf_out.stdout)
                .trim()
                .eq_ignore_ascii_case(&expected_oid)
        {
            drop(tmp_dir);
            return Ok((lf_bytes, conv_anchor));
        }
    }

    drop(tmp_dir);
    Err(AppError::invalid_input(
        "目标未跟踪文件存在无法由单块补丁等价还原的 Git 内容转换规则，为确保暂存结果与常规 Git 一致已拒绝局部操作，请改用文件级暂存",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untracked_entry_mode_respects_windows_and_core_filemode() {
        // P1-N02：Windows 下不误加可执行位
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::Windows, Some(true), 0o100755),
            0o100644
        );
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::Windows, None, 0o100755),
            0o100644
        );
        // POSIX core.filemode=false 下不误加可执行位
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::MacOs, Some(false), 0o100755),
            0o100644
        );
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::Linux, Some(false), 0o100755),
            0o100644
        );
        // POSIX core.filemode=true 或默认下保留可执行位
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::MacOs, Some(true), 0o100755),
            0o100755
        );
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::MacOs, None, 0o100755),
            0o100755
        );
        assert_eq!(
            resolve_untracked_entry_mode_for_config(PlatformTarget::MacOs, Some(true), 0o100644),
            0o100644
        );
    }
}
