//! 克隆暂存目录内容清单、文件快照与删除审计基线模型。

use super::clone_crypto::{sha256_bytes_hex, sha256_file_stream};
use super::clone_staging::CloneStagingContext;
use super::write_support::path_for_git_env;
use crate::env_fix::{EnvFixState, ProcessRunner};
use crate::ipc::AppError;
use crate::platform;
use crate::platform::{AuthMode, ExclusiveTempDir, PathResolutionMode};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ManifestEntryKind {
    Dir,
    File,
    Symlink,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ManifestEntrySnapshot {
    pub(super) kind: ManifestEntryKind,
    pub(super) identity: platform::FileIdentity,
    pub(super) len: u64,
    pub(super) sha256: Option<String>,
}

/// 克隆完成/验证阶段采集的暂存目录全量基线清单（防止交付前或清理前任何文件改写、替换或 `.git` 外插）
#[derive(Debug, Clone, Default)]
pub(super) struct StagingContentManifest {
    pub(super) entries: HashMap<PathBuf, ManifestEntrySnapshot>,
}

fn capture_staging_manifest_recursive(
    root: &Path,
    dir: &Path,
    in_git_dir: bool,
    out: &mut HashMap<PathBuf, ManifestEntrySnapshot>,
) -> Result<(), AppError> {
    let entries = fs::read_dir(dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed reading staging directory '{}' for manifest: {err}",
            dir.display()
        ))
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|err| {
            AppError::io_error(format!(
                "Failed reading staging entry in '{}': {err}",
                dir.display()
            ))
        })?;
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|_| AppError::io_error("Staging manifest path escaped staging root"))?
            .to_path_buf();
        let meta = fs::symlink_metadata(&path).map_err(|err| {
            AppError::io_error(format!(
                "Failed inspecting staging entry '{}': {err}",
                path.display()
            ))
        })?;
        let identity = platform::symlink_file_identity(&path).map_err(|err| {
            AppError::io_error(format!(
                "Failed querying staging entry identity '{}': {err}",
                path.display()
            ))
        })?;

        if meta.file_type().is_symlink() {
            if in_git_dir || rel.components().count() <= 1 {
                return Err(AppError::io_error(
                    "Unexpected symbolic link inside clone staging wrapper or .git metadata",
                ));
            }
            let target = fs::read_link(&path).map_err(|err| {
                AppError::io_error(format!(
                    "Failed reading worktree symlink '{}': {err}",
                    path.display()
                ))
            })?;
            let digest = sha256_bytes_hex(target.as_os_str().as_encoded_bytes());
            out.insert(
                rel,
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::Symlink,
                    identity,
                    len: target.as_os_str().as_encoded_bytes().len() as u64,
                    sha256: Some(digest),
                },
            );
        } else if meta.is_dir() {
            let child_in_git = in_git_dir
                || (rel.components().count() == 2
                    && rel.file_name() == Some(OsStr::new(".git"))
                    && rel.parent() == Some(Path::new("repo")));
            out.insert(
                rel,
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::Dir,
                    identity,
                    len: 0,
                    sha256: None,
                },
            );
            capture_staging_manifest_recursive(root, &path, child_in_git, out)?;
        } else if meta.is_file() {
            let len = meta.len();
            let digest = sha256_file_stream(&path, len).map_err(|err| {
                AppError::io_error(format!(
                    "Failed hashing staging file '{}': {err}",
                    path.display()
                ))
            })?;
            out.insert(
                rel,
                ManifestEntrySnapshot {
                    kind: ManifestEntryKind::File,
                    identity,
                    len,
                    sha256: Some(digest),
                },
            );
        } else {
            return Err(AppError::io_error(format!(
                "Unsupported special file type in staging directory '{}'",
                path.display()
            )));
        }
    }
    Ok(())
}

pub(super) fn capture_staging_content_manifest_sync(
    ctx: &CloneStagingContext,
) -> Result<StagingContentManifest, AppError> {
    let mut entries = HashMap::new();
    capture_staging_manifest_recursive(&ctx.staging_dir, &ctx.staging_dir, false, &mut entries)?;
    Ok(StagingContentManifest { entries })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TrackedIndexBlob {
    pub(super) mode: u32,
    pub(super) oid: String,
}

/// Clone 暂存目录清理的可信基线等级（11A-P0-02 / RES-R2-P0-03）：
/// - `GitNotStarted`：Git 子进程尚未启动即取消或 spawn 失败，仅允许回收本次创建的归属标记与空包装目录，绝不放行任何 `.git` 路径；
/// - `GitStartedNoManifest`：无原始清单时的纯本地严格归属校验（拒绝任何 `tmp_pack_*`、无配置骨架与非 clone 元数据，不访问远端）；
/// - `GitInterruptedLiveSession`：活跃 `clone_repo_internal` 进程树确认退出后、进入 `before_cleanup_hook` 前实时核验并冻结的本地中断快照；
/// - `GitVerifiedManifest`：已采集完整 `StagingContentManifest`，逐条目严格比对底层身份、长度与完整 SHA-256。
#[allow(clippy::enum_variant_names)]
#[derive(Clone)]
pub(super) enum CloneCleanupBaseline {
    GitNotStarted,
    GitStartedNoManifest,
    GitInterruptedLiveSession(Option<Arc<StagingContentManifest>>),
    GitVerifiedManifest(Arc<StagingContentManifest>),
}

impl CloneCleanupBaseline {
    pub(super) fn manifest(&self) -> Option<&StagingContentManifest> {
        match self {
            Self::GitVerifiedManifest(m) => Some(m.as_ref()),
            Self::GitInterruptedLiveSession(m) => m.as_deref(),
            Self::GitNotStarted | Self::GitStartedNoManifest => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct AuditedStagingFile {
    pub(super) path: PathBuf,
    pub(super) identity: platform::FileIdentity,
    pub(super) expected_len: u64,
    pub(super) is_symlink: bool,
    /// 审计阶段锁定的完整内容依据（普通文件为流式 SHA-256，符号链接为原始目标路径字节 SHA-256；删除紧邻前强制复核，11A-P0-02）
    pub(super) expected_sha256: String,
}

#[derive(Debug, Clone)]
pub(super) struct AuditedStagingDir {
    pub(super) path: PathBuf,
    pub(super) identity: platform::FileIdentity,
    pub(super) depth: usize,
}

#[derive(Debug, Default)]
pub(super) struct AuditedStagingDeletePlan {
    pub(super) files: Vec<AuditedStagingFile>,
    pub(super) dirs: Vec<AuditedStagingDir>,
}

pub(super) fn is_lowercase_hex_str(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 采集指定模板目录内所有普通文件的相对路径与 SHA-256 映射（纯只读文件遍历，绝不跟随符号链接）
fn collect_template_dir_sha256_map_sync(root: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if meta.is_dir() {
                stack.push((path, rel));
            } else if meta.is_file() {
                if let Ok(hash) = sha256_file_stream(&path, meta.len()) {
                    out.insert(rel, hash);
                }
            }
        }
    }
    out
}

/// 受监管、有超时的系统 Git 模板文件 SHA-256 哈希探测（RES-R1-P1-14）：
/// - 若 `extra_envs` 显式指定了 `GIT_TEMPLATE_DIR`，直接以只读方式哈希该目录；
/// - 否则经 `ProcessRunner`（具备完整进程树监管与 `timeout` 超时回收）执行 `git init --bare`，仅缓存成功探测结果；
/// - 探测超时或失败时返回 `None`，上层一律保留不确定内容，绝不阻塞 Clone 终态返回。
pub(super) async fn resolve_fresh_git_template_sha256_map_async(
    extra_envs: &[(OsString, OsString)],
    probe_env_override: Option<&EnvFixState>,
    probe_timeout: Duration,
) -> Option<HashMap<String, String>> {
    for (k, v) in extra_envs {
        if k.to_string_lossy().eq_ignore_ascii_case("GIT_TEMPLATE_DIR") {
            let tpl_path = PathBuf::from(v);
            return tokio::task::spawn_blocking(move || {
                if tpl_path.is_dir() {
                    Some(collect_template_dir_sha256_map_sync(&tpl_path))
                } else {
                    None
                }
            })
            .await
            .ok()
            .flatten();
        }
    }

    static SYSTEM_GIT_TEMPLATES: OnceLock<HashMap<String, String>> = OnceLock::new();
    if probe_env_override.is_none() {
        if let Some(cached) = SYSTEM_GIT_TEMPLATES.get() {
            return Some(cached.clone());
        }
    }

    let tmp = ExclusiveTempDir::new("turret-git-tpl-probe").ok()?;
    let bare_dir = tmp.path().join("probe.git");
    let empty_cfg = tmp.path().join("empty.gitconfig");
    let env_state = probe_env_override
        .cloned()
        .unwrap_or_else(|| EnvFixState::shared().clone());
    let d0_isolated = env_state.is_d0_isolated();
    let isolated_gnupg_dir = if d0_isolated {
        let dir = tmp.path().join("gnupg");
        fs::create_dir_all(&dir).ok()?;
        fs::write(&empty_cfg, b"").ok()?;
        Some(dir)
    } else {
        // 非隔离生产模式保持既有探针行为（P2-01）
        let _ = fs::write(&empty_cfg, b"");
        None
    };
    let runner = ProcessRunner::new(env_state);
    let args = [
        OsString::from("init"),
        OsString::from("--bare"),
        OsString::from("--quiet"),
        bare_dir.as_os_str().to_os_string(),
    ];
    let arg_refs: Vec<&OsStr> = args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(tmp.path()),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("HOME", path_for_git_env(tmp.path()))
        .env("USERPROFILE", path_for_git_env(tmp.path()))
        .env("XDG_CONFIG_HOME", path_for_git_env(tmp.path()))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", path_for_git_env(&empty_cfg))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    if let Some(ref gnupg_dir) = isolated_gnupg_dir {
        cmd.env("GNUPGHOME", path_for_git_env(gnupg_dir))
            .env("GIT_CONFIG_SYSTEM", path_for_git_env(&empty_cfg));
    }

    let output = runner
        .run_command(cmd, None, Some(probe_timeout))
        .await
        .ok()?;
    if !output.success || output.timed_out || output.cancelled {
        return None;
    }
    let bare_for_scan = bare_dir.clone();
    let map =
        tokio::task::spawn_blocking(move || collect_template_dir_sha256_map_sync(&bare_for_scan))
            .await
            .ok()?;
    if probe_env_override.is_none() {
        let _ = SYSTEM_GIT_TEMPLATES.set(map.clone());
    }
    Some(map)
}
