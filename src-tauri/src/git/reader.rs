//! Git 纯只读扫描引擎：工作区/暂存区两列状态解析、Index 只读指纹、固定快照与原始 Diff（含 LFS / Filter 精准只读兜底）

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState, ProcessRunner};
use crate::git::state;
use crate::ipc::{
    sanitize_diagnostic, AppError, DiffBasis, DiffChunkSlice, DiffKind, DiffLine, DiffLineKind,
    DiffRequest, DiffResponse, DiffTruncatedReason, FileChangeStatus, FileStatusEntry, HeadKind,
    RepoOperationKind, RepoSnapshot,
};
use crate::platform::{self, AuthMode, ExclusiveTempDir, GitRawPath, PathResolutionMode};
use crate::repo_manager::RepoHandle;
use crate::thresholds::{
    count_line_chars, evaluate_chunk_limits, evaluate_diff_limits, DIFF_CHUNK_MAX_BYTES,
};

/// Git SHA-1 空树对象 OID（用于 Unborn 空仓库首次提交前的 Staged Diff 基准）
pub const EMPTY_TREE_OID: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Git SHA-256 空树对象 OID（用于使用 sha256 对象格式的 Unborn 仓库）
const EMPTY_TREE_OID_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

/// 只读 Git 扫描子进程超时上限（15 秒）
const READONLY_GIT_TIMEOUT: Duration = Duration::from_secs(15);

/// 扫描期间若仓库身份、HEAD、流程状态或 `.git/index` 指纹发生并发变化的最大重试次数
const MAX_SCAN_CONSISTENCY_RETRIES: usize = 3;

/// 符号引用最大解析深度，防止环形引用导致无限循环
const MAX_SYMBOLIC_REF_DEPTH: usize = 8;

/// 精准 Filter 降级恢复的最大迭代轮数
const MAX_FILTER_RECOVERY_ROUNDS: usize = 16;

/// 无法从 stderr 直接归因时允许逐驱动探测的最大候选数量
const MAX_SINGLE_DRIVER_PROBE_CANDIDATES: usize = 8;

/// 非 UTF-8 原始字节路径的无损可往返字符串编码前缀
const RAW_PATH_HEX_PREFIX: &str = "gitraw:";

/// 字面以 `gitraw:` 开头的合法 UTF-8 路径的无碰撞转义前缀（`l` 非十六进制字符，与 `<hex>` 永不碰撞）
const RAW_PATH_LIT_PREFIX: &str = "gitraw:lit:";

/// Git LFS 指针规范第一行魔数标识与规范最大体积（1024 字节）
const LFS_POINTER_VERSION_PREFIX: &[u8] = b"version https://git-lfs.github.com/spec/v1";
const MAX_LFS_POINTER_BYTES: u64 = 1_024;
const LFS_HEAD_PEEK_BYTES: usize = 512;

/// Git 二进制嗅探前缀窗口大小（与 Git `buffer_is_binary` 的 8000 字节约定一致）
const BINARY_SNIFF_LEN: usize = 8_000;

/// 扫描仓库内 `.gitattributes` 的安全上限（单文件 256 KiB、最大深度 8、最多遍历 4096 项）
const MAX_GITATTRIBUTES_FILE_BYTES: u64 = 256 * 1024;
const MAX_ATTRIBUTES_WALK_DEPTH: usize = 8;
const MAX_ATTRIBUTES_WALK_ENTRIES: usize = 4_096;

/// 计算 `worktree_fingerprint` 时单文件全量哈希阈值（4 MiB）与超大文件头尾采样窗口（64 KiB）
const MAX_WORKTREE_FINGERPRINT_FULL_BYTES: u64 = 4 * 1024 * 1024;
const WORKTREE_FINGERPRINT_SAMPLE_BYTES: usize = 64 * 1024;

/// 未跟踪文件与固定快照 blob 只读 Diff 的单文件内存全量读取上限（16 MiB）
const MAX_READONLY_DIFF_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// 超大未跟踪纯文本按需流式建索引与单分片寻址上限（64 MiB；超过该体积仍返回有界摘要而非报错）
const MAX_OVERSIZED_UNTRACKED_INDEX_BYTES: u64 = 64 * 1024 * 1024;

/// 扫描期每仓库单文件工作区指纹表上限与 Diff 会话缓存有界预算
const MAX_SCAN_WORKTREE_REPOS: usize = 64;
const MAX_SCAN_WORKTREE_TRACKED_FILES: usize = 16_384;
const MAX_DIFF_SOURCE_ANCHORS: usize = 256;
const MAX_CACHED_FILE_DIFFS: usize = 16;
const MAX_CACHED_FILE_DIFF_SINGLE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHED_FILE_DIFF_TOTAL_BYTES: usize = 24 * 1024 * 1024;

/// Unified Diff 标准无末尾换行标记文本
const NO_NEWLINE_TEXT: &str = "\\ No newline at end of file";

/// 全只读 Git 命令固定全局参数（严禁写可选锁、禁用隐式刷新 Index、强制字面量 pathspec、禁色、禁用 fsmonitor/C 转义/自动 GC）
const READONLY_GIT_GLOBAL_ARGS: &[&str] = &[
    "--no-optional-locks",
    "--literal-pathspecs",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.quotePath=false",
    "-c",
    "gc.auto=0",
    "-c",
    "diff.autoRefreshIndex=false",
    "-c",
    "color.ui=false",
];

/// `.git/index` 只读指纹（用于检测外部写入与版本推进，绝不修改 index）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFingerprint {
    pub exists: bool,
    pub byte_len: u64,
    pub modified_nanos: Option<u128>,
    pub content_hash: String,
}

impl IndexFingerprint {
    /// 仅按存在性、字节长度与内容哈希比较（忽略仅 mtime 变动，避免仅时间戳变化虚增 `index_version`）
    pub fn content_equals(&self, other: &Self) -> bool {
        self.exists == other.exists
            && self.byte_len == other.byte_len
            && self.content_hash == other.content_hash
    }
}

/// 固定 Index 快照中的单条不可变 Index 条目（源自纯只读 `git ls-files -s -z`）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedIndexEntry {
    pub repo_path: String,
    pub stage: u8,
    pub mode: u32,
    pub blob_oid: String,
}

/// 固定 Index 快照（供 10C.4 AI 上下文与固定基准只读 Diff 消费）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedIndexSnapshot {
    pub repo_id: String,
    pub worktree_path: String,
    pub git_dir_path: String,
    pub index_version: u64,
    pub head_kind: HeadKind,
    pub head_oid: Option<String>,
    pub index_fingerprint: IndexFingerprint,
    pub files: Vec<FileStatusEntry>,
    pub entries: Vec<FixedIndexEntry>,
    pub snapshot_id: String,
}

/// 单次完整只读扫描产物
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoScanResult {
    pub snapshot: RepoSnapshot,
    pub index_fingerprint: IndexFingerprint,
    pub fixed_index_snapshot: FixedIndexSnapshot,
    pub canonical_worktree_root: PathBuf,
    pub canonical_git_dir: PathBuf,
    pub canonical_common_dir: PathBuf,
    pub is_linked_worktree: bool,
    pub worktree_fingerprint: String,
    pub status_filter_degraded: bool,
    pub status_degraded_reason: Option<String>,
}

/// 原始 Diff 基准
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RawDiffBasis {
    Staged,
    Unstaged,
}

/// LFS / Filter 只读兜底元信息
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiffFallback {
    pub used_filter_fallback: bool,
    pub detected_lfs_pointer: bool,
    pub detected_attributes_filters: Vec<String>,
    pub reason: Option<String>,
}

/// 原始差异读取结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawDiffOutput {
    pub basis: RawDiffBasis,
    pub repo_path: Option<String>,
    pub raw_bytes: Vec<u8>,
    pub fallback: RawDiffFallback,
}

/// 判断单条文件状态是否处于半选状态（同一路径同时存在非冲突的已暂存变更与未暂存工作区变更，含 `D ` + `??` 删除暂存后工作区保留/重建）
pub fn is_partially_staged(entry: &FileStatusEntry) -> bool {
    !entry.is_conflicted
        && is_non_conflict_staged_change(entry.index_status)
        && is_non_conflict_worktree_change(entry.worktree_status)
}

fn is_non_conflict_staged_change(status: FileChangeStatus) -> bool {
    !matches!(
        status,
        FileChangeStatus::Unmodified | FileChangeStatus::Untracked | FileChangeStatus::Conflicted
    )
}

fn is_non_conflict_worktree_change(status: FileChangeStatus) -> bool {
    !matches!(
        status,
        FileChangeStatus::Unmodified | FileChangeStatus::Conflicted
    )
}

/// 纯只读计算 `<git_dir>/index` 指纹（不存在时 exists=false, byte_len=0, modified_nanos=None, content_hash="absent"）
pub fn compute_index_fingerprint(git_dir: &Path) -> Result<IndexFingerprint, AppError> {
    let index_path = git_dir.join("index");
    let mut file = match fs::File::open(&index_path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(IndexFingerprint {
                exists: false,
                byte_len: 0,
                modified_nanos: None,
                content_hash: "absent".to_string(),
            });
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to open git index file {}: {err}",
                index_path.display()
            )));
        }
    };

    let metadata = file.metadata().map_err(|err| {
        AppError::io_error(format!(
            "Failed to read git index metadata {}: {err}",
            index_path.display()
        ))
    })?;
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_nanos());

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut byte_len: u64 = 0;

    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                byte_len = byte_len.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to read git index bytes {}: {err}",
                    index_path.display()
                )));
            }
        }
    }

    Ok(IndexFingerprint {
        exists: true,
        byte_len,
        modified_nanos,
        content_hash: hasher.finalize_hex(),
    })
}

/// 将 Git 原始字节路径无损无碰撞编码为 `repo_path`：
/// - 普通合法 UTF-8 路径原样保留；
/// - 字面以 `gitraw:` 开头的合法 UTF-8 路径转义为 `gitraw:lit:<原串>`；
/// - 非 UTF-8 原始字节序列编码为 `gitraw:<hex>`（由于 `l` 非十六进制字符，二者 100% 永不碰撞）。
pub fn encode_repo_path_bytes(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(utf8) => {
            if utf8.starts_with(RAW_PATH_HEX_PREFIX) {
                format!("{RAW_PATH_LIT_PREFIX}{utf8}")
            } else {
                utf8.to_string()
            }
        }
        Err(_) => {
            let raw_path = GitRawPath::from_bytes(raw);
            format!("{RAW_PATH_HEX_PREFIX}{}", raw_path.raw_bytes_hex)
        }
    }
}

/// 将无碰撞编码的 `repo_path` 无损还原为 Git 原始字节序列，非法转义或畸形十六进制返回 `InvalidInput`
pub fn decode_repo_path_bytes(encoded: &str) -> Result<Vec<u8>, AppError> {
    if let Some(literal) = encoded.strip_prefix(RAW_PATH_LIT_PREFIX) {
        if literal.is_empty() {
            return Err(AppError::invalid_input(
                "Malformed empty gitraw:lit: repository path",
            ));
        }
        return Ok(literal.as_bytes().to_vec());
    }

    if let Some(hex) = encoded.strip_prefix(RAW_PATH_HEX_PREFIX) {
        if hex.is_empty() {
            return Err(AppError::invalid_input(
                "Malformed empty gitraw: hex repository path",
            ));
        }
        let raw = GitRawPath {
            raw_bytes_hex: hex.to_string(),
            display_lossy: String::new(),
        };
        return raw.to_bytes().map_err(|err| {
            AppError::invalid_input(format!("Malformed gitraw hex repository path: {err}"))
        });
    }

    Ok(encoded.as_bytes().to_vec())
}

/// 扫描前后用于完整区间一致性复核的仓库身份、HEAD、流程状态与 Index 指纹快照
#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoConsistencyAnchor {
    canonical_worktree_root: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
    is_linked_worktree: bool,
    head_kind: HeadKind,
    head_branch: Option<String>,
    head_oid: Option<String>,
    operation_kind: RepoOperationKind,
    operation_step: Option<u32>,
    operation_total: Option<u32>,
    index_fingerprint: IndexFingerprint,
}

/// 纯只读扫描仓库 HEAD / Index / 工作区，输出完整 RepoSnapshot、IndexFingerprint、FixedIndexSnapshot 与 worktree_fingerprint
pub async fn scan_repo_snapshot(
    repo_id: &str,
    worktree_path: &Path,
    state_version: u64,
    index_version: u64,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RepoScanResult, AppError> {
    check_cancelled(cancel, "Repository scan cancelled")?;

    let runner = ProcessRunner::new(env_state.clone());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        check_cancelled(cancel, "Repository scan cancelled")?;
        let scan_start_seq = NEXT_SCAN_WORKTREE_SEQ.fetch_add(1, Ordering::SeqCst);

        // 1. 扫描前边界：采集规范仓库身份、HEAD、流程状态与 Index 指纹
        let (before_paths, before_anchor) =
            probe_consistency_anchor(&runner, worktree_path, cancel).await?;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 2. 执行纯只读 `git status --porcelain=v1 -z -uall`（遇故障必需 filter 时执行精准驱动降级）
        let status_args = [
            OsString::from("status"),
            OsString::from("--porcelain=v1"),
            OsString::from("-z"),
            OsString::from("-uall"),
        ];
        let status_recovered = run_readonly_git_with_filter_recovery(
            &runner,
            &before_paths,
            &before_anchor.canonical_worktree_root,
            &status_args,
            &[],
            None,
            RawDiffBasis::Unstaged,
            cancel,
            READONLY_GIT_TIMEOUT,
            "git status",
        )
        .await?;

        let parsed = parse_porcelain_v1_z_entries(&status_recovered.output.stdout)?;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 3. 采集纯只读固定 Index 条目（`git ls-files -s -z` 不触碰工作区 filter）
        let ls_files_args = [
            OsString::from("ls-files"),
            OsString::from("-s"),
            OsString::from("-z"),
        ];
        let ls_output = run_readonly_git(
            &runner,
            &before_anchor.canonical_worktree_root,
            &[],
            &ls_files_args,
            cancel,
            READONLY_GIT_TIMEOUT,
        )
        .await?;
        if ls_output.cancelled {
            return Err(AppError::cancelled(
                None,
                "Repository scan cancelled while reading index entries",
                None,
                None,
            ));
        }
        if !ls_output.success {
            return Err(ls_output.to_git_error(
                &format!(
                    "git ls-files -s -z failed in {}",
                    before_anchor.canonical_worktree_root.display()
                ),
                None,
            ));
        }
        let fixed_entries = parse_ls_files_stage_z(&ls_output.stdout)?;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 4. 计算当前工作区变更文件确定性内容指纹（支持感知同一 Modified 文件的连续编辑与 P1-05 实时一致性校验）
        let wt_root_for_fp = before_anchor.canonical_worktree_root.clone();
        let files_for_fp = parsed.files.clone();
        let cancel_for_fp = cancel.cloned();
        let (worktree_fingerprint, scan_per_file_worktree) =
            tokio::task::spawn_blocking(move || {
                compute_worktree_fingerprint_with_targets(
                    &wt_root_for_fp,
                    &files_for_fp,
                    cancel_for_fp.as_ref(),
                )
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining worktree fingerprint calculation: {err}"
                ))
            })??;

        check_cancelled(cancel, "Repository scan cancelled")?;

        // 5. 扫描后边界：完整复核仓库规范身份、HEAD、流程状态与 Index 指纹，严禁拼装跨状态快照
        let (_after_paths, after_anchor) =
            probe_consistency_anchor(&runner, worktree_path, cancel).await?;

        if after_anchor != before_anchor {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(AppError::stale_state(
                format!(
                    "Repository state changed concurrently while scanning {} after {MAX_SCAN_CONSISTENCY_RETRIES} retries",
                    before_anchor.canonical_worktree_root.display()
                ),
                None,
                None,
                None,
            ));
        }

        let conflict_count = u32::try_from(parsed.conflicted_paths.len()).unwrap_or(u32::MAX);
        let allowed_actions = state::compute_allowed_actions(
            after_anchor.head_oid.as_deref(),
            after_anchor.operation_kind,
            conflict_count,
            parsed.has_staged_changes,
            parsed.has_unstaged_changes,
        );

        let worktree_str = after_anchor
            .canonical_worktree_root
            .to_string_lossy()
            .into_owned();
        let git_dir_str = after_anchor
            .canonical_git_dir
            .to_string_lossy()
            .into_owned();

        let snapshot_id = compute_fixed_snapshot_id(
            after_anchor.head_kind,
            after_anchor.head_oid.as_deref(),
            &after_anchor.index_fingerprint,
            &fixed_entries,
        );

        record_scan_worktree_targets(
            repo_id,
            ScanWorktreeRecord {
                start_seq: scan_start_seq,
                canonical_worktree_root: after_anchor.canonical_worktree_root.clone(),
                canonical_git_dir: after_anchor.canonical_git_dir.clone(),
                head_kind: after_anchor.head_kind,
                head_branch: after_anchor.head_branch.clone(),
                head_oid: after_anchor.head_oid.clone(),
                index_fingerprint_hash: after_anchor.index_fingerprint.content_hash.clone(),
                per_file: scan_per_file_worktree,
            },
        );

        let snapshot = RepoSnapshot {
            repo_id: repo_id.to_string(),
            worktree_path: worktree_str.clone(),
            git_dir_path: git_dir_str.clone(),
            state_version,
            index_version,
            head_kind: after_anchor.head_kind,
            head_branch: after_anchor.head_branch,
            head_oid: after_anchor.head_oid.clone(),
            operation_kind: after_anchor.operation_kind,
            operation_step: after_anchor.operation_step,
            operation_total: after_anchor.operation_total,
            conflict_count,
            conflicted_paths: parsed.conflicted_paths,
            files: parsed.files.clone(),
            allowed_actions,
        };

        let fixed_index_snapshot = FixedIndexSnapshot {
            repo_id: repo_id.to_string(),
            worktree_path: worktree_str,
            git_dir_path: git_dir_str,
            index_version,
            head_kind: after_anchor.head_kind,
            head_oid: after_anchor.head_oid,
            index_fingerprint: after_anchor.index_fingerprint.clone(),
            files: parsed.files,
            entries: fixed_entries,
            snapshot_id,
        };

        return Ok(RepoScanResult {
            snapshot,
            index_fingerprint: after_anchor.index_fingerprint,
            fixed_index_snapshot,
            canonical_worktree_root: after_anchor.canonical_worktree_root,
            canonical_git_dir: after_anchor.canonical_git_dir,
            canonical_common_dir: after_anchor.canonical_common_dir,
            is_linked_worktree: after_anchor.is_linked_worktree,
            worktree_fingerprint,
            status_filter_degraded: status_recovered.used_fallback,
            status_degraded_reason: status_recovered.reason,
        });
    }

    Err(AppError::stale_state(
        format!(
            "Repository state remained unstable while scanning {}",
            worktree_path.display()
        ),
        None,
        None,
        None,
    ))
}

/// 读取 Staged（HEAD -> Index，Unborn 时 EMPTY_TREE_OID -> Index）或 Unstaged（Index -> Worktree，含未跟踪文件）原始差异
pub async fn read_raw_diff(
    worktree_path: &Path,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    head_kind: HeadKind,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Raw diff read cancelled")?;

    let wt_owned = worktree_path.to_path_buf();
    let (paths, canonical_worktree_root) = tokio::task::spawn_blocking(move || {
        let paths = state::resolve_git_paths(&wt_owned)?;
        let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;
        Ok::<_, AppError>((paths, canon_wt))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining git path resolution: {err}"))
    })??;

    let validated = match repo_path {
        Some(path_str) => Some(validate_and_resolve_repo_path(
            &canonical_worktree_root,
            path_str,
        )?),
        None => None,
    };

    let runner = ProcessRunner::new(env_state.clone());

    read_raw_diff_resolved(
        &runner,
        &paths,
        &canonical_worktree_root,
        basis,
        repo_path,
        validated.as_ref(),
        head_kind,
        cancel,
    )
    .await
}

/// 基于不可变 `FixedIndexSnapshot` 读取精确原快照原始差异（外部改写 Index 时重构原对象差异或明确返回 `StaleState`）
pub async fn read_raw_diff_for_fixed_snapshot(
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot raw diff cancelled")?;

    let worktree_path = PathBuf::from(&fixed.worktree_path);
    let expected_git_dir = PathBuf::from(&fixed.git_dir_path);

    let wt_owned = worktree_path.clone();
    let expected_git_owned = expected_git_dir.clone();
    let snapshot_id_owned = fixed.snapshot_id.clone();
    let (paths, canonical_worktree_root, canonical_git_dir, current_index_fp) =
        tokio::task::spawn_blocking(move || {
            let paths = state::resolve_git_paths(&wt_owned)?;
            let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;
            let canon_git = canonicalize_path(&paths.git_dir, "git_dir")?;
            let expected_canon_git = canonicalize_path(&expected_git_owned, "fixed git_dir")
                .unwrap_or(expected_git_owned);
            if canon_git != expected_canon_git {
                return Err(AppError::stale_state(
                    format!(
                        "Repository identity drifted from fixed snapshot '{snapshot_id_owned}'"
                    ),
                    None,
                    None,
                    None,
                ));
            }
            let current_fp = compute_index_fingerprint(&canon_git)?;
            Ok::<_, AppError>((paths, canon_wt, canon_git, current_fp))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining fixed snapshot repository check: {err}"
            ))
        })??;

    let validated = match repo_path {
        Some(path_str) => Some(validate_and_resolve_repo_path(
            &canonical_worktree_root,
            path_str,
        )?),
        None => None,
    };

    let runner = ProcessRunner::new(env_state.clone());
    let index_unchanged = current_index_fp.content_equals(&fixed.index_fingerprint);

    match basis {
        RawDiffBasis::Staged => {
            let (cur_head_kind, _cur_branch, cur_head_oid) =
                probe_head_state_readonly(&runner, &paths, cancel).await?;
            let head_unchanged = cur_head_kind == fixed.head_kind && cur_head_oid == fixed.head_oid;

            if index_unchanged && head_unchanged {
                let output = read_raw_diff_resolved(
                    &runner,
                    &paths,
                    &canonical_worktree_root,
                    RawDiffBasis::Staged,
                    repo_path,
                    validated.as_ref(),
                    fixed.head_kind,
                    cancel,
                )
                .await?;

                // 读取完成后二次复核 Index 与 HEAD，若期间被并发改写则改由固定不可变对象重构
                let git_dir_after = canonical_git_dir.clone();
                let after_fp =
                    tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_after))
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining post-diff index fingerprint: {err}"
                            ))
                        })??;
                let (after_head_kind, _after_branch, after_head_oid) =
                    probe_head_state_readonly(&runner, &paths, cancel).await?;

                if after_fp.content_equals(&fixed.index_fingerprint)
                    && after_head_kind == fixed.head_kind
                    && after_head_oid == fixed.head_oid
                {
                    return Ok(output);
                }
            }

            // Index 或 HEAD 已被外部改写：严格基于不可变 `fixed.head_oid` 与 `fixed.entries` 重构原快照 Staged Diff
            reconstruct_fixed_staged_diff(
                &runner,
                &paths,
                fixed,
                repo_path,
                validated.as_ref(),
                cancel,
            )
            .await
        }
        RawDiffBasis::Unstaged => {
            if index_unchanged {
                let output = read_raw_diff_resolved(
                    &runner,
                    &paths,
                    &canonical_worktree_root,
                    RawDiffBasis::Unstaged,
                    repo_path,
                    validated.as_ref(),
                    fixed.head_kind,
                    cancel,
                )
                .await?;

                let git_dir_after = canonical_git_dir.clone();
                let after_fp =
                    tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_after))
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining post-diff index fingerprint: {err}"
                            ))
                        })??;
                if after_fp.content_equals(&fixed.index_fingerprint) {
                    return Ok(output);
                }
            }

            // 外部已改写 Index：全仓无法保证一致性返回 StaleState；单路径基于固定 blob_oid 与工作区只读对比
            let Some(valid_target) = validated.as_ref() else {
                return Err(AppError::stale_state(
                    format!(
                        "Git index changed after fixed snapshot '{}' was captured; whole-repo unstaged diff cannot be served consistently",
                        fixed.snapshot_id
                    ),
                    None,
                    None,
                    None,
                ));
            };

            reconstruct_fixed_single_unstaged_diff(
                &runner,
                &paths,
                &canonical_worktree_root,
                fixed,
                repo_path.expect("validated implies repo_path is Some"),
                valid_target,
                cancel,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn read_raw_diff_resolved(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    canonical_worktree_root: &Path,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    validated: Option<&ValidatedRepoPath>,
    head_kind: HeadKind,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    let path_spec_os = validated.map(|v| v.os_path_spec.as_os_str());

    // 未跟踪单文件 Unstaged Diff：走安全只读的空侧 `/dev/null` 到工作区文件统一差异路径
    if basis == RawDiffBasis::Unstaged {
        if let Some(valid_target) = validated {
            let is_tracked = is_path_tracked_in_index(
                runner,
                canonical_worktree_root,
                &valid_target.os_path_spec,
                cancel,
            )
            .await?;
            if !is_tracked {
                return read_untracked_file_raw_diff(
                    runner,
                    paths,
                    canonical_worktree_root,
                    repo_path.expect("validated implies repo_path is Some"),
                    valid_target,
                    cancel,
                )
                .await;
            }
        }
    }

    // 先按 Staged/Unstaged 分离语义发现属性过滤驱动（绝不修改工作区或 Index）
    let mut detected_filters = discover_attributes_filters(
        runner,
        paths,
        canonical_worktree_root,
        basis,
        path_spec_os,
        cancel,
    )
    .await?;

    let empty_tree_oid = select_empty_tree_oid(&paths.git_dir, &paths.common_dir);
    let diff_args = build_raw_diff_args(basis, head_kind, empty_tree_oid, path_spec_os);

    let recovered = run_readonly_git_with_filter_recovery(
        runner,
        paths,
        canonical_worktree_root,
        &diff_args,
        &detected_filters,
        path_spec_os,
        basis,
        cancel,
        READONLY_GIT_TIMEOUT,
        "git diff",
    )
    .await?;

    if detected_filters.is_empty() && !recovered.overridden_filters.is_empty() {
        detected_filters = recovered.overridden_filters.iter().cloned().collect();
    }

    let detected_lfs_pointer = detect_lfs_pointer_for_basis(
        runner,
        canonical_worktree_root,
        basis,
        &recovered.output.stdout,
        validated,
        cancel,
    )
    .await?;

    Ok(RawDiffOutput {
        basis,
        repo_path: repo_path.map(ToString::to_string),
        raw_bytes: recovered.output.stdout,
        fallback: RawDiffFallback {
            used_filter_fallback: recovered.used_fallback,
            detected_lfs_pointer,
            detected_attributes_filters: detected_filters,
            reason: recovered.reason,
        },
    })
}

/// 基于固定快照的不可变 `head_oid` 树对象与 `fixed.entries` 重构 Staged Diff（绝不读取已变动的新 Index）
async fn reconstruct_fixed_staged_diff(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    fixed: &FixedIndexSnapshot,
    repo_path: Option<&str>,
    validated: Option<&ValidatedRepoPath>,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot staged diff cancelled")?;

    let canonical_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;

    // 按 stage 收集固定 Index 条目映射
    let mut fixed_stage0: BTreeMap<String, &FixedIndexEntry> = BTreeMap::new();
    let mut conflicted_paths: BTreeSet<String> = BTreeSet::new();
    for entry in &fixed.entries {
        if entry.stage == 0 {
            fixed_stage0.insert(entry.repo_path.clone(), entry);
        } else {
            conflicted_paths.insert(entry.repo_path.clone());
        }
    }

    let mut raw_bytes = Vec::new();
    let mut detected_lfs_pointer = false;

    if let Some(valid_target) = validated {
        let canonical_key = encode_repo_path_bytes(&valid_target.raw_bytes);
        if conflicted_paths.contains(&canonical_key) && !fixed_stage0.contains_key(&canonical_key) {
            return Err(AppError::stale_state(
                format!(
                    "Path '{canonical_key}' was unmerged in fixed snapshot '{}' and cannot produce a clean staged diff after index mutation",
                    fixed.snapshot_id
                ),
                None,
                None,
                None,
            ));
        }

        let head_entry = match fixed.head_oid.as_deref() {
            Some(head_oid) => {
                let tree_map = read_head_tree_entries(
                    runner,
                    &canonical_wt,
                    head_oid,
                    Some(valid_target.os_path_spec.as_os_str()),
                    cancel,
                )
                .await?;
                tree_map.get(&canonical_key).cloned()
            }
            None => None,
        };
        let index_entry = fixed_stage0.get(&canonical_key).map(|e| TreeBlobEntry {
            mode: e.mode,
            oid: e.blob_oid.clone(),
        });

        if head_entry != index_entry {
            let (chunk, is_lfs) = build_fixed_pair_diff(
                runner,
                &canonical_wt,
                &valid_target.raw_bytes,
                head_entry.as_ref(),
                index_entry.as_ref(),
                cancel,
            )
            .await?;
            raw_bytes.extend_from_slice(&chunk);
            detected_lfs_pointer |= is_lfs;
        } else if let Some(idx_blob) = index_entry.as_ref() {
            if idx_blob.mode != 0o160000 {
                if let Some(head_peek) =
                    read_git_blob_prefix_if_small(runner, &canonical_wt, &idx_blob.oid, cancel)
                        .await?
                {
                    detected_lfs_pointer |=
                        contains_subslice(&head_peek, LFS_POINTER_VERSION_PREFIX);
                }
            }
        }
    } else {
        let head_tree = match fixed.head_oid.as_deref() {
            Some(head_oid) => {
                read_head_tree_entries(runner, &canonical_wt, head_oid, None, cancel).await?
            }
            None => BTreeMap::new(),
        };

        let mut all_paths: BTreeSet<String> = head_tree.keys().cloned().collect();
        for key in fixed_stage0.keys() {
            all_paths.insert(key.clone());
        }

        for path_key in all_paths {
            check_cancelled(cancel, "Fixed snapshot staged diff cancelled")?;
            // 跳过原固定快照中处于未合并冲突态且无 stage 0 的路径，避免误生成虚假删除 diff
            if conflicted_paths.contains(&path_key) && !fixed_stage0.contains_key(&path_key) {
                continue;
            }
            let head_entry = head_tree.get(&path_key);
            let index_entry = fixed_stage0.get(&path_key).map(|e| TreeBlobEntry {
                mode: e.mode,
                oid: e.blob_oid.clone(),
            });
            if head_entry == index_entry.as_ref() {
                continue;
            }
            let raw_path_bytes = decode_repo_path_bytes(&path_key)?;
            let (chunk, is_lfs) = build_fixed_pair_diff(
                runner,
                &canonical_wt,
                &raw_path_bytes,
                head_entry,
                index_entry.as_ref(),
                cancel,
            )
            .await?;
            raw_bytes.extend_from_slice(&chunk);
            detected_lfs_pointer |= is_lfs;
        }
    }

    if !detected_lfs_pointer && contains_subslice(&raw_bytes, LFS_POINTER_VERSION_PREFIX) {
        detected_lfs_pointer = true;
    }

    Ok(RawDiffOutput {
        basis: RawDiffBasis::Staged,
        repo_path: repo_path.map(ToString::to_string),
        raw_bytes,
        fallback: RawDiffFallback {
            used_filter_fallback: false,
            detected_lfs_pointer,
            detected_attributes_filters: Vec::new(),
            reason: None,
        },
    })
}

/// 外部改写 Index 后，单路径 Unstaged Diff 基于固定快照 `fixed.entries` 中的 `blob_oid` 与当前工作区文件只读对比
async fn reconstruct_fixed_single_unstaged_diff(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    canonical_worktree_root: &Path,
    fixed: &FixedIndexSnapshot,
    repo_path: &str,
    valid_target: &ValidatedRepoPath,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot unstaged diff cancelled")?;

    let canonical_key = encode_repo_path_bytes(&valid_target.raw_bytes);
    let stage0_entry = fixed
        .entries
        .iter()
        .find(|e| e.stage == 0 && e.repo_path == canonical_key);
    let has_conflict_stage = fixed
        .entries
        .iter()
        .any(|e| e.stage != 0 && e.repo_path == canonical_key);

    if stage0_entry.is_none() && has_conflict_stage {
        return Err(AppError::stale_state(
            format!(
                "Path '{canonical_key}' was unmerged in fixed snapshot '{}' and index has changed",
                fixed.snapshot_id
            ),
            None,
            None,
            None,
        ));
    }

    // 若原固定快照中该路径未在 Index 中跟踪，则走安全未跟踪文件只读 Diff
    let Some(entry) = stage0_entry else {
        return read_untracked_file_raw_diff(
            runner,
            paths,
            canonical_worktree_root,
            repo_path,
            valid_target,
            cancel,
        )
        .await;
    };

    if entry.mode == 0o160000 {
        return Err(AppError::stale_state(
            format!(
                "Gitlink path '{canonical_key}' cannot be diffed against worktree after index mutation in fixed snapshot '{}'",
                fixed.snapshot_id
            ),
            None,
            None,
            None,
        ));
    }

    let left_bytes = read_git_blob_by_oid_for_fixed_snapshot(
        runner,
        canonical_worktree_root,
        &entry.blob_oid,
        cancel,
    )
    .await?;

    let wt_root_owned = canonical_worktree_root.to_path_buf();
    let rel_owned = valid_target.rel_path.clone();
    let wt_state = tokio::task::spawn_blocking(move || {
        read_worktree_file_for_diff(&wt_root_owned, &rel_owned)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining worktree file read task: {err}"))
    })??;

    let display_path = format_git_diff_path(&valid_target.raw_bytes);
    let left_short = short_oid(&entry.blob_oid);

    let (raw_bytes, detected_lfs_pointer) = match wt_state {
        WorktreeFileForDiff::Missing => {
            let diff = build_deleted_bytes_diff(&display_path, entry.mode, left_short, &left_bytes);
            let lfs = contains_subslice(&diff, LFS_POINTER_VERSION_PREFIX);
            (diff, lfs)
        }
        WorktreeFileForDiff::Regular { mode, bytes } => {
            let lfs_in_wt = contains_subslice(
                &bytes[..bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            );
            let diff = if left_bytes == bytes {
                if entry.mode == mode {
                    Vec::new()
                } else {
                    format!(
                        "diff --git a/{display_path} b/{display_path}\nold mode {:06o}\nnew mode {:06o}\n",
                        entry.mode, mode
                    )
                    .into_bytes()
                }
            } else {
                diff_two_byte_slices_with_git_no_index(
                    runner,
                    &display_path,
                    entry.mode,
                    left_short,
                    &left_bytes,
                    mode,
                    "0000000",
                    &bytes,
                    cancel,
                )
                .await?
            };
            let lfs = lfs_in_wt || contains_subslice(&diff, LFS_POINTER_VERSION_PREFIX);
            (diff, lfs)
        }
    };

    Ok(RawDiffOutput {
        basis: RawDiffBasis::Unstaged,
        repo_path: Some(repo_path.to_string()),
        raw_bytes,
        fallback: RawDiffFallback {
            used_filter_fallback: false,
            detected_lfs_pointer,
            detected_attributes_filters: Vec::new(),
            reason: None,
        },
    })
}

/// 仓库一致性锚点探针（只读解析路径、规范身份、HEAD、进行中操作与 Index 指纹）
async fn probe_consistency_anchor(
    runner: &ProcessRunner,
    worktree_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(state::RepoGitPaths, RepoConsistencyAnchor), AppError> {
    check_cancelled(cancel, "Repository consistency probe cancelled")?;

    let wt_owned = worktree_path.to_path_buf();
    let (paths, canon_wt, canon_git, canon_common, op_kind, op_step, op_total, index_fp) =
        tokio::task::spawn_blocking(move || {
            let paths = state::resolve_git_paths(&wt_owned)?;
            let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;
            let canon_git = canonicalize_path(&paths.git_dir, "git_dir")?;
            let canon_common = canonicalize_path(&paths.common_dir, "common_dir")?;
            let (op_kind, op_step, op_total) = probe_operation_state_readonly(&canon_git)?;
            let index_fp = compute_index_fingerprint(&canon_git)?;
            Ok::<_, AppError>((
                paths,
                canon_wt,
                canon_git,
                canon_common,
                op_kind,
                op_step,
                op_total,
                index_fp,
            ))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining repository anchor probe: {err}"))
        })??;

    let (head_kind, head_branch, head_oid) =
        probe_head_state_readonly(runner, &paths, cancel).await?;

    let anchor = RepoConsistencyAnchor {
        canonical_worktree_root: canon_wt,
        canonical_git_dir: canon_git,
        canonical_common_dir: canon_common,
        is_linked_worktree: paths.is_linked_worktree,
        head_kind,
        head_branch,
        head_oid,
        operation_kind: op_kind,
        operation_step: op_step,
        operation_total: op_total,
        index_fingerprint: index_fp,
    };

    Ok((paths, anchor))
}

/// 纯只读探测仓库 HEAD 状态（直接读取 files 引用后端，非 files / reftable / `.invalid` 时回退只读 Git CLI，绝不运行 `git status`）
async fn probe_head_state_readonly(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    cancel: Option<&CancellationToken>,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    check_cancelled(cancel, "HEAD probe cancelled")?;

    let paths_clone = paths.clone();
    let local_probe =
        tokio::task::spawn_blocking(move || try_probe_head_files_backend(&paths_clone))
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining HEAD probe: {err}"))
            })??;

    match local_probe {
        HeadFilesProbe::Resolved(kind, branch, oid) => Ok((kind, branch, oid)),
        HeadFilesProbe::NeedCli {
            invalid_placeholder_without_backend,
        } => {
            probe_head_via_readonly_cli(
                runner,
                &paths.worktree_root,
                invalid_placeholder_without_backend,
                cancel,
            )
            .await
        }
    }
}

enum HeadFilesProbe {
    Resolved(HeadKind, Option<String>, Option<String>),
    NeedCli {
        invalid_placeholder_without_backend: bool,
    },
}

fn try_probe_head_files_backend(paths: &state::RepoGitPaths) -> Result<HeadFilesProbe, AppError> {
    if has_non_files_ref_backend(paths) {
        return Ok(HeadFilesProbe::NeedCli {
            invalid_placeholder_without_backend: false,
        });
    }

    let head_path = paths.git_dir.join("HEAD");
    let raw_head = fs::read(&head_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read HEAD file {}: {err}",
            head_path.display()
        ))
    })?;
    let trimmed_head = trim_ascii_bytes(&raw_head);
    if trimmed_head.is_empty() {
        return Err(AppError::invalid_input(format!(
            "HEAD file is empty: {}",
            head_path.display()
        )));
    }

    if let Some(target_bytes) = parse_symbolic_ref_target_bytes(trimmed_head) {
        if is_invalid_ref_placeholder(target_bytes) {
            return Ok(HeadFilesProbe::NeedCli {
                invalid_placeholder_without_backend: true,
            });
        }
        let Ok(target) = std::str::from_utf8(target_bytes) else {
            return Ok(HeadFilesProbe::NeedCli {
                invalid_placeholder_without_backend: false,
            });
        };
        let head_branch = target
            .strip_prefix("refs/heads/")
            .filter(|branch| !branch.is_empty())
            .map(ToString::to_string);
        let resolved_oid = resolve_ref_target_files(paths, target)?;
        let head_kind = if resolved_oid.is_some() {
            HeadKind::Normal
        } else {
            HeadKind::Unborn
        };
        return Ok(HeadFilesProbe::Resolved(
            head_kind,
            head_branch,
            resolved_oid,
        ));
    }

    if is_valid_oid_bytes(trimmed_head) {
        let oid = std::str::from_utf8(trimmed_head)
            .expect("ASCII hex OID is valid UTF-8")
            .to_ascii_lowercase();
        return Ok(HeadFilesProbe::Resolved(
            HeadKind::Detached,
            None,
            Some(oid),
        ));
    }

    Err(AppError::invalid_input(format!(
        "Unrecognized HEAD contents in {}",
        head_path.display()
    )))
}

async fn probe_head_via_readonly_cli(
    runner: &ProcessRunner,
    worktree_root: &Path,
    invalid_placeholder_without_backend: bool,
    cancel: Option<&CancellationToken>,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let sym_args = [
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("HEAD"),
    ];
    let sym_out = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &sym_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if sym_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "HEAD probe cancelled",
            None,
            None,
        ));
    }

    let (is_symbolic, head_branch) = if sym_out.success {
        let raw_target = trim_ascii_bytes(&sym_out.stdout);
        if is_invalid_ref_placeholder(raw_target) {
            return Err(AppError::invalid_input(format!(
                "HEAD points to invalid ref placeholder without an active ref backend in {}",
                worktree_root.display()
            )));
        }
        let target_str = String::from_utf8_lossy(raw_target);
        let branch = target_str
            .strip_prefix("refs/heads/")
            .filter(|b| !b.is_empty())
            .map(ToString::to_string);
        (true, branch)
    } else if sym_out.status_code == Some(1) {
        (false, None)
    } else if invalid_placeholder_without_backend {
        return Err(AppError::invalid_input(format!(
            "HEAD points to invalid ref placeholder without an active ref backend in {}",
            worktree_root.display()
        )));
    } else {
        return Err(sym_out.to_git_error(
            &format!("git symbolic-ref failed in {}", worktree_root.display()),
            None,
        ));
    };

    let rev_args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from("HEAD"),
    ];
    let rev_out = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &rev_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if rev_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "HEAD probe cancelled",
            None,
            None,
        ));
    }

    let head_oid = if rev_out.success {
        let raw_oid = trim_ascii_bytes(&rev_out.stdout);
        if !is_valid_oid_bytes(raw_oid) {
            return Err(AppError::invalid_input(format!(
                "git rev-parse returned malformed OID in {}",
                worktree_root.display()
            )));
        }
        Some(
            std::str::from_utf8(raw_oid)
                .expect("ASCII hex OID is valid UTF-8")
                .to_ascii_lowercase(),
        )
    } else if rev_out.status_code == Some(1) {
        None
    } else if invalid_placeholder_without_backend {
        return Err(AppError::invalid_input(format!(
            "HEAD points to invalid ref placeholder without an active ref backend in {}",
            worktree_root.display()
        )));
    } else {
        return Err(rev_out.to_git_error(
            &format!("git rev-parse failed in {}", worktree_root.display()),
            None,
        ));
    };

    match (is_symbolic, head_oid) {
        (true, Some(oid)) => Ok((HeadKind::Normal, head_branch, Some(oid))),
        (true, None) => Ok((HeadKind::Unborn, head_branch, None)),
        (false, Some(oid)) => Ok((HeadKind::Detached, None, Some(oid))),
        (false, None) => Err(AppError::invalid_input(format!(
            "HEAD is neither a valid commit nor a symbolic ref in {}",
            worktree_root.display()
        ))),
    }
}

fn has_non_files_ref_backend(paths: &state::RepoGitPaths) -> bool {
    paths.git_dir.join("reftable").is_dir()
        || paths.common_dir.join("reftable").is_dir()
        || config_uses_non_files_ref_storage(&paths.common_dir)
        || (paths.git_dir != paths.common_dir && config_uses_non_files_ref_storage(&paths.git_dir))
}

fn config_uses_non_files_ref_storage(dir: &Path) -> bool {
    let Ok(bytes) = fs::read(dir.join("config")) else {
        return false;
    };
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close_idx) = line.iter().position(|&b| b == b']') {
                in_extensions =
                    trim_ascii_bytes(&line[1..close_idx]).eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq_idx) = line.iter().position(|&b| b == b'=') {
            let key = trim_ascii_bytes(&line[..eq_idx]);
            if key.eq_ignore_ascii_case(b"refstorage") {
                let raw_val = &line[eq_idx + 1..];
                let val_part = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                let val = trim_ascii_bytes(val_part);
                if !val.is_empty() && !val.eq_ignore_ascii_case(b"files") {
                    return true;
                }
            }
        }
    }
    false
}

fn resolve_ref_target_files(
    paths: &state::RepoGitPaths,
    initial_target: &str,
) -> Result<Option<String>, AppError> {
    let mut current = initial_target.to_string();

    for _depth in 0..MAX_SYMBOLIC_REF_DEPTH {
        if !is_safe_ref_name(&current) {
            return Err(AppError::invalid_input(format!(
                "Unsafe or malformed git ref target: {current}"
            )));
        }

        if let Some(loose_bytes) = read_loose_ref_bytes(paths, &current)? {
            let trimmed = trim_ascii_bytes(&loose_bytes);
            if let Some(next_target_bytes) = parse_symbolic_ref_target_bytes(trimmed) {
                let next_target = std::str::from_utf8(next_target_bytes).map_err(|_| {
                    AppError::invalid_input(format!("Non-UTF-8 symbolic ref target in '{current}'"))
                })?;
                current = next_target.to_string();
                continue;
            }
            if is_valid_oid_bytes(trimmed) {
                let oid = std::str::from_utf8(trimmed)
                    .expect("ASCII hex OID is valid UTF-8")
                    .to_ascii_lowercase();
                return Ok(Some(oid));
            }
            return Err(AppError::invalid_input(format!(
                "Malformed OID in loose ref '{current}'"
            )));
        }

        if let Some(packed_oid) = lookup_packed_ref(paths, &current)? {
            return Ok(Some(packed_oid));
        }

        return Ok(None);
    }

    Err(AppError::invalid_input(format!(
        "Symbolic ref chain exceeded maximum depth of {MAX_SYMBOLIC_REF_DEPTH}"
    )))
}

fn read_loose_ref_bytes_at(base_dir: &Path, ref_name: &str) -> Result<Option<Vec<u8>>, AppError> {
    let mut candidate = base_dir.to_path_buf();
    for segment in ref_name.split('/') {
        candidate.push(segment);
    }
    if candidate.is_file() {
        let bytes = fs::read(&candidate).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read loose ref {}: {err}",
                candidate.display()
            ))
        })?;
        return Ok(Some(bytes));
    }
    Ok(None)
}

fn read_loose_ref_bytes(
    paths: &state::RepoGitPaths,
    ref_name: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    if let Some(bytes) = read_loose_ref_bytes_at(&paths.git_dir, ref_name)? {
        return Ok(Some(bytes));
    }
    if paths.common_dir != paths.git_dir {
        if let Some(bytes) = read_loose_ref_bytes_at(&paths.common_dir, ref_name)? {
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

fn lookup_packed_ref(
    paths: &state::RepoGitPaths,
    ref_name: &str,
) -> Result<Option<String>, AppError> {
    let ref_bytes = ref_name.as_bytes();
    let common_packed = paths.common_dir.join("packed-refs");
    if common_packed.is_file() {
        let content = fs::read(&common_packed).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read packed-refs {}: {err}",
                common_packed.display()
            ))
        })?;
        if let Some(oid) = state::find_in_packed_refs_bytes(&content, ref_bytes) {
            return Ok(Some(oid));
        }
    }
    if paths.git_dir != paths.common_dir {
        let local_packed = paths.git_dir.join("packed-refs");
        if local_packed.is_file() {
            let content = fs::read(&local_packed).map_err(|err| {
                AppError::io_error(format!(
                    "Failed to read local packed-refs {}: {err}",
                    local_packed.display()
                ))
            })?;
            if let Some(oid) = state::find_in_packed_refs_bytes(&content, ref_bytes) {
                return Ok(Some(oid));
            }
        }
    }
    Ok(None)
}

fn parse_symbolic_ref_target_bytes(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii_bytes(raw);
    let is_ref_prefix = trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ref:"));
    if !is_ref_prefix {
        return None;
    }
    let target = trim_ascii_bytes(&trimmed[4..]);
    (!target.is_empty()).then_some(target)
}

fn is_invalid_ref_placeholder(target: &[u8]) -> bool {
    target == b"refs/heads/.invalid" || target.ends_with(b"/.invalid")
}

fn is_safe_ref_name(target: &str) -> bool {
    if target.is_empty()
        || target.starts_with('/')
        || target.starts_with('\\')
        || target.contains('\0')
        || target.contains('\\')
    {
        return false;
    }
    target
        .split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn is_valid_oid_bytes(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

/// 严格按 `Rebasing > Merging > CherryPicking > Reverting > None` 优先级只读探测进行中仓库操作
fn probe_operation_state_readonly(
    git_dir: &Path,
) -> Result<(RepoOperationKind, Option<u32>, Option<u32>), AppError> {
    let rebase_merge = git_dir.join("rebase-merge");
    if rebase_merge.is_dir() {
        let step = read_u32_file(&rebase_merge.join("msgnum"));
        let total = read_u32_file(&rebase_merge.join("end"));
        return Ok((RepoOperationKind::Rebasing, step, total));
    }

    let rebase_apply = git_dir.join("rebase-apply");
    if rebase_apply.is_dir() {
        if rebase_apply.join("applying").is_file() {
            return Err(AppError::invalid_input(
                "Unsupported git am operation in progress (rebase-apply/applying); please continue, skip, or abort using native git am",
            ));
        }
        if rebase_apply.join("rebasing").is_file() {
            let step = read_u32_file(&rebase_apply.join("next"));
            let total = read_u32_file(&rebase_apply.join("last"));
            return Ok((RepoOperationKind::Rebasing, step, total));
        }
        return Err(AppError::invalid_input(
            "Unsupported or incomplete rebase-apply operation in progress (missing rebase-apply/rebasing)",
        ));
    }

    if git_dir.join("MERGE_HEAD").is_file() {
        return Ok((RepoOperationKind::Merging, None, None));
    }
    if git_dir.join("CHERRY_PICK_HEAD").is_file() {
        return Ok((RepoOperationKind::CherryPicking, None, None));
    }
    if git_dir.join("REVERT_HEAD").is_file() {
        return Ok((RepoOperationKind::Reverting, None, None));
    }
    if let Some(op_kind) = probe_sequencer_todo_operation(git_dir) {
        return Ok((op_kind, None, None));
    }
    Ok((RepoOperationKind::None, None, None))
}

fn read_u32_file(path: &Path) -> Option<u32> {
    let content = fs::read_to_string(path).ok()?;
    content.trim().parse::<u32>().ok()
}

fn probe_sequencer_todo_operation(git_dir: &Path) -> Option<RepoOperationKind> {
    let todo_path = git_dir.join("sequencer").join("todo");
    let bytes = fs::read(&todo_path).ok()?;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let verb_end = line
            .iter()
            .position(|b| b.is_ascii_whitespace())
            .unwrap_or(line.len());
        let verb = &line[..verb_end];
        if verb == b"pick" || verb == b"p" {
            return Some(RepoOperationKind::CherryPicking);
        }
        if verb == b"revert" {
            return Some(RepoOperationKind::Reverting);
        }
    }
    None
}

/// 组装带全套防写入与防颜色污染参数的只读 Git 子进程并异步执行
async fn run_readonly_git(
    runner: &ProcessRunner,
    worktree_root: &Path,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let mut full_args: Vec<OsString> = Vec::with_capacity(
        READONLY_GIT_GLOBAL_ARGS.len() + extra_global_args.len() + subcommand_args.len(),
    );
    for arg in READONLY_GIT_GLOBAL_ARGS {
        full_args.push(OsString::from(arg));
    }
    full_args.extend(extra_global_args.iter().cloned());
    full_args.extend(subcommand_args.iter().cloned());

    let arg_refs: Vec<&OsStr> = full_args.iter().map(OsString::as_os_str).collect();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_OPTIONAL_LOCKS", "0");

    runner.run_command(cmd, cancel, Some(timeout)).await
}

fn check_cancelled(cancel: Option<&CancellationToken>, message: &str) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(None, message, None, None));
    }
    Ok(())
}

fn canonicalize_path(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    fs::canonicalize(path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize {label} {}: {err}",
            path.display()
        ))
    })
}

/// 经严格仓内相对路径校验的解码路径
#[derive(Debug, Clone)]
struct ValidatedRepoPath {
    raw_bytes: Vec<u8>,
    rel_path: PathBuf,
    os_path_spec: OsString,
}

/// 解码并纯词法校验 `repo_path` 是否为仓内合法相对路径（拒绝空路径、NUL、绝对路径、盘符前缀与 `..`/`.` 段）
fn validate_repo_path_syntax(encoded_repo_path: &str) -> Result<(Vec<u8>, PathBuf), AppError> {
    if encoded_repo_path.is_empty() {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    let raw_bytes = decode_repo_path_bytes(encoded_repo_path)?;
    if raw_bytes.is_empty() {
        return Err(AppError::invalid_input(
            "Decoded repository path cannot be empty",
        ));
    }
    if raw_bytes.contains(&0) {
        return Err(AppError::invalid_input(
            "Repository path cannot contain NUL bytes",
        ));
    }
    if raw_bytes[0] == b'/' || raw_bytes.starts_with(b"\\\\") {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return Err(AppError::invalid_input(
            "Repository path cannot contain a drive letter prefix",
        ));
    }

    // 校验按 `/` 或 `\` 拆分的路径段（拒绝空段、`.`、`..`，并在跨平台下阻断 `..\` 穿越）
    for seg in raw_bytes.split(|&b| b == b'/') {
        if seg.is_empty() || seg == b"." || seg == b".." {
            return Err(AppError::invalid_input(
                "Repository path contains invalid or parent-traversal segment",
            ));
        }
    }
    if raw_bytes
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"..")
    {
        return Err(AppError::invalid_input(
            "Repository path cannot contain parent-directory traversal segment",
        ));
    }

    let rel_path = platform::path_buf_from_raw_bytes(&raw_bytes).map_err(|err| {
        AppError::invalid_input(format!("Invalid repository path encoding: {err}"))
    })?;
    if rel_path.is_absolute() {
        return Err(AppError::invalid_input(
            "Repository path must be relative to the worktree root",
        ));
    }

    let mut comp_count = 0usize;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(_) => {
                comp_count += 1;
            }
            Component::ParentDir
            | Component::CurDir
            | Component::RootDir
            | Component::Prefix(_) => {
                return Err(AppError::invalid_input(
                    "Repository path must contain only normal relative path segments",
                ));
            }
        }
    }
    if comp_count == 0 {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    Ok((raw_bytes, rel_path))
}

/// 解码 `repo_path` 并严格校验为仓内合法相对路径（拒绝空路径、NUL、绝对路径、盘符前缀、`..` 段、以及穿过符号链接目录越界）
fn validate_and_resolve_repo_path(
    canonical_worktree_root: &Path,
    encoded_repo_path: &str,
) -> Result<ValidatedRepoPath, AppError> {
    let (raw_bytes, rel_path) = validate_repo_path_syntax(encoded_repo_path)?;

    // 检查祖先目录段是否存在指向仓外的符号链接穿越（Git 中符号链接只能作为叶节点，不能作为目录前缀穿越）
    ensure_no_symlink_parent_traversal(canonical_worktree_root, &rel_path)?;

    let os_path_spec = rel_path.as_os_str().to_os_string();
    Ok(ValidatedRepoPath {
        raw_bytes,
        rel_path,
        os_path_spec,
    })
}

/// 校验 `rel_path` 的所有父目录段均不是符号链接且不逃出 `canonical_worktree_root`
fn ensure_no_symlink_parent_traversal(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<(), AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.len() <= 1 {
        return Ok(());
    }

    let mut cursor = canonical_worktree_root.to_path_buf();
    for seg in &components[..components.len() - 1] {
        cursor.push(seg);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AppError::invalid_input(
                        "Repository path traverses a symbolic link directory",
                    ));
                }
                if meta.is_dir() {
                    if let Ok(canon_dir) = fs::canonicalize(&cursor) {
                        if !canon_dir.starts_with(canonical_worktree_root) {
                            return Err(AppError::invalid_input(
                                "Repository path escapes worktree root",
                            ));
                        }
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => break,
            Err(_) => break,
        }
    }
    Ok(())
}

/// `git status --porcelain=v1 -z -uall` 解析后的完整文件与汇总信息
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ParsedStatusEntries {
    files: Vec<FileStatusEntry>,
    conflicted_paths: Vec<String>,
    has_staged_changes: bool,
    has_unstaged_changes: bool,
}

/// 解析 `git status --porcelain=v1 -z -uall` 原始字节输出（保留无碰撞编码路径，并按原始字节路径合并同路径 `D ` + `??` 等记录）
fn parse_porcelain_v1_z_entries(stdout: &[u8]) -> Result<ParsedStatusEntries, AppError> {
    let mut parsed = ParsedStatusEntries::default();
    let mut raw_conflicted: Vec<Vec<u8>> = Vec::new();
    let mut entry_index_by_raw_path: HashMap<Vec<u8>, usize> = HashMap::new();
    let mut records = stdout.split(|&byte| byte == 0);

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(AppError::git_error(
                "Malformed git status --porcelain=v1 -z record",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let x = record[0];
        let y = record[1];
        let raw_path = &record[3..];

        // 在 `-z` 模式下，`R`/`C` 记录格式为 `XY <new_path>\0<old_path>\0`
        let raw_old_path = if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            match records.next() {
                Some(orig) if !orig.is_empty() => Some(orig),
                _ => {
                    return Err(AppError::git_error(
                        "Truncated rename/copy original path in git status -z output",
                        None,
                        None,
                        None,
                        None,
                        None,
                    ));
                }
            }
        } else {
            None
        };

        // 忽略条目（`!!`）不纳入工作区变更列表
        if x == b'!' && y == b'!' {
            continue;
        }

        let (repo_path, display_path) = format_repo_and_display_path(raw_path);
        let old_path = raw_old_path.map(encode_repo_path_bytes);

        let is_unmerged =
            x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D');

        let (index_status, worktree_status, is_conflicted) = if is_unmerged {
            raw_conflicted.push(raw_path.to_vec());
            (
                FileChangeStatus::Conflicted,
                FileChangeStatus::Conflicted,
                true,
            )
        } else if x == b'?' && y == b'?' {
            (
                FileChangeStatus::Untracked,
                FileChangeStatus::Untracked,
                false,
            )
        } else {
            (map_porcelain_code(x)?, map_porcelain_code(y)?, false)
        };

        // 同原始路径出现多条记录（典型场景：`git rm --cached file` 保留工作区文件产生 `D ` 与 `??`）时合并为单条
        if let Some(&existing_idx) = entry_index_by_raw_path.get(raw_path) {
            let existing = &mut parsed.files[existing_idx];
            if existing.is_conflicted || is_conflicted {
                existing.index_status = FileChangeStatus::Conflicted;
                existing.worktree_status = FileChangeStatus::Conflicted;
                existing.is_conflicted = true;
            } else {
                // 保留暂存区侧的有效变更（如 `Deleted`）与工作区侧的 `Untracked`/其他工作区变更
                if is_non_conflict_staged_change(index_status)
                    && !is_non_conflict_staged_change(existing.index_status)
                {
                    existing.index_status = index_status;
                }
                if worktree_status != FileChangeStatus::Unmodified
                    && (existing.worktree_status == FileChangeStatus::Unmodified
                        || existing.worktree_status == FileChangeStatus::Untracked)
                {
                    existing.worktree_status = worktree_status;
                }
                if existing.old_path.is_none() && old_path.is_some() {
                    existing.old_path = old_path;
                }
            }
        } else {
            let next_idx = parsed.files.len();
            entry_index_by_raw_path.insert(raw_path.to_vec(), next_idx);
            parsed.files.push(FileStatusEntry {
                repo_path,
                display_path,
                index_status,
                worktree_status,
                old_path,
                is_conflicted,
            });
        }
    }

    // 基于合并去重后的最终条目列表准确统计暂存区/工作区变更标志
    for entry in &parsed.files {
        if entry.is_conflicted {
            continue;
        }
        if is_non_conflict_staged_change(entry.index_status) {
            parsed.has_staged_changes = true;
        }
        if entry.worktree_status != FileChangeStatus::Unmodified {
            parsed.has_unstaged_changes = true;
        }
    }

    raw_conflicted.sort();
    raw_conflicted.dedup();
    parsed.conflicted_paths = raw_conflicted
        .into_iter()
        .map(|bytes| encode_repo_path_bytes(&bytes))
        .collect();

    Ok(parsed)
}

fn map_porcelain_code(code: u8) -> Result<FileChangeStatus, AppError> {
    match code {
        b' ' => Ok(FileChangeStatus::Unmodified),
        b'?' => Ok(FileChangeStatus::Untracked),
        b'A' => Ok(FileChangeStatus::Added),
        b'M' => Ok(FileChangeStatus::Modified),
        b'D' => Ok(FileChangeStatus::Deleted),
        b'R' => Ok(FileChangeStatus::Renamed),
        b'C' => Ok(FileChangeStatus::Copied),
        b'T' => Ok(FileChangeStatus::TypeChanged),
        b'U' => Ok(FileChangeStatus::Conflicted),
        other => Err(AppError::git_error(
            format!("Unrecognized git status porcelain status byte: 0x{other:02x}"),
            None,
            None,
            None,
            None,
            None,
        )),
    }
}

/// 解析 `git ls-files -s -z` 输出为不可变 `FixedIndexEntry` 列表
fn parse_ls_files_stage_z(stdout: &[u8]) -> Result<Vec<FixedIndexEntry>, AppError> {
    let mut entries = Vec::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-files -s -z record: missing tab separator",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_bytes = &record[..tab_pos];
        let raw_path = &record[tab_pos + 1..];
        if raw_path.is_empty() {
            return Err(AppError::git_error(
                "Malformed git ls-files -s -z record: empty path",
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let meta_str = std::str::from_utf8(meta_bytes).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 metadata in git ls-files -s -z output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let mut parts = meta_str.split_ascii_whitespace();
        let (Some(mode_str), Some(oid_str), Some(stage_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(AppError::git_error(
                format!("Malformed git ls-files -s -z metadata: '{meta_str}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        };

        let mode = u32::from_str_radix(mode_str, 8).map_err(|_| {
            AppError::git_error(
                format!("Invalid octal mode in git ls-files output: '{mode_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        if !is_valid_oid_bytes(oid_str.as_bytes()) {
            return Err(AppError::git_error(
                format!("Invalid object OID in git ls-files output: '{oid_str}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        }
        let stage = stage_str.parse::<u8>().map_err(|_| {
            AppError::git_error(
                format!("Invalid stage number in git ls-files output: '{stage_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        if stage > 3 {
            return Err(AppError::git_error(
                format!("Out-of-range stage number in git ls-files output: {stage}"),
                None,
                None,
                None,
                None,
                None,
            ));
        }

        entries.push(FixedIndexEntry {
            repo_path: encode_repo_path_bytes(raw_path),
            stage,
            mode,
            blob_oid: oid_str.to_ascii_lowercase(),
        });
    }
    Ok(entries)
}

/// 生成确定性固定快照 ID（绑定 `head_kind`、`head_oid`、`index_fingerprint` 内容与全部 `FixedIndexEntry`）
fn compute_fixed_snapshot_id(
    head_kind: HeadKind,
    head_oid: Option<&str>,
    index_fp: &IndexFingerprint,
    entries: &[FixedIndexEntry],
) -> String {
    let mut hasher = Sha256::new();
    let kind_tag: &[u8] = match head_kind {
        HeadKind::Normal => b"N",
        HeadKind::Unborn => b"U",
        HeadKind::Detached => b"D",
    };
    hasher.update(kind_tag);
    hasher.update(b"\0");
    hasher.update(head_oid.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(if index_fp.exists { b"1" } else { b"0" });
    hasher.update(&index_fp.byte_len.to_be_bytes());
    hasher.update(index_fp.content_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(&(entries.len() as u64).to_be_bytes());
    for entry in entries {
        hasher.update(&(entry.repo_path.len() as u64).to_be_bytes());
        hasher.update(entry.repo_path.as_bytes());
        hasher.update(&[entry.stage]);
        hasher.update(&entry.mode.to_be_bytes());
        hasher.update(entry.blob_oid.as_bytes());
        hasher.update(b"\0");
    }
    format!("snap-{}", hasher.finalize_hex())
}

/// 对当前存在工作区侧变更（非 `Unmodified` 且非 `Deleted`）的条目计算确定性内容指纹，
/// 并同步产出供 P1-05 实时来源一致性校验使用的单文件工作区磁盘指纹表（含 `Deleted` -> `Missing`）
fn compute_worktree_fingerprint_with_targets(
    canonical_worktree_root: &Path,
    files: &[FileStatusEntry],
    cancel: Option<&CancellationToken>,
) -> Result<(String, HashMap<String, WorktreeTargetFingerprint>), AppError> {
    let mut per_file: HashMap<String, WorktreeTargetFingerprint> = HashMap::new();
    for entry in files {
        if entry.worktree_status == FileChangeStatus::Deleted
            && per_file.len() < MAX_SCAN_WORKTREE_TRACKED_FILES
        {
            per_file.insert(entry.repo_path.clone(), WorktreeTargetFingerprint::Missing);
        }
    }

    let mut targets: Vec<&FileStatusEntry> = files
        .iter()
        .filter(|e| {
            !matches!(
                e.worktree_status,
                FileChangeStatus::Unmodified | FileChangeStatus::Deleted
            )
        })
        .collect();

    if targets.is_empty() {
        return Ok((String::new(), per_file));
    }

    targets.sort_by(|a, b| a.repo_path.cmp(&b.repo_path));

    let mut hasher = Sha256::new();
    for entry in targets {
        check_cancelled(cancel, "Worktree fingerprint calculation cancelled")?;

        hasher.update(&(entry.repo_path.len() as u64).to_be_bytes());
        hasher.update(entry.repo_path.as_bytes());
        hasher.update(&[worktree_status_tag(entry.worktree_status)]);

        let Ok(validated) =
            validate_and_resolve_repo_path(canonical_worktree_root, &entry.repo_path)
        else {
            hasher.update(b"I");
            continue;
        };

        let target_fp =
            probe_worktree_target_fingerprint(canonical_worktree_root, &validated.rel_path);
        if per_file.len() < MAX_SCAN_WORKTREE_TRACKED_FILES {
            per_file.insert(entry.repo_path.clone(), target_fp.clone());
        }

        match target_fp {
            WorktreeTargetFingerprint::Symlink { target_bytes } => {
                hasher.update(b"L");
                if let Some(bytes) = target_bytes {
                    hasher.update(&(bytes.len() as u64).to_be_bytes());
                    hasher.update(&bytes);
                }
            }
            WorktreeTargetFingerprint::Regular {
                len,
                modified_nanos,
                content_digest,
            } => {
                hasher.update(b"F");
                hasher.update(&len.to_be_bytes());
                hasher.update(&modified_nanos.unwrap_or(0u128).to_be_bytes());
                if let Some(digest) = content_digest {
                    hasher.update(&digest);
                } else {
                    hasher.update(b"R");
                }
            }
            WorktreeTargetFingerprint::Dir => {
                hasher.update(b"D");
            }
            WorktreeTargetFingerprint::Other => {
                hasher.update(b"O");
            }
            WorktreeTargetFingerprint::Missing => {
                hasher.update(b"M");
            }
            WorktreeTargetFingerprint::Escaped => {
                hasher.update(b"X");
            }
            WorktreeTargetFingerprint::IoError => {
                hasher.update(b"E");
            }
        }
        hasher.update(b"\0");
    }

    Ok((hasher.finalize_hex(), per_file))
}

fn worktree_status_tag(status: FileChangeStatus) -> u8 {
    match status {
        FileChangeStatus::Unmodified => b' ',
        FileChangeStatus::Untracked => b'?',
        FileChangeStatus::Added => b'A',
        FileChangeStatus::Modified => b'M',
        FileChangeStatus::Deleted => b'D',
        FileChangeStatus::Renamed => b'R',
        FileChangeStatus::Copied => b'C',
        FileChangeStatus::TypeChanged => b'T',
        FileChangeStatus::Conflicted => b'U',
    }
}

/// 受体积上限保护地计算普通文件内容 SHA-256（超过 4 MiB 采样头尾 64 KiB + 精确长度）
fn hash_regular_file_bounded(path: &Path, expected_len: u64) -> std::io::Result<[u8; 32]> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];

    if expected_len <= MAX_WORKTREE_FINGERPRINT_FULL_BYTES {
        let mut remaining = MAX_WORKTREE_FINGERPRINT_FULL_BYTES;
        while remaining > 0 {
            let chunk_limit = (buf.len() as u64).min(remaining) as usize;
            match file.read(&mut buf[..chunk_limit]) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    remaining = remaining.saturating_sub(n as u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    } else {
        hasher.update(b"SAMPLED:");
        hasher.update(&expected_len.to_be_bytes());
        let mut head = vec![0u8; WORKTREE_FINGERPRINT_SAMPLE_BYTES];
        let head_n = read_up_to(&mut file, &mut head)?;
        hasher.update(&head[..head_n]);

        let tail_offset = -(WORKTREE_FINGERPRINT_SAMPLE_BYTES as i64);
        if file.seek(SeekFrom::End(tail_offset)).is_ok() {
            let mut tail = vec![0u8; WORKTREE_FINGERPRINT_SAMPLE_BYTES];
            let tail_n = read_up_to(&mut file, &mut tail)?;
            hasher.update(&tail[..tail_n]);
        }
    }

    Ok(hasher.finalize())
}

fn read_up_to(file: &mut fs::File, dst: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < dst.len() {
        match file.read(&mut dst[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}

/// 由原始路径字节同时生成无碰撞 `repo_path` 与当前平台展示路径 `display_path`
fn format_repo_and_display_path(bytes: &[u8]) -> (String, String) {
    let target = platform::current_platform();
    let repo_path = encode_repo_path_bytes(bytes);
    let display_path = match std::str::from_utf8(bytes) {
        Ok(utf8) => platform::format_display_path(utf8, target),
        Err(_) => {
            let raw = GitRawPath::from_bytes(bytes);
            platform::format_display_path(&raw.display_lossy, target)
        }
    };
    (repo_path, display_path)
}

/// 组装 Staged / Unstaged 原始差异参数（显式禁色、禁用外部 diff/textconv、Unborn 仓以空树 OID 为基准）
fn build_raw_diff_args(
    basis: RawDiffBasis,
    head_kind: HeadKind,
    empty_tree_oid: &str,
    path_spec: Option<&OsStr>,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("diff")];
    match basis {
        RawDiffBasis::Staged => {
            args.push(OsString::from("--cached"));
            args.push(OsString::from("--no-color"));
            args.push(OsString::from("--no-ext-diff"));
            args.push(OsString::from("--no-textconv"));
            args.push(OsString::from("--binary"));
            if head_kind == HeadKind::Unborn {
                args.push(OsString::from(empty_tree_oid));
            }
        }
        RawDiffBasis::Unstaged => {
            args.push(OsString::from("--no-color"));
            args.push(OsString::from("--no-ext-diff"));
            args.push(OsString::from("--no-textconv"));
            args.push(OsString::from("--binary"));
        }
    }

    if let Some(path) = path_spec {
        args.push(OsString::from("--"));
        args.push(path.to_os_string());
    }
    args
}

/// 检查指定字面路径是否存在于当前 Git Index 中（纯只读 `git ls-files --error-unmatch`）
async fn is_path_tracked_in_index(
    runner: &ProcessRunner,
    worktree_root: &Path,
    path_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("--error-unmatch"),
        OsString::from("--"),
        path_spec.to_os_string(),
    ];
    let output = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Tracked path check cancelled",
            None,
            None,
        ));
    }
    if output.success {
        return Ok(true);
    }
    if output.status_code == Some(1) {
        return Ok(false);
    }
    Err(output.to_git_error(
        &format!(
            "git ls-files --error-unmatch failed in {}",
            worktree_root.display()
        ),
        None,
    ))
}

enum WorktreeFileForDiff {
    Missing,
    Regular { mode: u32, bytes: Vec<u8> },
}

/// 安全只读读取工作区仓内普通文件（拒绝符号链接、非普通文件、越界路径与超限体积；读取失败返回明确 `IoError`）
fn read_worktree_file_for_diff(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<WorktreeFileForDiff, AppError> {
    ensure_no_symlink_parent_traversal(canonical_worktree_root, rel_path)?;
    let full_path = canonical_worktree_root.join(rel_path);

    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(WorktreeFileForDiff::Missing),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to inspect worktree file {}: {err}",
                full_path.display()
            )));
        }
    };

    if meta.file_type().is_symlink() {
        return Err(AppError::invalid_input(format!(
            "Refusing to follow symbolic link for untracked/worktree raw diff: {}",
            rel_path.display()
        )));
    }
    if !meta.is_file() {
        return Err(AppError::invalid_input(format!(
            "Target path for raw diff is not a regular file: {}",
            rel_path.display()
        )));
    }

    let canonical_file = fs::canonicalize(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree file {}: {err}",
            full_path.display()
        ))
    })?;
    if !canonical_file.starts_with(canonical_worktree_root) {
        return Err(AppError::invalid_input(
            "Target file escapes repository worktree root",
        ));
    }

    if meta.len() > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "File exceeds maximum readonly diff size limit ({} bytes > {} bytes)",
            meta.len(),
            MAX_READONLY_DIFF_FILE_BYTES
        )));
    }

    let file = fs::File::open(&canonical_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to open worktree file {}: {err}",
            canonical_file.display()
        ))
    })?;
    let mut bytes = Vec::with_capacity(meta.len().min(64 * 1024) as usize);
    let mut limited = file.take(MAX_READONLY_DIFF_FILE_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read worktree file {}: {err}",
            canonical_file.display()
        ))
    })?;
    if (bytes.len() as u64) > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "File grew beyond maximum readonly diff size limit ({MAX_READONLY_DIFF_FILE_BYTES} bytes)"
        )));
    }

    let mode = if platform::is_executable_file(&canonical_file) {
        0o100755
    } else {
        0o100644
    };
    Ok(WorktreeFileForDiff::Regular { mode, bytes })
}

/// 为未跟踪文件生成空侧 `/dev/null` 到工作区普通文件的只读 unified diff（区分空文件、二进制文件与读取失败）
async fn read_untracked_file_raw_diff(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    canonical_worktree_root: &Path,
    repo_path: &str,
    valid_target: &ValidatedRepoPath,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Untracked file raw diff cancelled")?;

    let detected_filters = discover_attributes_filters(
        runner,
        paths,
        canonical_worktree_root,
        RawDiffBasis::Unstaged,
        Some(valid_target.os_path_spec.as_os_str()),
        cancel,
    )
    .await?;

    let wt_owned = canonical_worktree_root.to_path_buf();
    let rel_owned = valid_target.rel_path.clone();
    let wt_file =
        tokio::task::spawn_blocking(move || read_worktree_file_for_diff(&wt_owned, &rel_owned))
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining untracked file read task: {err}"))
            })??;

    let display_path = format_git_diff_path(&valid_target.raw_bytes);
    let (raw_bytes, detected_lfs_pointer) = match wt_file {
        WorktreeFileForDiff::Missing => (Vec::new(), false),
        WorktreeFileForDiff::Regular { mode, bytes } => {
            let lfs = contains_subslice(
                &bytes[..bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            );
            let diff_bytes = build_untracked_new_file_diff(&display_path, mode, &bytes);
            (diff_bytes, lfs)
        }
    };

    Ok(RawDiffOutput {
        basis: RawDiffBasis::Unstaged,
        repo_path: Some(repo_path.to_string()),
        raw_bytes,
        fallback: RawDiffFallback {
            used_filter_fallback: false,
            detected_lfs_pointer,
            detected_attributes_filters: detected_filters,
            reason: None,
        },
    })
}

fn is_binary_buffer(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(BINARY_SNIFF_LEN);
    bytes[..check_len].contains(&0)
}

fn format_git_diff_path(raw_bytes: &[u8]) -> String {
    String::from_utf8_lossy(raw_bytes).into_owned()
}

fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

/// 构造未跟踪新文件的标准 unified diff（空文件输出合法 new file mode header，二进制输出 `Binary files /dev/null and b/<path> differ`）
fn build_untracked_new_file_diff(display_path: &str, mode: u32, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len().saturating_add(256));
    out.extend_from_slice(
        format!("diff --git a/{display_path} b/{display_path}\nnew file mode {mode:06o}\n")
            .as_bytes(),
    );

    if bytes.is_empty() {
        out.extend_from_slice(
            format!("index 0000000..e69de29\n--- /dev/null\n+++ b/{display_path}\n").as_bytes(),
        );
        return out;
    }

    if is_binary_buffer(bytes) {
        out.extend_from_slice(
            format!("Binary files /dev/null and b/{display_path} differ\n").as_bytes(),
        );
        return out;
    }

    out.extend_from_slice(format!("--- /dev/null\n+++ b/{display_path}\n").as_bytes());
    append_single_sided_text_hunk(&mut out, b'+', bytes);
    out
}

/// 构造新增或删除的固定快照字节 diff
fn build_added_bytes_diff(
    display_path: &str,
    mode: u32,
    right_short: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len().saturating_add(256));
    out.extend_from_slice(
        format!(
            "diff --git a/{display_path} b/{display_path}\nnew file mode {mode:06o}\nindex 0000000..{right_short}\n"
        )
        .as_bytes(),
    );
    if bytes.is_empty() {
        return out;
    }
    if is_binary_buffer(bytes) {
        out.extend_from_slice(
            format!("Binary files /dev/null and b/{display_path} differ\n").as_bytes(),
        );
        return out;
    }
    out.extend_from_slice(format!("--- /dev/null\n+++ b/{display_path}\n").as_bytes());
    append_single_sided_text_hunk(&mut out, b'+', bytes);
    out
}

fn build_deleted_bytes_diff(
    display_path: &str,
    mode: u32,
    left_short: &str,
    bytes: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len().saturating_add(256));
    out.extend_from_slice(
        format!(
            "diff --git a/{display_path} b/{display_path}\ndeleted file mode {mode:06o}\nindex {left_short}..0000000\n"
        )
        .as_bytes(),
    );
    if bytes.is_empty() {
        return out;
    }
    if is_binary_buffer(bytes) {
        out.extend_from_slice(
            format!("Binary files a/{display_path} and /dev/null differ\n").as_bytes(),
        );
        return out;
    }
    out.extend_from_slice(format!("--- a/{display_path}\n+++ /dev/null\n").as_bytes());
    append_single_sided_text_hunk(&mut out, b'-', bytes);
    out
}

/// 将纯新增（`+`）或纯删除（`-`）文本字节无损编码为标准 unified diff hunk（保留 CRLF 与无末尾换行标记）
fn append_single_sided_text_hunk(out: &mut Vec<u8>, prefix: u8, bytes: &[u8]) {
    let mut lines: Vec<&[u8]> = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            lines.push(&bytes[start..=idx]);
            start = idx + 1;
        }
    }
    let has_trailing_newline = start == bytes.len();
    if start < bytes.len() {
        lines.push(&bytes[start..]);
    }

    let line_count = lines.len();
    let range = if line_count == 1 {
        "1".to_string()
    } else {
        format!("1,{line_count}")
    };
    let hunk_header = if prefix == b'+' {
        format!("@@ -0,0 +{range} @@\n")
    } else {
        format!("@@ -{range} +0,0 @@\n")
    };
    out.extend_from_slice(hunk_header.as_bytes());

    for line in lines {
        out.push(prefix);
        out.extend_from_slice(line);
    }
    if !has_trailing_newline {
        out.extend_from_slice(b"\n\\ No newline at end of file\n");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeBlobEntry {
    mode: u32,
    oid: String,
}

/// 通过只读 `git ls-tree -r -z` 读取不可变 HEAD 提交树中的路径与对象 OID 映射（对象不可用时返回 `StaleState`）
async fn read_head_tree_entries(
    runner: &ProcessRunner,
    worktree_root: &Path,
    head_oid: &str,
    path_spec: Option<&OsStr>,
    cancel: Option<&CancellationToken>,
) -> Result<BTreeMap<String, TreeBlobEntry>, AppError> {
    let mut args = vec![
        OsString::from("ls-tree"),
        OsString::from("-r"),
        OsString::from("-z"),
        OsString::from(head_oid),
    ];
    if let Some(p) = path_spec {
        args.push(OsString::from("--"));
        args.push(p.to_os_string());
    }

    let output = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "HEAD tree lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::stale_state(
            format!(
                "Fixed snapshot HEAD object '{head_oid}' is no longer readable: {}",
                output.sanitized_stderr()
            ),
            None,
            None,
            None,
        ));
    }

    parse_ls_tree_z(&output.stdout)
}

fn parse_ls_tree_z(stdout: &[u8]) -> Result<BTreeMap<String, TreeBlobEntry>, AppError> {
    let mut map = BTreeMap::new();
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err(AppError::git_error(
                "Malformed git ls-tree -z record: missing tab separator",
                None,
                None,
                None,
                None,
                None,
            ));
        };
        let meta_str = std::str::from_utf8(&record[..tab_pos]).map_err(|_| {
            AppError::git_error(
                "Malformed non-UTF-8 metadata in git ls-tree output",
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let raw_path = &record[tab_pos + 1..];
        let mut parts = meta_str.split_ascii_whitespace();
        let (Some(mode_str), Some(obj_type), Some(oid_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if obj_type != "blob" && obj_type != "commit" {
            continue;
        }
        let Ok(mode) = u32::from_str_radix(mode_str, 8) else {
            continue;
        };
        if !is_valid_oid_bytes(oid_str.as_bytes()) {
            continue;
        }
        map.insert(
            encode_repo_path_bytes(raw_path),
            TreeBlobEntry {
                mode,
                oid: oid_str.to_ascii_lowercase(),
            },
        );
    }
    Ok(map)
}

/// 从不可变对象库读取固定快照中的单个 blob 字节（对象缺失或已清理时明确返回 `StaleState`）
async fn read_git_blob_by_oid_for_fixed_snapshot(
    runner: &ProcessRunner,
    worktree_root: &Path,
    blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, AppError> {
    let size = read_git_object_size(runner, worktree_root, blob_oid, cancel)
        .await?
        .ok_or_else(|| {
            AppError::stale_state(
                format!(
                    "Fixed snapshot blob object '{blob_oid}' is no longer available in git object store"
                ),
                None,
                None,
                None,
            )
        })?;

    if size > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "Blob object '{blob_oid}' exceeds maximum readonly diff size limit ({size} bytes)"
        )));
    }

    let args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(blob_oid),
    ];
    let output = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git blob read cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::stale_state(
            format!(
                "Fixed snapshot blob object '{blob_oid}' could not be read: {}",
                output.sanitized_stderr()
            ),
            None,
            None,
            None,
        ));
    }
    Ok(output.stdout)
}

/// 纯只读查询对象字节大小（对象不存在时返回 `Ok(None)`）
async fn read_git_object_size(
    runner: &ProcessRunner,
    worktree_root: &Path,
    oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<u64>, AppError> {
    read_git_object_size_os(runner, worktree_root, OsStr::new(oid), cancel).await
}

/// 纯只读查询对象或 `HEAD:<path>` 规范的字节大小（独立参数 + `--no-optional-locks`，对象不存在时返回 `Ok(None)`）
async fn read_git_object_size_os(
    runner: &ProcessRunner,
    worktree_root: &Path,
    object_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<Option<u64>, AppError> {
    let args = [
        OsString::from("cat-file"),
        OsString::from("-s"),
        object_spec.to_os_string(),
    ];
    let output = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git object size check cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(None);
    }
    let text = std::str::from_utf8(trim_ascii_bytes(&output.stdout)).ok();
    Ok(text.and_then(|s| s.parse::<u64>().ok()))
}

/// 若对象大小不超过 LFS 指针最大体积（1024 字节），只读读取对象内容用于 LFS 指针识别
async fn read_git_blob_prefix_if_small(
    runner: &ProcessRunner,
    worktree_root: &Path,
    blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<Vec<u8>>, AppError> {
    let Some(size) = read_git_object_size(runner, worktree_root, blob_oid, cancel).await? else {
        return Ok(None);
    };
    if size == 0 || size > MAX_LFS_POINTER_BYTES {
        return Ok(None);
    }
    let args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(blob_oid),
    ];
    let output = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git blob peek cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(None);
    }
    Ok(Some(output.stdout))
}

/// 为一对不可变对象条目生成精确 unified diff 与 LFS 指针判断（支持新增/删除/修改/mode 变更/gitlink）
async fn build_fixed_pair_diff(
    runner: &ProcessRunner,
    worktree_root: &Path,
    raw_path_bytes: &[u8],
    left: Option<&TreeBlobEntry>,
    right: Option<&TreeBlobEntry>,
    cancel: Option<&CancellationToken>,
) -> Result<(Vec<u8>, bool), AppError> {
    let display_path = format_git_diff_path(raw_path_bytes);

    // 特殊处理 gitlink（submodule 160000）条目
    let left_is_gitlink = left.is_some_and(|e| e.mode == 0o160000);
    let right_is_gitlink = right.is_some_and(|e| e.mode == 0o160000);
    if left_is_gitlink || right_is_gitlink {
        let left_text = left
            .map(|e| format!("Subproject commit {}\n", e.oid))
            .unwrap_or_default();
        let right_text = right
            .map(|e| format!("Subproject commit {}\n", e.oid))
            .unwrap_or_default();
        let mut out = format!("diff --git a/{display_path} b/{display_path}\n").into_bytes();
        if let (Some(l), Some(r)) = (left, right) {
            out.extend_from_slice(
                format!(
                    "index {}..{} {:06o}\n--- a/{display_path}\n+++ b/{display_path}\n@@ -1 +1 @@\n-{left_text}+{right_text}",
                    short_oid(&l.oid),
                    short_oid(&r.oid),
                    r.mode
                )
                .as_bytes(),
            );
        } else if let Some(r) = right {
            out.extend_from_slice(
                format!(
                    "new file mode {:06o}\nindex 0000000..{}\n--- /dev/null\n+++ b/{display_path}\n@@ -0,0 +1 @@\n+{right_text}",
                    r.mode,
                    short_oid(&r.oid)
                )
                .as_bytes(),
            );
        } else if let Some(l) = left {
            out.extend_from_slice(
                format!(
                    "deleted file mode {:06o}\nindex {}..0000000\n--- a/{display_path}\n+++ /dev/null\n@@ -1 +0,0 @@\n-{left_text}",
                    l.mode,
                    short_oid(&l.oid)
                )
                .as_bytes(),
            );
        }
        return Ok((out, false));
    }

    match (left, right) {
        (None, None) => Ok((Vec::new(), false)),
        (None, Some(r)) => {
            let right_bytes =
                read_git_blob_by_oid_for_fixed_snapshot(runner, worktree_root, &r.oid, cancel)
                    .await?;
            let is_lfs = contains_subslice(
                &right_bytes[..right_bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            );
            let diff =
                build_added_bytes_diff(&display_path, r.mode, short_oid(&r.oid), &right_bytes);
            Ok((diff, is_lfs))
        }
        (Some(l), None) => {
            let left_bytes =
                read_git_blob_by_oid_for_fixed_snapshot(runner, worktree_root, &l.oid, cancel)
                    .await?;
            let is_lfs = contains_subslice(
                &left_bytes[..left_bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            );
            let diff =
                build_deleted_bytes_diff(&display_path, l.mode, short_oid(&l.oid), &left_bytes);
            Ok((diff, is_lfs))
        }
        (Some(l), Some(r)) => {
            if l.oid == r.oid {
                if l.mode == r.mode {
                    return Ok((Vec::new(), false));
                }
                let header = format!(
                    "diff --git a/{display_path} b/{display_path}\nold mode {:06o}\nnew mode {:06o}\n",
                    l.mode, r.mode
                );
                return Ok((header.into_bytes(), false));
            }
            let left_bytes =
                read_git_blob_by_oid_for_fixed_snapshot(runner, worktree_root, &l.oid, cancel)
                    .await?;
            let right_bytes =
                read_git_blob_by_oid_for_fixed_snapshot(runner, worktree_root, &r.oid, cancel)
                    .await?;
            let is_lfs = contains_subslice(
                &right_bytes[..right_bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            ) || contains_subslice(
                &left_bytes[..left_bytes.len().min(LFS_HEAD_PEEK_BYTES * 2)],
                LFS_POINTER_VERSION_PREFIX,
            );
            let diff = diff_two_byte_slices_with_git_no_index(
                runner,
                &display_path,
                l.mode,
                short_oid(&l.oid),
                &left_bytes,
                r.mode,
                short_oid(&r.oid),
                &right_bytes,
                cancel,
            )
            .await?;
            Ok((diff, is_lfs))
        }
    }
}

/// 在排他临时目录内纯只读运行 `git diff --no-index --no-color --no-ext-diff --no-textconv --binary` 对比两段字节并重写标准路径头
#[allow(clippy::too_many_arguments)]
async fn diff_two_byte_slices_with_git_no_index(
    runner: &ProcessRunner,
    display_path: &str,
    left_mode: u32,
    left_short_oid: &str,
    left_bytes: &[u8],
    right_mode: u32,
    right_short_oid: &str,
    right_bytes: &[u8],
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, AppError> {
    let left_owned = left_bytes.to_vec();
    let right_owned = right_bytes.to_vec();
    let temp_dir = tokio::task::spawn_blocking(move || -> Result<ExclusiveTempDir, AppError> {
        let dir = ExclusiveTempDir::new("turret-fixed-diff").map_err(|err| {
            AppError::io_error(format!("Failed creating temporary diff directory: {err}"))
        })?;
        fs::write(dir.path().join("left"), &left_owned).map_err(|err| {
            AppError::io_error(format!("Failed writing left diff snapshot file: {err}"))
        })?;
        fs::write(dir.path().join("right"), &right_owned).map_err(|err| {
            AppError::io_error(format!("Failed writing right diff snapshot file: {err}"))
        })?;
        Ok(dir)
    })
    .await
    .map_err(|err| AppError::internal_error(format!("Failed joining temp diff setup: {err}")))??;

    let extra_no_index_args = [
        OsString::from("-c"),
        OsString::from("core.autocrlf=false"),
        OsString::from("-c"),
        OsString::from("core.safecrlf=false"),
    ];
    let diff_args = [
        OsString::from("diff"),
        OsString::from("--no-index"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from("--binary"),
        OsString::from("--"),
        OsString::from("left"),
        OsString::from("right"),
    ];
    let output = run_readonly_git(
        runner,
        temp_dir.path(),
        &extra_no_index_args,
        &diff_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    drop(temp_dir);

    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Fixed snapshot diff cancelled",
            None,
            None,
        ));
    }

    // `git diff --no-index`：退出码 0 表示无差异，1 表示存在差异，其它为异常失败
    let ok_status = output.success || output.status_code == Some(1);
    if !ok_status {
        return Err(output.to_git_error("git diff --no-index failed for fixed snapshot", None));
    }

    let body = strip_diff_headers_keep_body(&output.stdout);
    let mut out = Vec::with_capacity(body.len().saturating_add(256));
    out.extend_from_slice(format!("diff --git a/{display_path} b/{display_path}\n").as_bytes());
    if left_mode != right_mode {
        out.extend_from_slice(
            format!("old mode {left_mode:06o}\nnew mode {right_mode:06o}\n").as_bytes(),
        );
        out.extend_from_slice(format!("index {left_short_oid}..{right_short_oid}\n").as_bytes());
    } else {
        out.extend_from_slice(
            format!("index {left_short_oid}..{right_short_oid} {right_mode:06o}\n").as_bytes(),
        );
    }

    if body.starts_with(b"@@ ") {
        out.extend_from_slice(format!("--- a/{display_path}\n+++ b/{display_path}\n").as_bytes());
    }
    out.extend_from_slice(body);
    Ok(out)
}

/// 剥离 `git diff --no-index` 生成的临时文件路径头，仅保留 `@@ `、`GIT binary patch` 或 `Binary files ` 开始的正文
fn strip_diff_headers_keep_body(raw: &[u8]) -> &[u8] {
    let mut line_start = 0usize;
    while line_start < raw.len() {
        let rest = &raw[line_start..];
        if rest.starts_with(b"@@ ")
            || rest.starts_with(b"GIT binary patch")
            || rest.starts_with(b"Binary files ")
        {
            return rest;
        }
        match rest.iter().position(|&b| b == b'\n') {
            Some(rel_nl) => line_start += rel_nl + 1,
            None => break,
        }
    }
    b""
}

/// 根据仓库配置判断空树 OID（默认为 SHA-1 `EMPTY_TREE_OID`，兼容 `extensions.objectFormat = sha256`）
fn select_empty_tree_oid(git_dir: &Path, common_dir: &Path) -> &'static str {
    if config_uses_sha256_objects(common_dir)
        || (git_dir != common_dir && config_uses_sha256_objects(git_dir))
    {
        EMPTY_TREE_OID_SHA256
    } else {
        EMPTY_TREE_OID
    }
}

fn config_uses_sha256_objects(dir: &Path) -> bool {
    let Ok(bytes) = fs::read(dir.join("config")) else {
        return false;
    };
    let mut in_extensions = false;
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            if let Some(close) = line.iter().position(|&b| b == b']') {
                in_extensions =
                    trim_ascii_bytes(&line[1..close]).eq_ignore_ascii_case(b"extensions");
            } else {
                in_extensions = false;
            }
            continue;
        }
        if !in_extensions {
            continue;
        }
        if let Some(eq) = line.iter().position(|&b| b == b'=') {
            let key = trim_ascii_bytes(&line[..eq]);
            if key.eq_ignore_ascii_case(b"objectformat") {
                let raw_val = &line[eq + 1..];
                let val_part = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                if trim_ascii_bytes(val_part).eq_ignore_ascii_case(b"sha256") {
                    return true;
                }
            }
        }
    }
    false
}

/// 按 Staged / Unstaged 分离语义发现生效的 filter 驱动名（优先 `git check-attr`，安全受限文件兜底并响应取消）
async fn discover_attributes_filters(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    canonical_worktree_root: &Path,
    basis: RawDiffBasis,
    path_spec: Option<&OsStr>,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    check_cancelled(cancel, "Attribute filter discovery cancelled")?;

    let mut filters = BTreeSet::new();

    if let Some(target_path) = path_spec {
        let mut check_args = vec![OsString::from("check-attr")];
        if basis == RawDiffBasis::Staged {
            check_args.push(OsString::from("--cached"));
        }
        check_args.push(OsString::from("-z"));
        check_args.push(OsString::from("filter"));
        check_args.push(OsString::from("diff"));
        check_args.push(OsString::from("--"));
        check_args.push(target_path.to_os_string());

        if let Ok(output) = run_readonly_git(
            runner,
            canonical_worktree_root,
            &[],
            &check_args,
            cancel,
            READONLY_GIT_TIMEOUT,
        )
        .await
        {
            if output.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "Raw diff attribute probe cancelled",
                    None,
                    None,
                ));
            }
            if output.success {
                for name in parse_check_attr_z_filters(&output.stdout) {
                    filters.insert(name);
                }
                return Ok(filters.into_iter().collect());
            }
        }
    }

    // Staged 全仓或 `check-attr --cached` 失败时，仅读取 Index 中的 `.gitattributes` 与 `info/attributes`，绝不读工作区 `.gitattributes`
    if basis == RawDiffBasis::Staged {
        let info_filters = collect_info_attributes_filters(&paths.git_dir, &paths.common_dir);
        filters.extend(info_filters);

        let index_attr_filters =
            collect_staged_index_gitattributes_filters(runner, canonical_worktree_root, cancel)
                .await?;
        filters.extend(index_attr_filters);
        return Ok(filters.into_iter().collect());
    }

    // Unstaged 文件兜底：严格拒绝符号链接与非普通文件、校验规范路径位于根内、限制单文件 256 KiB 并支持取消
    let wt_clone = canonical_worktree_root.to_path_buf();
    let git_dir_clone = paths.git_dir.clone();
    let common_dir_clone = paths.common_dir.clone();
    let target_rel_clone = path_spec.map(PathBuf::from);
    let cancel_clone = cancel.cloned();
    let file_filters = tokio::task::spawn_blocking(move || {
        collect_attributes_filters_from_files_safe(
            &wt_clone,
            &git_dir_clone,
            &common_dir_clone,
            target_rel_clone.as_deref(),
            cancel_clone.as_ref(),
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining gitattributes scan task: {err}"))
    })??;

    filters.extend(file_filters);

    Ok(filters.into_iter().collect())
}

/// 仅从 Index 读取所有已暂存的 `.gitattributes` blob 内容解析 `filter=<name>`（绝不读取工作区文件）
async fn collect_staged_index_gitattributes_filters(
    runner: &ProcessRunner,
    worktree_root: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("-s"),
        OsString::from("-z"),
    ];
    let output = run_readonly_git(
        runner,
        worktree_root,
        &[],
        &args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Staged gitattributes probe cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(Vec::new());
    }

    let entries = parse_ls_files_stage_z(&output.stdout)?;
    let mut filters = BTreeSet::new();
    let mut inspected = 0usize;

    for entry in entries {
        check_cancelled(cancel, "Staged gitattributes probe cancelled")?;
        if entry.stage != 0 {
            continue;
        }
        let Ok(raw_path) = decode_repo_path_bytes(&entry.repo_path) else {
            continue;
        };
        let is_attr_file = raw_path == b".gitattributes" || raw_path.ends_with(b"/.gitattributes");
        if !is_attr_file {
            continue;
        }
        inspected += 1;
        if inspected > MAX_ATTRIBUTES_WALK_ENTRIES {
            break;
        }

        let Some(size) =
            read_git_object_size(runner, worktree_root, &entry.blob_oid, cancel).await?
        else {
            continue;
        };
        if size == 0 || size > MAX_GITATTRIBUTES_FILE_BYTES {
            continue;
        }

        let cat_args = [
            OsString::from("cat-file"),
            OsString::from("blob"),
            OsString::from(entry.blob_oid.as_str()),
        ];
        if let Ok(cat_out) = run_readonly_git(
            runner,
            worktree_root,
            &[],
            &cat_args,
            cancel,
            READONLY_GIT_TIMEOUT,
        )
        .await
        {
            if cat_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "Staged gitattributes read cancelled",
                    None,
                    None,
                ));
            }
            if cat_out.success {
                for name in parse_attributes_filters(&cat_out.stdout) {
                    filters.insert(name);
                }
            }
        }
    }

    Ok(filters.into_iter().collect())
}

/// 解析 `git check-attr -z filter diff -- <path>` 输出的三元组 `<path>\0<attr>\0<value>\0`
fn parse_check_attr_z_filters(stdout: &[u8]) -> Vec<String> {
    let mut filters = Vec::new();
    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx + 2 < parts.len() {
        let attr = parts[idx + 1];
        let value = parts[idx + 2];
        idx += 3;
        if attr == b"filter"
            && !value.is_empty()
            && value != b"unspecified"
            && value != b"unset"
            && value != b"set"
        {
            if let Ok(name) = std::str::from_utf8(value) {
                if is_valid_filter_name(name) {
                    filters.push(name.to_string());
                }
            }
        }
    }
    filters
}

/// 安全有界读取指定目录边界内的普通文件（拒绝符号链接、非普通文件、越界路径与超大文件）
fn read_regular_file_bounded_within_root(
    path: &Path,
    canonical_root: &Path,
    max_bytes: u64,
) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    if meta.len() > max_bytes {
        return None;
    }
    let canon_file = fs::canonicalize(path).ok()?;
    if !canon_file.starts_with(canonical_root) {
        return None;
    }
    let file = fs::File::open(&canon_file).ok()?;
    let mut buf = Vec::with_capacity(meta.len().min(32 * 1024) as usize);
    let mut limited = file.take(max_bytes + 1);
    limited.read_to_end(&mut buf).ok()?;
    if (buf.len() as u64) > max_bytes {
        return None;
    }
    Some(buf)
}

fn collect_info_attributes_filters(git_dir: &Path, common_dir: &Path) -> BTreeSet<String> {
    let mut filters = BTreeSet::new();
    for dir in [git_dir, common_dir] {
        let Ok(canon_dir) = fs::canonicalize(dir) else {
            continue;
        };
        let info_attr = canon_dir.join("info").join("attributes");
        if let Some(bytes) = read_regular_file_bounded_within_root(
            &info_attr,
            &canon_dir,
            MAX_GITATTRIBUTES_FILE_BYTES,
        ) {
            for name in parse_attributes_filters(&bytes) {
                filters.insert(name);
            }
        }
    }
    filters
}

/// 纯只读安全扫描工作区 `.gitattributes` 与 `info/attributes`（拒绝符号链接与非普通文件、受体积与遍历上限保护、响应取消）
fn collect_attributes_filters_from_files_safe(
    canonical_worktree_root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    target_rel_path: Option<&Path>,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    check_cancelled(cancel, "Gitattributes file scan cancelled")?;

    let mut filters = collect_info_attributes_filters(git_dir, common_dir);

    if let Some(rel_path) = target_rel_path {
        let mut cursor = canonical_worktree_root.to_path_buf();
        read_gitattributes_safe_into(
            &cursor.join(".gitattributes"),
            canonical_worktree_root,
            &mut filters,
        );
        if let Some(parent) = rel_path.parent() {
            for comp in parent.components() {
                check_cancelled(cancel, "Gitattributes file scan cancelled")?;
                if let Component::Normal(seg) = comp {
                    cursor.push(seg);
                    match fs::symlink_metadata(&cursor) {
                        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
                            read_gitattributes_safe_into(
                                &cursor.join(".gitattributes"),
                                canonical_worktree_root,
                                &mut filters,
                            );
                        }
                        _ => break,
                    }
                }
            }
        }
    } else {
        let mut visited = 0usize;
        walk_worktree_gitattributes_safe(
            canonical_worktree_root,
            canonical_worktree_root,
            0,
            &mut visited,
            &mut filters,
            cancel,
        )?;
    }

    Ok(filters.into_iter().collect())
}

fn read_gitattributes_safe_into(
    path: &Path,
    canonical_worktree_root: &Path,
    out: &mut BTreeSet<String>,
) {
    if let Some(bytes) = read_regular_file_bounded_within_root(
        path,
        canonical_worktree_root,
        MAX_GITATTRIBUTES_FILE_BYTES,
    ) {
        for name in parse_attributes_filters(&bytes) {
            out.insert(name);
        }
    }
}

fn walk_worktree_gitattributes_safe(
    dir: &Path,
    canonical_worktree_root: &Path,
    depth: usize,
    visited: &mut usize,
    out: &mut BTreeSet<String>,
    cancel: Option<&CancellationToken>,
) -> Result<(), AppError> {
    check_cancelled(cancel, "Gitattributes walk cancelled")?;
    if depth > MAX_ATTRIBUTES_WALK_DEPTH || *visited >= MAX_ATTRIBUTES_WALK_ENTRIES {
        return Ok(());
    }

    read_gitattributes_safe_into(&dir.join(".gitattributes"), canonical_worktree_root, out);

    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        check_cancelled(cancel, "Gitattributes walk cancelled")?;
        if *visited >= MAX_ATTRIBUTES_WALK_ENTRIES {
            break;
        }
        *visited += 1;
        let name = entry.file_name();
        if name == OsStr::new(".git") {
            continue;
        }
        // `DirEntry::file_type()` 不跟随符号链接；严格跳过符号链接防止逃逸或环路
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        walk_worktree_gitattributes_safe(
            &entry.path(),
            canonical_worktree_root,
            depth + 1,
            visited,
            out,
            cancel,
        )?;
    }
    Ok(())
}

/// 从单个 `.gitattributes` / `info/attributes` 文件字节内容中解析所有 `filter=<name>` 属性值
fn parse_attributes_filters(content: &[u8]) -> Vec<String> {
    let mut filters = Vec::new();
    let stripped = content.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(content);

    for raw_line in stripped.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let Some(attrs_slice) = skip_attributes_pattern(line) else {
            continue;
        };
        for token in attrs_slice.split(|b| b.is_ascii_whitespace()) {
            if token.is_empty() {
                continue;
            }
            if let Some(raw_name) = token.strip_prefix(b"filter=") {
                if let Ok(name) = std::str::from_utf8(raw_name) {
                    if is_valid_filter_name(name) {
                        filters.push(name.to_string());
                    }
                }
            }
        }
    }
    filters
}

/// 跳过 `.gitattributes` 行首的文件匹配模式（支持双引号包裹与反斜杠转义空格），返回后续属性区切片
fn skip_attributes_pattern(line: &[u8]) -> Option<&[u8]> {
    if line.is_empty() {
        return None;
    }
    let mut idx = 0usize;
    if line[0] == b'"' {
        idx = 1;
        while idx < line.len() {
            if line[idx] == b'\\' && idx + 1 < line.len() {
                idx += 2;
                continue;
            }
            if line[idx] == b'"' {
                idx += 1;
                break;
            }
            idx += 1;
        }
    } else {
        while idx < line.len() {
            if line[idx] == b'\\' && idx + 1 < line.len() {
                idx += 2;
                continue;
            }
            if line[idx].is_ascii_whitespace() {
                break;
            }
            idx += 1;
        }
    }
    if idx >= line.len() {
        return None;
    }
    let rest = trim_ascii_bytes(&line[idx..]);
    (!rest.is_empty()).then_some(rest)
}

/// 单个 `[filter "<name>"]` 驱动的配置映射（用于将 stderr 中的命令名精准反查至对应驱动名）
#[derive(Debug, Clone, Default)]
struct FilterDriverConfig {
    clean: Option<String>,
    smudge: Option<String>,
    process: Option<String>,
    required: bool,
}

impl FilterDriverConfig {
    fn commands(&self) -> impl Iterator<Item = &str> {
        self.clean
            .as_deref()
            .into_iter()
            .chain(self.smudge.as_deref())
            .chain(self.process.as_deref())
            .filter(|cmd| !cmd.trim().is_empty())
    }

    /// 判断从 stderr 提取出的命令片段是否匹配当前驱动配置的 `clean` / `smudge` / `process`
    fn matches_external_command(&self, failed_cmd: &str) -> bool {
        let trimmed_failed = failed_cmd.trim();
        if trimmed_failed.is_empty() {
            return false;
        }
        let failed_head = first_command_token(trimmed_failed);
        for configured in self.commands() {
            let trimmed_cfg = configured.trim();
            if trimmed_cfg == trimmed_failed {
                return true;
            }
            let cfg_head = first_command_token(trimmed_cfg);
            if !cfg_head.is_empty() && cfg_head == failed_head && !is_generic_shell_cmd(cfg_head) {
                return true;
            }
        }
        false
    }

    /// 判断驱动的非泛用命令可执行名是否直接出现在 stderr 中
    fn matches_stderr_command_mention(&self, stderr: &str) -> bool {
        for configured in self.commands() {
            let head = first_command_token(configured);
            if head.len() >= 3 && !is_generic_shell_cmd(head) && stderr.contains(head) {
                return true;
            }
        }
        false
    }
}

fn first_command_token(cmd: &str) -> &str {
    let trimmed = cmd.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or("")
    } else {
        trimmed.split_whitespace().next().unwrap_or("")
    }
}

fn is_generic_shell_cmd(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(lower.as_str());
    matches!(
        base,
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "pwsh"
            | "env"
            | "cat"
            | "tr"
            | "sed"
            | "awk"
            | "git"
            | "git.exe"
            | "python"
            | "python3"
            | "node"
            | "perl"
            | "ruby"
    )
}

/// 联合读取本地仓库配置文件与只读 `git config --null --get-regexp` 获取全部 filter 驱动配置映射
async fn collect_all_filter_configs(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    canonical_worktree_root: &Path,
    cancel: Option<&CancellationToken>,
) -> BTreeMap<String, FilterDriverConfig> {
    let mut configs = collect_local_config_filter_entries(&paths.git_dir, &paths.common_dir);

    let cfg_args = [
        OsString::from("config"),
        OsString::from("--null"),
        OsString::from("--get-regexp"),
        OsString::from(r"^filter\..*\.(clean|smudge|process|required)$"),
    ];
    if let Ok(output) = run_readonly_git(
        runner,
        canonical_worktree_root,
        &[],
        &cfg_args,
        cancel,
        READONLY_GIT_TIMEOUT,
    )
    .await
    {
        if output.success {
            merge_git_config_null_filters(&output.stdout, &mut configs);
        }
    }

    configs
}

fn collect_local_config_filter_entries(
    git_dir: &Path,
    common_dir: &Path,
) -> BTreeMap<String, FilterDriverConfig> {
    let mut map = BTreeMap::new();
    let config_files = [
        common_dir.join("config"),
        git_dir.join("config"),
        git_dir.join("config.worktree"),
    ];
    for cfg in config_files {
        if let Ok(bytes) = fs::read(&cfg) {
            parse_config_filter_entries(&bytes, &mut map);
        }
    }
    map
}

fn parse_config_filter_entries(content: &[u8], out: &mut BTreeMap<String, FilterDriverConfig>) {
    let mut current_filter: Option<String> = None;
    for raw_line in content.split(|&b| b == b'\n') {
        let line = trim_ascii_bytes(raw_line.strip_suffix(b"\r").unwrap_or(raw_line));
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b";") {
            continue;
        }
        if line.starts_with(b"[") {
            current_filter = None;
            let Some(close_idx) = line.iter().position(|&b| b == b']') else {
                continue;
            };
            let header = trim_ascii_bytes(&line[1..close_idx]);
            let Some(space_idx) = header.iter().position(|b| b.is_ascii_whitespace()) else {
                continue;
            };
            if !header[..space_idx].eq_ignore_ascii_case(b"filter") {
                continue;
            }
            let sub = trim_ascii_bytes(&header[space_idx + 1..]);
            if let Some(inner) = sub.strip_prefix(b"\"").and_then(|s| s.strip_suffix(b"\"")) {
                if let Ok(name) = std::str::from_utf8(inner) {
                    if is_valid_filter_name(name) {
                        out.entry(name.to_string()).or_default();
                        current_filter = Some(name.to_string());
                    }
                }
            }
            continue;
        }

        let Some(ref filter_name) = current_filter else {
            continue;
        };
        let Some(eq_idx) = line.iter().position(|&b| b == b'=') else {
            continue;
        };
        let key = trim_ascii_bytes(&line[..eq_idx]);
        let val_raw = trim_ascii_bytes(&line[eq_idx + 1..]);
        let Ok(val_str) = std::str::from_utf8(val_raw) else {
            continue;
        };
        let unquoted = val_str
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(val_str)
            .to_string();
        let entry = out.entry(filter_name.clone()).or_default();
        if key.eq_ignore_ascii_case(b"clean") {
            entry.clean = Some(unquoted);
        } else if key.eq_ignore_ascii_case(b"smudge") {
            entry.smudge = Some(unquoted);
        } else if key.eq_ignore_ascii_case(b"process") {
            entry.process = Some(unquoted);
        } else if key.eq_ignore_ascii_case(b"required") {
            entry.required = unquoted.eq_ignore_ascii_case("true") || unquoted == "1";
        }
    }
}

/// 解析 `git config --null --get-regexp` 输出的 `<key>\n<value>\0` 记录
fn merge_git_config_null_filters(stdout: &[u8], out: &mut BTreeMap<String, FilterDriverConfig>) {
    for record in stdout.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        let Some(nl_pos) = record.iter().position(|&b| b == b'\n') else {
            continue;
        };
        let Ok(key) = std::str::from_utf8(&record[..nl_pos]) else {
            continue;
        };
        let Ok(val) = std::str::from_utf8(&record[nl_pos + 1..]) else {
            continue;
        };
        let Some(rest) = key.strip_prefix("filter.") else {
            continue;
        };
        let Some(dot_pos) = rest.rfind('.') else {
            continue;
        };
        let driver = &rest[..dot_pos];
        let prop = &rest[dot_pos + 1..];
        if !is_valid_filter_name(driver) {
            continue;
        }
        let entry = out.entry(driver.to_string()).or_default();
        if prop.eq_ignore_ascii_case("clean") {
            entry.clean = Some(val.to_string());
        } else if prop.eq_ignore_ascii_case("smudge") {
            entry.smudge = Some(val.to_string());
        } else if prop.eq_ignore_ascii_case("process") {
            entry.process = Some(val.to_string());
        } else if prop.eq_ignore_ascii_case("required") {
            entry.required = val.trim().eq_ignore_ascii_case("true") || val.trim() == "1";
        }
    }
}

/// 精准从 stderr 识别真正失败的 filter 驱动名称（严格区分驱动名与外部命令串，绝不误伤正常 filter）
fn identify_failing_filters_from_stderr(
    stderr: &str,
    configs: &BTreeMap<String, FilterDriverConfig>,
    attr_filters: &[String],
) -> BTreeSet<String> {
    let mut matched = BTreeSet::new();

    // 1. 直接匹配 Git 输出的显式驱动名：`clean filter '<name>'` / `smudge filter '<name>'`（兼容带引号与无引号格式）
    for marker in [
        "clean filter '",
        "smudge filter '",
        "clean filter \"",
        "smudge filter \"",
    ] {
        let close_ch = if marker.ends_with('"') { '"' } else { '\'' };
        let mut cursor = stderr;
        while let Some(pos) = cursor.find(marker) {
            let after = &cursor[pos + marker.len()..];
            if let Some(end) = after.find(close_ch) {
                let candidate = after[..end].trim();
                if is_valid_filter_name(candidate) {
                    matched.insert(candidate.to_string());
                }
                cursor = &after[end + 1..];
            } else {
                break;
            }
        }
    }
    for marker in ["clean filter ", "smudge filter "] {
        let mut cursor = stderr;
        while let Some(pos) = cursor.find(marker) {
            let after = &cursor[pos + marker.len()..];
            let token = after.split_whitespace().next().unwrap_or("");
            let candidate = token.trim_matches(|ch| matches!(ch, '\'' | '"' | ':' | '.'));
            if is_valid_filter_name(candidate)
                && (configs.contains_key(candidate)
                    || attr_filters.iter().any(|name| name == candidate))
            {
                matched.insert(candidate.to_string());
            }
            cursor = after;
        }
    }

    // 2. 匹配显式配置键：`filter.<name>.clean` / `filter.<name>.smudge` / `filter.<name>.process`
    let mut cursor = stderr;
    while let Some(pos) = cursor.find("filter.") {
        let after = &cursor[pos + "filter.".len()..];
        let end = after
            .find(|ch: char| ch == '.' || ch.is_whitespace() || matches!(ch, '\'' | '"' | ':'))
            .unwrap_or(after.len());
        let candidate = &after[..end];
        if is_valid_filter_name(candidate) {
            matched.insert(candidate.to_string());
        }
        cursor = &after[end..];
    }

    // 3. 匹配 `external filter '<cmd>'`：将其中的命令串反查到对应的配置驱动名（绝不把命令名本身误当驱动名）
    for marker in ["external filter '", "external filter \""] {
        let close_ch = if marker.ends_with('"') { '"' } else { '\'' };
        let mut cur = stderr;
        while let Some(pos) = cur.find(marker) {
            let after = &cur[pos + marker.len()..];
            if let Some(end) = after.find(close_ch) {
                let failed_cmd = after[..end].trim();
                for (driver, cfg) in configs {
                    if cfg.matches_external_command(failed_cmd) {
                        matched.insert(driver.clone());
                    }
                }
                cur = &after[end + 1..];
            } else {
                break;
            }
        }
    }

    // 4. 在 stderr 全文中匹配非泛用命令名（如 `nonexistent-turret-broken-clean-99999: command not found`）
    for (driver, cfg) in configs {
        if cfg.matches_stderr_command_mention(stderr) {
            matched.insert(driver.clone());
        }
    }

    // 5. `git-lfs` 专项归因（仅映射到真实配置含 `git-lfs` 或显式命名为 `lfs` 的驱动）
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("git-lfs") || lower.contains("filter-process") {
        let mut found_lfs_cfg = false;
        for (driver, cfg) in configs {
            if cfg
                .commands()
                .any(|c| c.to_ascii_lowercase().contains("git-lfs"))
            {
                matched.insert(driver.clone());
                found_lfs_cfg = true;
            }
        }
        if !found_lfs_cfg
            && (configs.contains_key("lfs") || attr_filters.iter().any(|name| name == "lfs"))
            && lower.contains("lfs")
        {
            matched.insert("lfs".to_string());
        }
    }

    matched
}

struct FilterRecoveredOutput {
    output: CommandOutput,
    used_fallback: bool,
    overridden_filters: BTreeSet<String>,
    reason: Option<String>,
}

/// 带精准 Filter 驱动归因与迭代最小集合降级恢复的只读 Git 执行器（绝不误覆盖正常工作的 filter 驱动）
#[allow(clippy::too_many_arguments)]
async fn run_readonly_git_with_filter_recovery(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    canonical_worktree_root: &Path,
    subcommand_args: &[OsString],
    initial_attr_filters: &[String],
    path_spec: Option<&OsStr>,
    basis: RawDiffBasis,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
    cmd_label: &str,
) -> Result<FilterRecoveredOutput, AppError> {
    let first_output = run_readonly_git(
        runner,
        canonical_worktree_root,
        &[],
        subcommand_args,
        cancel,
        timeout,
    )
    .await?;

    if first_output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("{cmd_label} cancelled"),
            None,
            None,
        ));
    }

    if first_output.success {
        return Ok(FilterRecoveredOutput {
            output: first_output,
            used_fallback: false,
            overridden_filters: BTreeSet::new(),
            reason: None,
        });
    }

    let first_stderr = first_output.stderr_lossy();
    if first_output.timed_out || is_non_filter_fatal_error(&first_stderr) {
        return Err(first_output.to_git_error(
            &format!(
                "{cmd_label} failed in {}",
                canonical_worktree_root.display()
            ),
            None,
        ));
    }

    let configs = collect_all_filter_configs(runner, paths, canonical_worktree_root, cancel).await;
    let mut known_attr_filters: Vec<String> = initial_attr_filters.to_vec();
    let mut current_stderr = first_stderr.clone();
    let mut current_output = first_output;
    let mut overridden_filters: BTreeSet<String> = BTreeSet::new();

    let initial_identified =
        identify_failing_filters_from_stderr(&current_stderr, &configs, &known_attr_filters);
    if !is_filter_related_error(&current_stderr) && initial_identified.is_empty() {
        return Err(current_output.to_git_error(
            &format!(
                "{cmd_label} failed in {}",
                canonical_worktree_root.display()
            ),
            None,
        ));
    }

    let mut attributes_loaded = !known_attr_filters.is_empty();
    let reason_text = {
        let trimmed = sanitize_diagnostic(first_stderr.trim());
        if trimmed.is_empty() {
            format!(
                "Primary {cmd_label} failed with exit code {:?}; retried with targeted readonly passthrough filters",
                current_output.status_code
            )
        } else {
            trimmed
        }
    };

    for _round in 0..MAX_FILTER_RECOVERY_ROUNDS {
        check_cancelled(cancel, &format!("{cmd_label} fallback cancelled"))?;

        let mut newly_identified: Vec<String> =
            identify_failing_filters_from_stderr(&current_stderr, &configs, &known_attr_filters)
                .into_iter()
                .filter(|name| !overridden_filters.contains(name))
                .collect();

        if newly_identified.is_empty() && !attributes_loaded {
            if let Ok(found) = discover_attributes_filters(
                runner,
                paths,
                canonical_worktree_root,
                basis,
                path_spec,
                cancel,
            )
            .await
            {
                known_attr_filters = found;
            }
            attributes_loaded = true;
            newly_identified = identify_failing_filters_from_stderr(
                &current_stderr,
                &configs,
                &known_attr_filters,
            )
            .into_iter()
            .filter(|name| !overridden_filters.contains(name))
            .collect();
        }

        if !newly_identified.is_empty() {
            overridden_filters.extend(newly_identified);
            let override_configs = build_filter_passthrough_configs(&overridden_filters);
            let retry_output = run_readonly_git(
                runner,
                canonical_worktree_root,
                &override_configs,
                subcommand_args,
                cancel,
                timeout,
            )
            .await?;

            if retry_output.cancelled {
                return Err(AppError::cancelled(
                    None,
                    format!("{cmd_label} fallback cancelled"),
                    None,
                    None,
                ));
            }
            if retry_output.success {
                return Ok(FilterRecoveredOutput {
                    output: retry_output,
                    used_fallback: true,
                    overridden_filters,
                    reason: Some(reason_text),
                });
            }

            let next_stderr = retry_output.stderr_lossy();
            if retry_output.timed_out || is_non_filter_fatal_error(&next_stderr) {
                return Err(retry_output.to_git_error(
                    &format!(
                        "{cmd_label} failed even with targeted readonly filter fallback in {}",
                        canonical_worktree_root.display()
                    ),
                    None,
                ));
            }

            current_stderr = next_stderr;
            current_output = retry_output;
            continue;
        }

        if !is_filter_related_error(&current_stderr) {
            break;
        }

        match probe_single_failing_filter(
            runner,
            canonical_worktree_root,
            subcommand_args,
            &overridden_filters,
            &current_stderr,
            &known_attr_filters,
            &configs,
            cancel,
            timeout,
        )
        .await?
        {
            Some(ProbeFilterResult::Succeeded { driver, output }) => {
                overridden_filters.insert(driver);
                return Ok(FilterRecoveredOutput {
                    output,
                    used_fallback: true,
                    overridden_filters,
                    reason: Some(reason_text),
                });
            }
            Some(ProbeFilterResult::Narrowed {
                driver,
                next_output,
            }) => {
                overridden_filters.insert(driver);
                current_stderr = next_output.stderr_lossy();
                current_output = next_output;
            }
            None => break,
        }
    }

    Err(current_output.to_git_error(
        &format!(
            "{cmd_label} failed even with targeted readonly filter fallback in {}",
            canonical_worktree_root.display()
        ),
        None,
    ))
}

enum ProbeFilterResult {
    Succeeded {
        driver: String,
        output: CommandOutput,
    },
    Narrowed {
        driver: String,
        next_output: CommandOutput,
    },
}

/// 当 stderr 无法直接解析失败驱动名时，按最小集合原则逐个试探尚未覆盖的候选驱动，精准锁定真正导致失败的驱动
#[allow(clippy::too_many_arguments)]
async fn probe_single_failing_filter(
    runner: &ProcessRunner,
    canonical_worktree_root: &Path,
    subcommand_args: &[OsString],
    already_overridden: &BTreeSet<String>,
    baseline_stderr: &str,
    attr_filters: &[String],
    configs: &BTreeMap<String, FilterDriverConfig>,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<Option<ProbeFilterResult>, AppError> {
    let mut candidates: Vec<String> = Vec::new();
    for name in attr_filters {
        if !already_overridden.contains(name) && !candidates.contains(name) {
            candidates.push(name.clone());
        }
    }
    for (name, cfg) in configs {
        if cfg.required && !already_overridden.contains(name) && !candidates.contains(name) {
            candidates.push(name.clone());
        }
    }
    for name in configs.keys() {
        if !already_overridden.contains(name) && !candidates.contains(name) {
            candidates.push(name.clone());
        }
    }

    if candidates.is_empty() || candidates.len() > MAX_SINGLE_DRIVER_PROBE_CANDIDATES {
        return Ok(None);
    }

    for cand in candidates {
        check_cancelled(cancel, "Filter driver probe cancelled")?;
        let mut trial = already_overridden.clone();
        trial.insert(cand.clone());
        let trial_configs = build_filter_passthrough_configs(&trial);
        let out = run_readonly_git(
            runner,
            canonical_worktree_root,
            &trial_configs,
            subcommand_args,
            cancel,
            timeout,
        )
        .await?;
        if out.cancelled {
            return Err(AppError::cancelled(
                None,
                "Filter driver probe cancelled",
                None,
                None,
            ));
        }
        if out.success {
            return Ok(Some(ProbeFilterResult::Succeeded {
                driver: cand,
                output: out,
            }));
        }
        let trial_stderr = out.stderr_lossy();
        if trial_stderr != baseline_stderr {
            return Ok(Some(ProbeFilterResult::Narrowed {
                driver: cand,
                next_output: out,
            }));
        }
    }

    Ok(None)
}

fn is_valid_filter_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && !name.contains('=')
        && !name.chars().any(char::is_whitespace)
}

/// 为每个确认失败的 filter 生成纯只读直通覆写参数（同时清空 `process` 防止长驻 filter 覆盖 `clean`/`smudge`）
fn build_filter_passthrough_configs(filters: &BTreeSet<String>) -> Vec<OsString> {
    let mut args = Vec::with_capacity(filters.len() * 8);
    for name in filters {
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.clean=cat")));
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.smudge=cat")));
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.process=")));
        args.push(OsString::from("-c"));
        args.push(OsString::from(format!("filter.{name}.required=false")));
    }
    args
}

fn is_filter_related_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("external filter")
        || lower.contains("clean filter")
        || lower.contains("smudge filter")
        || lower.contains("filter-process")
        || lower.contains("git-lfs")
        || lower.contains("filter '")
        || lower.contains("filter \"")
        || (lower.contains("filter") && (lower.contains("failed") || lower.contains("error")))
}

fn is_non_filter_fatal_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("not a git repository")
        || lower.contains("bad revision")
        || lower.contains("ambiguous argument")
        || lower.contains("unknown revision")
}

/// 按 Staged / Unstaged 严格分离的 LFS 指针检测：
/// - Staged：仅检查 diff 字节与 Index blob 内容（绝不读取工作区文件头！）
/// - Unstaged：检查 diff 字节与受边界保护的工作区普通文件头
async fn detect_lfs_pointer_for_basis(
    runner: &ProcessRunner,
    canonical_worktree_root: &Path,
    basis: RawDiffBasis,
    diff_bytes: &[u8],
    validated: Option<&ValidatedRepoPath>,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    if contains_subslice(diff_bytes, LFS_POINTER_VERSION_PREFIX) {
        return Ok(true);
    }

    let Some(target) = validated else {
        return Ok(false);
    };

    match basis {
        RawDiffBasis::Staged => {
            // Staged 严禁碰工作区：仅通过 Index 条目读取对应 blob 头部（<= 1024 字节）
            let ls_args = [
                OsString::from("ls-files"),
                OsString::from("-s"),
                OsString::from("-z"),
                OsString::from("--"),
                target.os_path_spec.clone(),
            ];
            let ls_out = run_readonly_git(
                runner,
                canonical_worktree_root,
                &[],
                &ls_args,
                cancel,
                READONLY_GIT_TIMEOUT,
            )
            .await?;
            if ls_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "Staged LFS pointer check cancelled",
                    None,
                    None,
                ));
            }
            if !ls_out.success {
                return Ok(false);
            }
            let entries = parse_ls_files_stage_z(&ls_out.stdout)?;
            let Some(stage0) = entries.into_iter().find(|e| e.stage == 0) else {
                return Ok(false);
            };
            if stage0.mode == 0o160000 {
                return Ok(false);
            }
            let Some(blob_head) = read_git_blob_prefix_if_small(
                runner,
                canonical_worktree_root,
                &stage0.blob_oid,
                cancel,
            )
            .await?
            else {
                return Ok(false);
            };
            let peek_len = blob_head.len().min(LFS_HEAD_PEEK_BYTES);
            Ok(contains_subslice(
                &blob_head[..peek_len],
                LFS_POINTER_VERSION_PREFIX,
            ))
        }
        RawDiffBasis::Unstaged => {
            let wt_root = canonical_worktree_root.to_path_buf();
            let rel = target.rel_path.clone();
            tokio::task::spawn_blocking(move || {
                let candidate = wt_root.join(&rel);
                let Some(head_bytes) = read_regular_file_bounded_within_root(
                    &candidate,
                    &wt_root,
                    MAX_LFS_POINTER_BYTES,
                ) else {
                    return false;
                };
                let peek_len = head_bytes.len().min(LFS_HEAD_PEEK_BYTES * 2);
                contains_subslice(&head_bytes[..peek_len], LFS_POINTER_VERSION_PREFIX)
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining worktree LFS check: {err}"))
            })
        }
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |idx| idx + 1);
    &bytes[start..end]
}

/// 纯 Rust 标准库流式 SHA-256 实现（严格遵循 FIPS 180-4，无外部 crate 依赖）
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const H0: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    fn new() -> Self {
        Self {
            state: Self::H0,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_bits: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) << 3);

        if self.buffer_len > 0 {
            let needed = 64 - self.buffer_len;
            if data.len() < needed {
                self.buffer[self.buffer_len..self.buffer_len + data.len()].copy_from_slice(data);
                self.buffer_len += data.len();
                return;
            }
            self.buffer[self.buffer_len..64].copy_from_slice(&data[..needed]);
            let block = self.buffer;
            self.compress_block(&block);
            self.buffer_len = 0;
            data = &data[needed..];
        }

        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress_block(&block);
            data = &data[64..];
        }

        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bits;
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            self.compress_block(&block);
            self.buffer = [0u8; 64];
            self.buffer_len = 0;
        } else {
            self.buffer[self.buffer_len..56].fill(0);
        }

        self.buffer[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buffer;
        self.compress_block(&block);

        let mut digest = [0u8; 32];
        for (idx, word) in self.state.iter().enumerate() {
            digest[idx * 4..(idx + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn finalize_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let digest = self.finalize();
        let mut out = String::with_capacity(64);
        for byte in digest {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    fn compress_block(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;

        for (&k_i, &w_i) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

// ============================================================================
// 10D.1：纯只读双基准文本/二进制 Unified Diff 引擎与三维阈值分块切片
// ============================================================================

/// 单个工作区目标路径的实时磁盘指纹（用于 P1-05 读前/读后及跨分片来源一致性校验）
#[derive(Debug, Clone, PartialEq, Eq)]
enum WorktreeTargetFingerprint {
    Missing,
    Regular {
        len: u64,
        modified_nanos: Option<u128>,
        content_digest: Option<[u8; 32]>,
    },
    Symlink {
        target_bytes: Option<Vec<u8>>,
    },
    Dir,
    Other,
    Escaped,
    IoError,
}

/// 扫描期单仓库工作区文件磁盘指纹记录（供 P1-05 检测未刷新前的外部工作区修改）
struct ScanWorktreeRecord {
    start_seq: u64,
    canonical_worktree_root: PathBuf,
    canonical_git_dir: PathBuf,
    head_kind: HeadKind,
    head_branch: Option<String>,
    head_oid: Option<String>,
    index_fingerprint_hash: String,
    per_file: HashMap<String, WorktreeTargetFingerprint>,
}

/// Staged 基准下目标路径在 Index 中的规范条目签名（stage、mode 与 blob OID）
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct StagedIndexEntrySig {
    stage: u8,
    mode: u32,
    blob_oid: String,
}

/// 单文件 Diff 目标侧的实时来源锚点（Unstaged 绑定工作区文件 mtime+len+内容摘要；Staged 绑定 Index blob OID）
#[derive(Debug, Clone, PartialEq, Eq)]
enum LiveDiffTargetAnchor {
    Unstaged(WorktreeTargetFingerprint),
    Staged(Vec<StagedIndexEntrySig>),
}

/// 10D.1 单文件 Diff 实时来源一致性锚点（读前、读后与跨分片会话统一核对）
#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveDiffSourceAnchor {
    canonical_worktree_root: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
    is_linked_worktree: bool,
    head_kind: HeadKind,
    head_branch: Option<String>,
    head_oid: Option<String>,
    index_exists: bool,
    index_byte_len: u64,
    index_content_hash: String,
    target: LiveDiffTargetAnchor,
}

/// Diff 来源锚点会话绑定键（同版本同路径同基准下的摘要与所有后续分片共享同一来源绑定）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DiffSourceAnchorKey {
    repo_id: String,
    state_version: u64,
    index_version: u64,
    canonical_repo_path: String,
    basis: RawDiffBasis,
}

/// Diff 解析产物会话缓存键（避免多片拉取重复执行 `git diff` 与全量行解析）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DiffSessionCacheKey {
    repo_id: String,
    state_version: u64,
    index_version: u64,
    canonical_repo_path: String,
    basis: RawDiffBasis,
    ignore_whitespace: bool,
}

/// 单个 Hunk 切分后的完整切片元数据与对应的有界分片行列表（所有分片严格满足 `<= 500 行` 且 `<= 128 KiB`）
#[derive(Debug, Clone, PartialEq, Eq)]
struct BuiltHunkChunks {
    slices: Vec<DiffChunkSlice>,
    chunk_lines: Vec<Vec<DiffLine>>,
}

/// 超大未跟踪文本文件（16 MiB ~ 64 MiB）的单个按需分片磁盘区间索引
#[derive(Debug, Clone, PartialEq, Eq)]
struct OversizedChunkSpan {
    slice: DiffChunkSlice,
    file_start: u64,
    file_end: u64,
    start_line_no: u32,
    is_continuation_fragment: bool,
    append_no_newline: bool,
}

/// 缓存后的单文件结构化 Diff 载荷形态
enum CachedFileDiffPayload {
    Binary {
        summary_text: String,
    },
    InMemoryText {
        hunks: Vec<BuiltHunkChunks>,
        all_chunks: Vec<DiffChunkSlice>,
    },
    OversizedUntracked {
        canonical_file: PathBuf,
        spans: Vec<OversizedChunkSpan>,
        all_chunks: Vec<DiffChunkSlice>,
    },
    GiantTextSummary {
        summary_text: String,
    },
}

/// 单文件结构化 Diff 会话缓存条目（携带首次绑定的实时来源锚点与完整统计元数据）
struct CachedFileDiff {
    canonical_repo_path: String,
    display_path: String,
    source_anchor: LiveDiffSourceAnchor,
    source_fingerprint: String,
    kind: DiffKind,
    total_lines: usize,
    total_bytes: usize,
    max_line_chars: usize,
    summary_only: bool,
    truncated_reasons: Vec<DiffTruncatedReason>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    old_path: Option<String>,
    new_path: Option<String>,
    hunk_count: u32,
    approx_memory_bytes: usize,
    payload: CachedFileDiffPayload,
}

/// 有界 Diff 会话缓存表
#[derive(Default)]
struct DiffSessionCacheStore {
    entries: HashMap<DiffSessionCacheKey, (u64, Arc<CachedFileDiff>)>,
    total_bytes: usize,
}

static NEXT_SCAN_WORKTREE_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_CACHE_ACCESS_SEQ: AtomicU64 = AtomicU64::new(1);
static SCAN_WORKTREE_CACHE: OnceLock<StdMutex<HashMap<String, ScanWorktreeRecord>>> =
    OnceLock::new();
static DIFF_SOURCE_ANCHOR_CACHE: OnceLock<
    StdMutex<HashMap<DiffSourceAnchorKey, (u64, LiveDiffSourceAnchor)>>,
> = OnceLock::new();
static DIFF_SESSION_CACHE: OnceLock<StdMutex<DiffSessionCacheStore>> = OnceLock::new();

fn lock_std_mutex<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 纯只读探测工作区单个相对路径的磁盘指纹（不跟随符号链接、检查父目录越界、含 len/mtime/有界 SHA-256）
fn probe_worktree_target_fingerprint(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> WorktreeTargetFingerprint {
    if ensure_no_symlink_parent_traversal(canonical_worktree_root, rel_path).is_err() {
        return WorktreeTargetFingerprint::Escaped;
    }
    let full_path = canonical_worktree_root.join(rel_path);
    match fs::symlink_metadata(&full_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                let target_bytes = fs::read_link(&full_path)
                    .ok()
                    .map(|target| target.into_os_string().into_encoded_bytes());
                WorktreeTargetFingerprint::Symlink { target_bytes }
            } else if meta.is_file() {
                let Ok(canon_file) = fs::canonicalize(&full_path) else {
                    return WorktreeTargetFingerprint::IoError;
                };
                if !canon_file.starts_with(canonical_worktree_root) {
                    return WorktreeTargetFingerprint::Escaped;
                }
                let len = meta.len();
                let modified_nanos = meta
                    .modified()
                    .ok()
                    .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos());
                let content_digest = hash_regular_file_bounded(&canon_file, len).ok();
                WorktreeTargetFingerprint::Regular {
                    len,
                    modified_nanos,
                    content_digest,
                }
            } else if meta.is_dir() {
                WorktreeTargetFingerprint::Dir
            } else {
                WorktreeTargetFingerprint::Other
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => WorktreeTargetFingerprint::Missing,
        Err(_) => WorktreeTargetFingerprint::IoError,
    }
}

fn record_scan_worktree_targets(repo_id: &str, record: ScanWorktreeRecord) {
    let cache = SCAN_WORKTREE_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    if let Some(existing) = map.get(repo_id) {
        if existing.start_seq > record.start_seq {
            return;
        }
    }
    if !map.contains_key(repo_id) && map.len() >= MAX_SCAN_WORKTREE_REPOS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, val)| val.start_seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(repo_id.to_string(), record);
}

fn lookup_scan_worktree_target_fp(
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    canonical_worktree_root: &Path,
    canonical_git_dir: &Path,
    canonical_repo_path: &str,
) -> Option<WorktreeTargetFingerprint> {
    let cache = SCAN_WORKTREE_CACHE.get()?;
    let map = lock_std_mutex(cache);
    let record = map.get(&snapshot.repo_id)?;
    let same_scan_basis = record.canonical_worktree_root == canonical_worktree_root
        && record.canonical_git_dir == canonical_git_dir
        && record.head_kind == snapshot.head_kind
        && record.head_branch == snapshot.head_branch
        && record.head_oid == snapshot.head_oid
        && record.index_fingerprint_hash == fixed.index_fingerprint.content_hash;
    if !same_scan_basis {
        return None;
    }
    record.per_file.get(canonical_repo_path).cloned()
}

fn verify_bound_source_anchor(
    key: &DiffSourceAnchorKey,
    live_anchor: &LiveDiffSourceAnchor,
) -> bool {
    let Some(cache) = DIFF_SOURCE_ANCHOR_CACHE.get() else {
        return true;
    };
    let mut map = lock_std_mutex(cache);
    if let Some((seq, bound)) = map.get_mut(key) {
        if bound != live_anchor {
            return false;
        }
        *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    }
    true
}

fn bind_source_anchor(key: DiffSourceAnchorKey, anchor: LiveDiffSourceAnchor) {
    let cache = DIFF_SOURCE_ANCHOR_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    map.retain(|k, _| k.repo_id != key.repo_id || k.state_version >= key.state_version);
    if !map.contains_key(&key) && map.len() >= MAX_DIFF_SOURCE_ANCHORS {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (seq, _))| *seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    let seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    map.insert(key, (seq, anchor));
}

fn evict_diff_caches_for_path(
    repo_id: &str,
    state_version: u64,
    index_version: u64,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
) {
    if let Some(session_cache) = DIFF_SESSION_CACHE.get() {
        let mut store = lock_std_mutex(session_cache);
        let mut removed_bytes = 0usize;
        store.entries.retain(|k, (_, v)| {
            let matches = k.repo_id == repo_id
                && k.state_version == state_version
                && k.index_version == index_version
                && k.canonical_repo_path == canonical_repo_path
                && k.basis == basis;
            if matches {
                removed_bytes = removed_bytes.saturating_add(v.approx_memory_bytes);
                false
            } else {
                true
            }
        });
        store.total_bytes = store.total_bytes.saturating_sub(removed_bytes);
    }
}

fn get_cached_file_diff(key: &DiffSessionCacheKey) -> Option<Arc<CachedFileDiff>> {
    let cache = DIFF_SESSION_CACHE.get()?;
    let mut store = lock_std_mutex(cache);
    if let Some((seq, entry)) = store.entries.get_mut(key) {
        *seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
        return Some(Arc::clone(entry));
    }
    None
}

fn insert_cached_file_diff(key: DiffSessionCacheKey, entry: Arc<CachedFileDiff>) {
    if entry.approx_memory_bytes > MAX_CACHED_FILE_DIFF_SINGLE_BYTES {
        return;
    }
    let cache = DIFF_SESSION_CACHE.get_or_init(|| StdMutex::new(DiffSessionCacheStore::default()));
    let mut store = lock_std_mutex(cache);

    // 清理同仓库旧版本号缓存条目，避免陈旧快照占用预算
    let mut pruned_bytes = 0usize;
    store.entries.retain(|k, (_, v)| {
        if k.repo_id == key.repo_id && k.state_version < key.state_version {
            pruned_bytes = pruned_bytes.saturating_add(v.approx_memory_bytes);
            false
        } else {
            true
        }
    });
    store.total_bytes = store.total_bytes.saturating_sub(pruned_bytes);

    if let Some((_, old)) = store.entries.remove(&key) {
        store.total_bytes = store.total_bytes.saturating_sub(old.approx_memory_bytes);
    }

    while store.entries.len() >= MAX_CACHED_FILE_DIFFS
        || store.total_bytes.saturating_add(entry.approx_memory_bytes)
            > MAX_CACHED_FILE_DIFF_TOTAL_BYTES
    {
        let Some(oldest_key) = store
            .entries
            .iter()
            .min_by_key(|(_, (seq, _))| *seq)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        if let Some((_, evicted)) = store.entries.remove(&oldest_key) {
            store.total_bytes = store
                .total_bytes
                .saturating_sub(evicted.approx_memory_bytes);
        }
    }

    store.total_bytes = store.total_bytes.saturating_add(entry.approx_memory_bytes);
    let seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    store.entries.insert(key, (seq, entry));
}

/// 统一构造携带当前仓库最新版本号的 `StaleState` 错误
fn make_stale_state_error(handle: &RepoHandle, message: impl Into<String>) -> AppError {
    let (latest_state, latest_index) = handle.current_versions();
    AppError::stale_state(message, None, None, None)
        .with_latest_versions(Some(latest_state), Some(latest_index))
}

/// 拒绝指向 Git 管理目录（`.git` 或任意 `.git/...` 子路径，大小写不敏感）的 Diff 请求
fn ensure_not_git_admin_path(raw_bytes: &[u8]) -> Result<(), AppError> {
    if raw_bytes
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg.eq_ignore_ascii_case(b".git"))
    {
        return Err(AppError::invalid_input(
            "Refusing to read diff for Git administrative directory path (.git)",
        ));
    }
    Ok(())
}

/// 阻塞校验实时仓库规范路径身份是否仍与 `RepoHandle` 完全一致（漂移或不可用时明确返回 `StaleState`）
fn verify_live_repo_paths_match_handle_sync(
    expected_worktree: &Path,
    expected_git_dir: &Path,
    expected_common_dir: &Path,
    expected_linked: bool,
    repo_id: &str,
    versions: (u64, u64),
) -> Result<(state::RepoGitPaths, PathBuf, PathBuf, PathBuf), AppError> {
    let make_drift = |detail: String| {
        AppError::stale_state(detail, None, None, None)
            .with_latest_versions(Some(versions.0), Some(versions.1))
    };

    let paths = state::resolve_git_paths(expected_worktree).map_err(|err| {
        make_drift(format!(
            "Repository identity drifted or became unavailable at '{}': {}",
            expected_worktree.display(),
            err.message
        ))
    })?;
    let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root").map_err(|err| {
        make_drift(format!(
            "Worktree root identity drifted for '{}': {}",
            repo_id, err.message
        ))
    })?;
    let canon_git = canonicalize_path(&paths.git_dir, "git_dir").map_err(|err| {
        make_drift(format!(
            "Git dir identity drifted for '{}': {}",
            repo_id, err.message
        ))
    })?;
    let canon_common = canonicalize_path(&paths.common_dir, "common_dir").map_err(|err| {
        make_drift(format!(
            "Git common_dir identity drifted for '{}': {}",
            repo_id, err.message
        ))
    })?;

    if canon_wt != expected_worktree
        || canon_git != expected_git_dir
        || canon_common != expected_common_dir
        || paths.is_linked_worktree != expected_linked
    {
        return Err(make_drift(format!(
            "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
            repo_id,
            expected_worktree.display(),
            expected_git_dir.display(),
            expected_common_dir.display(),
            expected_linked,
            canon_wt.display(),
            canon_git.display(),
            canon_common.display(),
            paths.is_linked_worktree,
        )));
    }

    Ok((paths, canon_wt, canon_git, canon_common))
}

fn expected_staged_index_entries(
    fixed: &FixedIndexSnapshot,
    canonical_repo_path: &str,
) -> Vec<StagedIndexEntrySig> {
    let mut sigs: Vec<StagedIndexEntrySig> = fixed
        .entries
        .iter()
        .filter(|entry| entry.repo_path == canonical_repo_path)
        .map(|entry| StagedIndexEntrySig {
            stage: entry.stage,
            mode: entry.mode,
            blob_oid: entry.blob_oid.clone(),
        })
        .collect();
    sigs.sort();
    sigs
}

/// 纯只读读取指定路径在实时 `.git/index` 中的规范条目签名（stage、mode 与 blob OID）
async fn probe_live_staged_index_entries(
    runner: &ProcessRunner,
    canonical_worktree_root: &Path,
    path_spec: &OsStr,
    canonical_repo_path: &str,
) -> Result<Vec<StagedIndexEntrySig>, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("-s"),
        OsString::from("-z"),
        OsString::from("--"),
        path_spec.to_os_string(),
    ];
    let output = run_readonly_git(
        runner,
        canonical_worktree_root,
        &[],
        &args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Staged index blob OID verification cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!(
                "git ls-files -s -z failed while verifying staged target in {}",
                canonical_worktree_root.display()
            ),
            None,
        ));
    }
    let parsed = parse_ls_files_stage_z(&output.stdout)?;
    let mut sigs: Vec<StagedIndexEntrySig> = parsed
        .into_iter()
        .filter(|entry| entry.repo_path == canonical_repo_path)
        .map(|entry| StagedIndexEntrySig {
            stage: entry.stage,
            mode: entry.mode,
            blob_oid: entry.blob_oid,
        })
        .collect();
    sigs.sort();
    Ok(sigs)
}

/// 实时来源一致性探针上下文
struct LiveAnchorProbeCtx<'a> {
    handle: &'a RepoHandle,
    runner: &'a ProcessRunner,
    snapshot: &'a RepoSnapshot,
    fixed: &'a FixedIndexSnapshot,
    validated: &'a ValidatedRepoPath,
    canonical_repo_path: &'a str,
    basis: RawDiffBasis,
}

/// 实时重验规范 git_dir、HEAD 指向、`.git/index` 指纹及目标文件来源（Unstaged 工作区 mtime+len+内容摘要 / Staged Index blob OID）
async fn probe_and_verify_live_source_anchor(
    ctx: &LiveAnchorProbeCtx<'_>,
) -> Result<(state::RepoGitPaths, LiveDiffSourceAnchor), AppError> {
    let expected_wt = ctx.handle.worktree_root().to_path_buf();
    let expected_git = ctx.handle.git_dir().to_path_buf();
    let expected_common = ctx.handle.common_dir().to_path_buf();
    let expected_linked = ctx.handle.is_linked_worktree();
    let repo_id = ctx.snapshot.repo_id.clone();
    let versions = ctx.handle.current_versions();
    let rel_for_wt = ctx.validated.rel_path.clone();
    let is_unstaged = ctx.basis == RawDiffBasis::Unstaged;

    let (live_paths, canon_wt, canon_git, canon_common, live_index_fp, live_wt_fp) =
        tokio::task::spawn_blocking(move || {
            let (paths, canon_wt, canon_git, canon_common) =
                verify_live_repo_paths_match_handle_sync(
                    &expected_wt,
                    &expected_git,
                    &expected_common,
                    expected_linked,
                    &repo_id,
                    versions,
                )?;
            let index_fp = compute_index_fingerprint(&canon_git).map_err(|err| {
                AppError::stale_state(
                    format!(
                        "Git index became unreadable while reading diff for '{}': {}",
                        repo_id, err.message
                    ),
                    None,
                    None,
                    None,
                )
                .with_latest_versions(Some(versions.0), Some(versions.1))
            })?;
            let wt_fp = if is_unstaged {
                Some(probe_worktree_target_fingerprint(&canon_wt, &rel_for_wt))
            } else {
                None
            };
            Ok::<_, AppError>((paths, canon_wt, canon_git, canon_common, index_fp, wt_fp))
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining live diff source consistency probe: {err}"
            ))
        })??;

    // 校验实时 `.git/index` 内容指纹是否仍与当前快照固定 Index 一致
    if !live_index_fp.content_equals(&ctx.fixed.index_fingerprint) {
        return Err(make_stale_state_error(
            ctx.handle,
            format!(
                "Git index changed externally while reading diff for '{}'; refresh repository snapshot before retrying",
                ctx.canonical_repo_path
            ),
        ));
    }

    // 校验实时 HEAD 指向（kind / branch / oid）是否仍与当前快照一致
    let (live_head_kind, live_head_branch, live_head_oid) =
        match probe_head_state_readonly(ctx.runner, &live_paths, None).await {
            Ok(head) => head,
            Err(err) => {
                return Err(make_stale_state_error(
                    ctx.handle,
                    format!(
                    "Repository HEAD became unreadable or drifted while reading diff for '{}': {}",
                    ctx.canonical_repo_path, err.message
                ),
                ));
            }
        };
    if live_head_kind != ctx.snapshot.head_kind
        || live_head_branch != ctx.snapshot.head_branch
        || live_head_oid != ctx.snapshot.head_oid
    {
        return Err(make_stale_state_error(
            ctx.handle,
            format!(
                "Repository HEAD changed externally while reading diff for '{}'; refresh repository snapshot before retrying",
                ctx.canonical_repo_path
            ),
        ));
    }

    let target = match ctx.basis {
        RawDiffBasis::Staged => {
            let expected_sigs = expected_staged_index_entries(ctx.fixed, ctx.canonical_repo_path);
            let live_sigs = probe_live_staged_index_entries(
                ctx.runner,
                &canon_wt,
                &ctx.validated.os_path_spec,
                ctx.canonical_repo_path,
            )
            .await?;
            if live_sigs != expected_sigs {
                return Err(make_stale_state_error(
                    ctx.handle,
                    format!(
                        "Staged index blob OID changed externally for '{}'; refresh repository snapshot before retrying",
                        ctx.canonical_repo_path
                    ),
                ));
            }
            LiveDiffTargetAnchor::Staged(live_sigs)
        }
        RawDiffBasis::Unstaged => {
            let wt_fp = live_wt_fp.expect("Unstaged probe always populates worktree fingerprint");
            if let Some(scan_wt_fp) = lookup_scan_worktree_target_fp(
                ctx.snapshot,
                ctx.fixed,
                &canon_wt,
                &canon_git,
                ctx.canonical_repo_path,
            ) {
                if wt_fp != scan_wt_fp {
                    return Err(make_stale_state_error(
                        ctx.handle,
                        format!(
                            "Worktree file '{}' changed externally since snapshot was captured; refresh repository snapshot before retrying",
                            ctx.canonical_repo_path
                        ),
                    ));
                }
            }
            LiveDiffTargetAnchor::Unstaged(wt_fp)
        }
    };

    let anchor = LiveDiffSourceAnchor {
        canonical_worktree_root: canon_wt,
        canonical_git_dir: canon_git,
        canonical_common_dir: canon_common,
        is_linked_worktree: live_paths.is_linked_worktree,
        head_kind: live_head_kind,
        head_branch: live_head_branch,
        head_oid: live_head_oid,
        index_exists: live_index_fp.exists,
        index_byte_len: live_index_fp.byte_len,
        index_content_hash: live_index_fp.content_hash,
        target,
    };

    Ok((live_paths, anchor))
}

/// 纯只读读取单文件结构化 Diff（默认使用进程级共享 `EnvFixState`）
pub async fn read_file_diff(
    handle: &RepoHandle,
    request: DiffRequest,
) -> Result<DiffResponse, AppError> {
    read_file_diff_with_env(handle, request, EnvFixState::shared()).await
}

/// 纯只读读取单文件结构化 Diff（支持 Staged / Unstaged 双基准、忽略空白、二进制摘要、三维阈值与按 Hunk/Chunk 切片）
pub async fn read_file_diff_with_env(
    handle: &RepoHandle,
    request: DiffRequest,
    env_state: &EnvFixState,
) -> Result<DiffResponse, AppError> {
    let snapshot = handle.latest_snapshot();
    let fixed = handle.latest_fixed_index_snapshot();
    let (cur_state, cur_index) = handle.current_versions();

    if request.repo_id.trim().is_empty() || request.repo_id != snapshot.repo_id {
        return Err(AppError::invalid_input(format!(
            "Repository id mismatch: requested '{}', handle has '{}'",
            request.repo_id, snapshot.repo_id
        )));
    }

    // 先做纯内存词法安全校验与 `.git` 管理目录阻断，提前拦截空路径、绝对路径、盘符前缀、`..` 穿越与 `.git/`
    let (raw_syntax_bytes, _) = validate_repo_path_syntax(&request.repo_path)?;
    ensure_not_git_admin_path(&raw_syntax_bytes)?;

    let raw_basis = match request.basis {
        DiffBasis::Staged => RawDiffBasis::Staged,
        DiffBasis::Unstaged => RawDiffBasis::Unstaged,
        DiffBasis::Commit => {
            return Err(AppError::not_implemented("read_file_diff(Commit)", "11B"));
        }
    };

    if request.hunk_index.is_none() && request.chunk_index.is_some_and(|ci| ci > 0) {
        return Err(AppError::invalid_input(
            "chunk_index requires hunk_index to be specified when non-zero",
        ));
    }

    if request.state_version != snapshot.state_version
        || request.index_version != snapshot.index_version
        || cur_state != snapshot.state_version
        || cur_index != snapshot.index_version
    {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Stale diff request for '{}': requested (state={}, index={}), current (state={}, index={})",
                request.repo_path,
                request.state_version,
                request.index_version,
                cur_state,
                cur_index,
            ),
        ));
    }

    // 校验目标路径不穿过符号链接父目录且不逃出工作区（同时校验实时仓库规范身份）
    let expected_wt = handle.worktree_root().to_path_buf();
    let expected_git = handle.git_dir().to_path_buf();
    let expected_common = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let repo_id_owned = snapshot.repo_id.clone();
    let repo_path_owned = request.repo_path.clone();
    let validated = tokio::task::spawn_blocking(move || {
        let (_paths, canon_wt, _canon_git, _canon_common) =
            verify_live_repo_paths_match_handle_sync(
                &expected_wt,
                &expected_git,
                &expected_common,
                expected_linked,
                &repo_id_owned,
                (cur_state, cur_index),
            )?;
        validate_and_resolve_repo_path(&canon_wt, &repo_path_owned)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining diff path validation: {err}"))
    })??;

    let (canonical_repo_path, display_path) = format_repo_and_display_path(&validated.raw_bytes);
    let target_git_path = format_git_diff_path(&validated.raw_bytes);

    // P1-04：按当前快照的可往返路径标识精确校验目标范围（拒绝目录、被忽略的未跟踪文件、快照外未跟踪文件；保留已跟踪忽略文件）
    let in_fixed_index = fixed
        .entries
        .iter()
        .any(|entry| entry.repo_path == canonical_repo_path);
    let snapshot_entry = snapshot
        .files
        .iter()
        .find(|entry| entry.repo_path == canonical_repo_path);
    if !in_fixed_index && snapshot_entry.is_none() {
        return Err(AppError::invalid_input(format!(
            "Target path '{}' is not within the tracked or snapshot-scoped changed/untracked file set",
            request.repo_path
        )));
    }
    let is_snapshot_untracked = !in_fixed_index
        && snapshot_entry.is_some_and(|entry| entry.worktree_status == FileChangeStatus::Untracked);

    let runner = ProcessRunner::new(env_state.clone());
    let anchor_probe_ctx = LiveAnchorProbeCtx {
        handle,
        runner: &runner,
        snapshot: &snapshot,
        fixed: &fixed,
        validated: &validated,
        canonical_repo_path: &canonical_repo_path,
        basis: raw_basis,
    };

    // P1-05 读前实时来源一致性校验：核对规范 git_dir、HEAD、.git/index 指纹与目标文件来源
    let (paths, before_anchor) = probe_and_verify_live_source_anchor(&anchor_probe_ctx).await?;

    let anchor_key = DiffSourceAnchorKey {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.clone(),
        basis: raw_basis,
    };
    if !verify_bound_source_anchor(&anchor_key, &before_anchor) {
        evict_diff_caches_for_path(
            &snapshot.repo_id,
            snapshot.state_version,
            snapshot.index_version,
            &canonical_repo_path,
            raw_basis,
        );
        return Err(make_stale_state_error(
            handle,
            format!(
                "Diff source changed since initial summary for '{}' at version (state={}, index={})",
                request.repo_path, snapshot.state_version, snapshot.index_version
            ),
        ));
    }

    let cache_key = DiffSessionCacheKey {
        repo_id: snapshot.repo_id.clone(),
        state_version: snapshot.state_version,
        index_version: snapshot.index_version,
        canonical_repo_path: canonical_repo_path.clone(),
        basis: raw_basis,
        ignore_whitespace: request.ignore_whitespace,
    };

    // P1-08：命中同来源缓存时直接按片返回，避免每次分片展开重复执行 `git diff` 与全量行解析
    if let Some(cached) = get_cached_file_diff(&cache_key) {
        if cached.source_anchor != before_anchor {
            evict_diff_caches_for_path(
                &snapshot.repo_id,
                snapshot.state_version,
                snapshot.index_version,
                &canonical_repo_path,
                raw_basis,
            );
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Cached diff source drifted for '{}'; refresh repository snapshot before retrying",
                    request.repo_path
                ),
            ));
        }
        let needs_post_disk_recheck = matches!(
            cached.payload,
            CachedFileDiffPayload::OversizedUntracked { .. }
        ) && request.hunk_index.is_some();
        let response = build_response_from_cached(&cached, &snapshot, &request, handle).await?;
        if needs_post_disk_recheck {
            let (_after_paths, after_anchor) =
                probe_and_verify_live_source_anchor(&anchor_probe_ctx).await?;
            if after_anchor != before_anchor {
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Target source changed while reading diff chunk for '{}'",
                        request.repo_path
                    ),
                ));
            }
        }
        let (after_state, after_index) = handle.current_versions();
        if after_state != snapshot.state_version || after_index != snapshot.index_version {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository state changed while reading diff for '{}': requested (state={}, index={}), current (state={}, index={})",
                    request.repo_path,
                    request.state_version,
                    request.index_version,
                    after_state,
                    after_index,
                ),
            ));
        }
        return Ok(response);
    }

    // 缓存未命中：按分支构造结构化 Diff（未跟踪文件直构结构化 Diff，不拼接假补丁头二次解析）
    let built_cached = if raw_basis == RawDiffBasis::Unstaged && is_snapshot_untracked {
        let wt_owned = before_anchor.canonical_worktree_root.clone();
        let rel_owned = validated.rel_path.clone();
        let untracked = tokio::task::spawn_blocking(move || {
            read_untracked_structured_diff_direct(&wt_owned, &rel_owned)
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining direct untracked diff build task: {err}"
            ))
        })??;

        build_cached_from_untracked(
            &snapshot,
            &request,
            canonical_repo_path.clone(),
            display_path,
            &target_git_path,
            before_anchor.clone(),
            untracked,
        )
    } else if raw_basis == RawDiffBasis::Unstaged && !in_fixed_index {
        // 暂存删除且快照认定工作区不存在（非未跟踪）：校验工作区仍为缺失状态，若外部重新创建则报 StaleState
        if !matches!(
            before_anchor.target,
            LiveDiffTargetAnchor::Unstaged(WorktreeTargetFingerprint::Missing)
        ) {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Staged-deleted file '{}' reappeared in worktree after snapshot was captured",
                    request.repo_path
                ),
            ));
        }
        let empty_parsed = ParsedUnifiedDiff {
            kind: DiffKind::Text,
            old_mode: None,
            new_mode: None,
            old_path: None,
            new_path: None,
            hunks: Vec::new(),
            binary_notice: None,
        };
        build_cached_from_parsed(
            &snapshot,
            &request,
            canonical_repo_path.clone(),
            display_path,
            before_anchor.clone(),
            empty_parsed,
            None,
            DiffFingerprintPayload::RawDiffBytes(Vec::new()),
        )
    } else {
        let fetch_ctx = TrackedDiffFetchCtx {
            runner: &runner,
            paths: &paths,
            canonical_worktree_root: &before_anchor.canonical_worktree_root,
            snapshot: &snapshot,
            validated: &validated,
            canonical_repo_path: &canonical_repo_path,
        };
        let raw_bytes =
            fetch_tracked_file_diff_payload(&fetch_ctx, raw_basis, request.ignore_whitespace)
                .await?;

        // 若快照认定目标文件在工作区未修改，而实时 Unstaged diff 非空，则说明工作区在未刷新前已被外部修改
        let snapshot_worktree_unmodified = snapshot_entry
            .is_none_or(|entry| entry.worktree_status == FileChangeStatus::Unmodified);
        if raw_basis == RawDiffBasis::Unstaged
            && snapshot_worktree_unmodified
            && !raw_bytes.is_empty()
        {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Tracked file '{}' was modified externally in worktree after snapshot was captured",
                    request.repo_path
                ),
            ));
        }

        let parsed = parse_single_file_unified_diff(&raw_bytes, &target_git_path, false);
        let known_binary_bytes = if parsed.kind == DiffKind::Binary {
            probe_binary_byte_size_readonly(
                &runner,
                &before_anchor.canonical_worktree_root,
                &snapshot,
                &fixed,
                &validated,
                &canonical_repo_path,
                raw_basis,
            )
            .await
        } else {
            None
        };

        build_cached_from_parsed(
            &snapshot,
            &request,
            canonical_repo_path.clone(),
            display_path,
            before_anchor.clone(),
            parsed,
            known_binary_bytes,
            DiffFingerprintPayload::RawDiffBytes(raw_bytes),
        )
    };

    let cached_arc = Arc::new(built_cached);
    let response = build_response_from_cached(&cached_arc, &snapshot, &request, handle).await?;

    // P1-05 读后二次实时来源一致性校验 + 内存版本号复核，严禁跨状态拼接或返回过期差异
    let (_after_paths, after_anchor) =
        probe_and_verify_live_source_anchor(&anchor_probe_ctx).await?;
    if after_anchor != before_anchor {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository or target source changed while reading diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let (after_state, after_index) = handle.current_versions();
    if after_state != snapshot.state_version || after_index != snapshot.index_version {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository state changed while reading diff for '{}': requested (state={}, index={}), current (state={}, index={})",
                request.repo_path,
                request.state_version,
                request.index_version,
                after_state,
                after_index,
            ),
        ));
    }

    // 读前读后来源均一致后，绑定会话锚点并写入有界缓存供后续分片复用
    bind_source_anchor(anchor_key, before_anchor);
    insert_cached_file_diff(cache_key, cached_arc);

    Ok(response)
}

/// 已跟踪单文件结构化 Diff 读取上下文
struct TrackedDiffFetchCtx<'a> {
    runner: &'a ProcessRunner,
    paths: &'a state::RepoGitPaths,
    canonical_worktree_root: &'a Path,
    snapshot: &'a RepoSnapshot,
    validated: &'a ValidatedRepoPath,
    canonical_repo_path: &'a str,
}

/// 未跟踪工作区文件的直接结构化读取结果（严禁先拼接未转义假补丁再二次解析）
enum UntrackedDirectOutcome {
    Missing,
    Text {
        mode: u32,
        bytes: Vec<u8>,
        content_hash: String,
    },
    OversizedText {
        mode: u32,
        canonical_file: PathBuf,
        byte_len: u64,
        content_hash: String,
        total_lines: usize,
        total_bytes: usize,
        max_line_chars: usize,
        spans: Vec<OversizedChunkSpan>,
    },
    GiantTextSummary {
        mode: u32,
        byte_len: u64,
        content_hash: String,
    },
    Binary {
        mode: u32,
        byte_len: usize,
        content_hash: String,
    },
}

/// 解析后的单个 Hunk（含稳定 `hunk_id` 与全部行）
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedDiffHunk {
    hunk_id: String,
    hunk_index: u32,
    lines: Vec<DiffLine>,
}

/// 解析后的单文件 Unified Diff 结构
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUnifiedDiff {
    kind: DiffKind,
    old_mode: Option<String>,
    new_mode: Option<String>,
    old_path: Option<String>,
    new_path: Option<String>,
    hunks: Vec<ParsedDiffHunk>,
    binary_notice: Option<String>,
}

/// 单个 `diff --git` 区块的中间解析结果
struct RawParsedSection {
    old_mode: Option<String>,
    new_mode: Option<String>,
    old_path: Option<String>,
    new_path: Option<String>,
    diff_header_matches_target: bool,
    saw_new_file_mode: bool,
    saw_deleted_file_mode: bool,
    has_diff_header: bool,
    is_rename: bool,
    is_binary: bool,
    binary_notice: Option<String>,
    hunks: Vec<ParsedDiffHunk>,
}

/// 纯只读读取已跟踪单文件原始差异（绝不运行 `git add -N` 或任何写入 Index/工作区的操作）
async fn fetch_tracked_file_diff_payload(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
    ignore_whitespace: bool,
) -> Result<Vec<u8>, AppError> {
    // 复用既有属性过滤驱动发现与精准只读 Filter 降级恢复逻辑
    let detected_filters = discover_attributes_filters(
        ctx.runner,
        ctx.paths,
        ctx.canonical_worktree_root,
        basis,
        Some(ctx.validated.os_path_spec.as_os_str()),
        None,
    )
    .await?;

    let mut path_specs = Vec::with_capacity(2);
    let mut detect_copies = false;
    if basis == RawDiffBasis::Staged {
        if let Some(entry) = ctx
            .snapshot
            .files
            .iter()
            .find(|item| item.repo_path == ctx.canonical_repo_path)
        {
            if matches!(
                entry.index_status,
                FileChangeStatus::Renamed | FileChangeStatus::Copied
            ) {
                detect_copies = entry.index_status == FileChangeStatus::Copied;
                if let Some(old_path_encoded) = entry.old_path.as_deref() {
                    if let Ok(validated_old) = validate_and_resolve_repo_path(
                        ctx.canonical_worktree_root,
                        old_path_encoded,
                    ) {
                        path_specs.push(validated_old.os_path_spec);
                    }
                }
            }
        }
    }
    path_specs.push(ctx.validated.os_path_spec.clone());

    let empty_tree_oid = select_empty_tree_oid(&ctx.paths.git_dir, &ctx.paths.common_dir);
    let diff_args = build_structured_diff_args(
        basis,
        ctx.snapshot.head_kind,
        empty_tree_oid,
        ignore_whitespace,
        detect_copies,
        &path_specs,
    );

    let recovered = run_readonly_git_with_filter_recovery(
        ctx.runner,
        ctx.paths,
        ctx.canonical_worktree_root,
        &diff_args,
        &detected_filters,
        Some(ctx.validated.os_path_spec.as_os_str()),
        basis,
        None,
        READONLY_GIT_TIMEOUT,
        "git diff",
    )
    .await?;

    Ok(recovered.output.stdout)
}

/// 组装 10D.1 结构化单文件只读 `git diff` 参数（显式锁定 `a/`/`b/` 前缀，支持 `-w`、Unborn 空树与重命名探测）
fn build_structured_diff_args(
    basis: RawDiffBasis,
    head_kind: HeadKind,
    empty_tree_oid: &str,
    ignore_whitespace: bool,
    detect_copies: bool,
    path_specs: &[OsString],
) -> Vec<OsString> {
    let mut args = vec![OsString::from("diff")];
    if basis == RawDiffBasis::Staged {
        args.push(OsString::from("--cached"));
    }
    args.push(OsString::from("--no-color"));
    args.push(OsString::from("--no-ext-diff"));
    args.push(OsString::from("--no-textconv"));
    args.push(OsString::from("--src-prefix=a/"));
    args.push(OsString::from("--dst-prefix=b/"));
    if basis == RawDiffBasis::Staged {
        args.push(OsString::from(if detect_copies { "-C" } else { "-M" }));
    }
    if ignore_whitespace {
        args.push(OsString::from("-w"));
    }
    if basis == RawDiffBasis::Staged && head_kind == HeadKind::Unborn {
        args.push(OsString::from(empty_tree_oid));
    }
    if !path_specs.is_empty() {
        args.push(OsString::from("--"));
        args.extend(path_specs.iter().cloned());
    }
    args
}

/// 纯只读直接读取未跟踪工作区普通文件（支持 <=16 MiB 内存直构、16~64 MiB 流式分片建索引、>64 MiB 有界摘要及任意体积二进制摘要）
fn read_untracked_structured_diff_direct(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<UntrackedDirectOutcome, AppError> {
    ensure_no_symlink_parent_traversal(canonical_worktree_root, rel_path)?;
    let full_path = canonical_worktree_root.join(rel_path);

    let meta = match fs::symlink_metadata(&full_path) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(UntrackedDirectOutcome::Missing);
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to inspect untracked worktree file {}: {err}",
                full_path.display()
            )));
        }
    };

    if meta.file_type().is_symlink() {
        return Err(AppError::invalid_input(format!(
            "Refusing to follow symbolic link for untracked file diff: {}",
            rel_path.display()
        )));
    }
    if !meta.is_file() {
        return Err(AppError::invalid_input(format!(
            "Target path for untracked file diff is not a regular file: {}",
            rel_path.display()
        )));
    }

    let canonical_file = fs::canonicalize(&full_path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize untracked file {}: {err}",
            full_path.display()
        ))
    })?;
    if !canonical_file.starts_with(canonical_worktree_root) {
        return Err(AppError::invalid_input(
            "Target file escapes repository worktree root",
        ));
    }

    let mode = if platform::is_executable_file(&canonical_file) {
        0o100755
    } else {
        0o100644
    };
    let file_len = meta.len();

    // 超出 64 MiB：有界嗅探并产出二进制或超大文本摘要，不再无界分配内存或硬拒绝文本文件
    if file_len > MAX_OVERSIZED_UNTRACKED_INDEX_BYTES {
        let mut file = fs::File::open(&canonical_file).map_err(|err| {
            AppError::io_error(format!(
                "Failed to open oversized untracked file {}: {err}",
                canonical_file.display()
            ))
        })?;
        let mut head = [0u8; BINARY_SNIFF_LEN];
        let n = read_up_to(&mut file, &mut head).map_err(|err| {
            AppError::io_error(format!(
                "Failed to sniff oversized untracked file {}: {err}",
                canonical_file.display()
            ))
        })?;
        let bounded_digest = hash_regular_file_bounded(&canonical_file, file_len).ok();
        let mut hasher = Sha256::new();
        hasher.update(b"giant-untracked-v1\0");
        hasher.update(&file_len.to_be_bytes());
        hasher.update(&head[..n]);
        if let Some(digest) = bounded_digest {
            hasher.update(&digest);
        }
        let content_hash = hasher.finalize_hex();
        if head[..n].contains(&0) {
            return Ok(UntrackedDirectOutcome::Binary {
                mode,
                byte_len: usize::try_from(file_len).unwrap_or(usize::MAX),
                content_hash,
            });
        }
        return Ok(UntrackedDirectOutcome::GiantTextSummary {
            mode,
            byte_len: file_len,
            content_hash,
        });
    }

    // 16 MiB ~ 64 MiB：流式恒定内存建索引，支持按片 O(1) 磁盘寻址（同时检测全量是否含 NUL）
    if file_len > MAX_READONLY_DIFF_FILE_BYTES {
        return index_oversized_untracked_file(&canonical_file, mode, file_len);
    }

    let file = fs::File::open(&canonical_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to open untracked worktree file {}: {err}",
            canonical_file.display()
        ))
    })?;
    let mut bytes = Vec::with_capacity(file_len.min(64 * 1024) as usize);
    let mut limited = file.take(MAX_READONLY_DIFF_FILE_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read untracked worktree file {}: {err}",
            canonical_file.display()
        ))
    })?;
    if (bytes.len() as u64) > MAX_READONLY_DIFF_FILE_BYTES {
        // 文件在读取瞬间膨胀超过 16 MiB：转交有界流式索引处理（若继续变化则由读后 P1-05 锚点拦截）
        return index_oversized_untracked_file(
            &canonical_file,
            mode,
            MAX_OVERSIZED_UNTRACKED_INDEX_BYTES,
        );
    }

    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    let content_hash = hasher.finalize_hex();

    if bytes.contains(&0) {
        return Ok(UntrackedDirectOutcome::Binary {
            mode,
            byte_len: bytes.len(),
            content_hash,
        });
    }

    Ok(UntrackedDirectOutcome::Text {
        mode,
        bytes,
        content_hash,
    })
}

/// 超大未跟踪文本流式分片索引构造器（单分片严格满足 `<= 500 行` 与 `<= 128 KiB`）
struct OversizedChunkBuilder {
    spans: Vec<OversizedChunkSpan>,
    active_whole: Option<(u64, u64, u32, usize, usize)>,
    running_offset_lines: usize,
    running_offset_bytes: usize,
}

impl OversizedChunkBuilder {
    fn new() -> Self {
        Self {
            spans: Vec::new(),
            active_whole: None,
            running_offset_lines: 0,
            running_offset_bytes: 0,
        }
    }

    fn flush_active_whole(&mut self) {
        if let Some((file_start, file_end, start_line_no, line_count, byte_size)) =
            self.active_whole.take()
        {
            self.spans.push(OversizedChunkSpan {
                slice: DiffChunkSlice {
                    hunk_id: "hunk-0".to_string(),
                    hunk_index: 0,
                    chunk_index: 0,
                    total_chunks: 0,
                    offset_lines: self.running_offset_lines,
                    offset_bytes: self.running_offset_bytes,
                    line_count,
                    byte_size,
                },
                file_start,
                file_end,
                start_line_no,
                is_continuation_fragment: false,
                append_no_newline: false,
            });
            self.running_offset_lines = self.running_offset_lines.saturating_add(line_count);
            self.running_offset_bytes = self.running_offset_bytes.saturating_add(byte_size);
        }
    }

    fn push_whole_line(
        &mut self,
        line_file_start: u64,
        line_file_end: u64,
        line_no: u32,
        lossy_bytes: usize,
    ) {
        let appended =
            if let Some((_, cur_end, _, cur_lines, cur_bytes)) = self.active_whole.as_mut() {
                let candidate_lines = *cur_lines + 1;
                let candidate_bytes = cur_bytes.saturating_add(lossy_bytes);
                if *cur_end == line_file_start
                    && !evaluate_chunk_limits(candidate_lines, candidate_bytes)
                {
                    *cur_end = line_file_end;
                    *cur_lines = candidate_lines;
                    *cur_bytes = candidate_bytes;
                    true
                } else {
                    false
                }
            } else {
                false
            };
        if appended {
            return;
        }
        self.flush_active_whole();
        self.active_whole = Some((line_file_start, line_file_end, line_no, 1, lossy_bytes));
    }

    fn push_continuation_fragment(
        &mut self,
        frag_file_start: u64,
        frag_file_end: u64,
        line_no: u32,
        lossy_bytes: usize,
    ) {
        self.flush_active_whole();
        self.spans.push(OversizedChunkSpan {
            slice: DiffChunkSlice {
                hunk_id: "hunk-0".to_string(),
                hunk_index: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: self.running_offset_lines,
                offset_bytes: self.running_offset_bytes,
                line_count: 1,
                byte_size: lossy_bytes,
            },
            file_start: frag_file_start,
            file_end: frag_file_end,
            start_line_no: line_no,
            is_continuation_fragment: true,
            append_no_newline: false,
        });
        self.running_offset_lines = self.running_offset_lines.saturating_add(1);
        self.running_offset_bytes = self.running_offset_bytes.saturating_add(lossy_bytes);
    }

    fn push_no_newline(&mut self) {
        let nn_bytes = NO_NEWLINE_TEXT.len();
        if let Some((file_start, file_end, start_line_no, line_count, byte_size)) =
            self.active_whole.take()
        {
            if !evaluate_chunk_limits(line_count + 1, byte_size.saturating_add(nn_bytes)) {
                self.spans.push(OversizedChunkSpan {
                    slice: DiffChunkSlice {
                        hunk_id: "hunk-0".to_string(),
                        hunk_index: 0,
                        chunk_index: 0,
                        total_chunks: 0,
                        offset_lines: self.running_offset_lines,
                        offset_bytes: self.running_offset_bytes,
                        line_count: line_count + 1,
                        byte_size: byte_size.saturating_add(nn_bytes),
                    },
                    file_start,
                    file_end,
                    start_line_no,
                    is_continuation_fragment: false,
                    append_no_newline: true,
                });
                self.running_offset_lines =
                    self.running_offset_lines.saturating_add(line_count + 1);
                self.running_offset_bytes = self
                    .running_offset_bytes
                    .saturating_add(byte_size.saturating_add(nn_bytes));
                return;
            }
            self.active_whole = Some((file_start, file_end, start_line_no, line_count, byte_size));
            self.flush_active_whole();
        }
        self.spans.push(OversizedChunkSpan {
            slice: DiffChunkSlice {
                hunk_id: "hunk-0".to_string(),
                hunk_index: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: self.running_offset_lines,
                offset_bytes: self.running_offset_bytes,
                line_count: 1,
                byte_size: nn_bytes,
            },
            file_start: 0,
            file_end: 0,
            start_line_no: 0,
            is_continuation_fragment: true,
            append_no_newline: true,
        });
        self.running_offset_lines = self.running_offset_lines.saturating_add(1);
        self.running_offset_bytes = self.running_offset_bytes.saturating_add(nn_bytes);
    }

    fn finalize(mut self) -> Vec<OversizedChunkSpan> {
        self.flush_active_whole();
        let total_chunks = u32::try_from(self.spans.len()).unwrap_or(u32::MAX);
        for (idx, span) in self.spans.iter_mut().enumerate() {
            span.slice.chunk_index = u32::try_from(idx).unwrap_or(u32::MAX);
            span.slice.total_chunks = total_chunks;
        }
        self.spans
    }
}

/// 在原始字节前缀中查找最大合法切片，使其经 `String::from_utf8_lossy` 后的字节长度严格 `<= max_lossy_bytes` 且绝不切裂 UTF-8 字符
fn safe_raw_prefix_within_lossy_limit(raw: &[u8], max_lossy_bytes: usize) -> (usize, usize) {
    let mut raw_pos = 0usize;
    let mut lossy_len = 0usize;
    while raw_pos < raw.len() {
        match std::str::from_utf8(&raw[raw_pos..]) {
            Ok(valid) => {
                let rem_budget = max_lossy_bytes.saturating_sub(lossy_len);
                let take = floor_utf8_char_boundary(valid, rem_budget);
                raw_pos += take;
                lossy_len += take;
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    let valid = std::str::from_utf8(&raw[raw_pos..raw_pos + valid_len])
                        .expect("valid_up_to prefix must be valid UTF-8");
                    let rem_budget = max_lossy_bytes.saturating_sub(lossy_len);
                    if valid.len() > rem_budget {
                        let take = floor_utf8_char_boundary(valid, rem_budget);
                        raw_pos += take;
                        lossy_len += take;
                        break;
                    }
                    raw_pos += valid_len;
                    lossy_len += valid_len;
                }
                match err.error_len() {
                    Some(invalid_len) => {
                        if lossy_len + 3 > max_lossy_bytes {
                            break;
                        }
                        raw_pos += invalid_len;
                        lossy_len += 3;
                    }
                    None => break,
                }
            }
        }
    }
    (raw_pos, lossy_len)
}

struct OversizedLineCounters {
    current_line_chars: usize,
    total_lines: usize,
    total_bytes: usize,
    max_line_chars: usize,
}

fn flush_oversized_completed_line(
    line_buf: &mut Vec<u8>,
    line_buf_file_start: u64,
    line_record_file_end: u64,
    line_no: u32,
    already_split: bool,
    counters: &mut OversizedLineCounters,
    builder: &mut OversizedChunkBuilder,
) {
    if line_buf.last() == Some(&b'\r') {
        line_buf.pop();
    }

    if !already_split {
        let lossy = String::from_utf8_lossy(line_buf);
        if lossy.len() <= DIFF_CHUNK_MAX_BYTES {
            let line_chars = count_line_chars(&lossy);
            counters.total_lines = counters.total_lines.saturating_add(1);
            counters.total_bytes = counters.total_bytes.saturating_add(lossy.len());
            counters.max_line_chars = counters.max_line_chars.max(line_chars);
            builder.push_whole_line(
                line_buf_file_start,
                line_record_file_end,
                line_no,
                lossy.len(),
            );
            return;
        }
    }

    let mut offset = 0usize;
    while offset < line_buf.len() {
        let rem = &line_buf[offset..];
        let (mut take_raw, mut lossy_len) =
            safe_raw_prefix_within_lossy_limit(rem, DIFF_CHUNK_MAX_BYTES);
        if take_raw == 0 {
            take_raw = rem.len();
            lossy_len = String::from_utf8_lossy(rem).len();
        }
        let frag = &rem[..take_raw];
        let frag_chars = count_line_chars(&String::from_utf8_lossy(frag));
        counters.current_line_chars = counters.current_line_chars.saturating_add(frag_chars);
        counters.total_bytes = counters.total_bytes.saturating_add(lossy_len);
        let frag_start = line_buf_file_start + offset as u64;
        let frag_end = frag_start + take_raw as u64;
        builder.push_continuation_fragment(frag_start, frag_end, line_no, lossy_len);
        offset += take_raw;
    }

    counters.total_lines = counters.total_lines.saturating_add(1);
    counters.max_line_chars = counters.max_line_chars.max(counters.current_line_chars);
}

/// 流式恒定内存扫描超大未跟踪文件（16 MiB ~ 64 MiB）：产出精确 `OversizedChunkSpan` 索引或二进制摘要
fn index_oversized_untracked_file(
    canonical_file: &Path,
    mode: u32,
    expected_max_bytes: u64,
) -> Result<UntrackedDirectOutcome, AppError> {
    let mut file = fs::File::open(canonical_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to open oversized untracked file {}: {err}",
            canonical_file.display()
        ))
    })?;
    let mut read_buf = vec![0u8; 64 * 1024];
    let mut hasher = Sha256::new();
    let mut file_offset: u64 = 0;
    let mut line_buf: Vec<u8> = Vec::with_capacity(4 * 1024);
    let mut line_buf_file_start: u64 = 0;
    let mut current_line_split = false;
    let mut current_line_no: u32 = 1;
    let mut last_byte_was_newline = false;
    let mut found_nul = false;
    let mut counters = OversizedLineCounters {
        current_line_chars: 0,
        total_lines: 0,
        total_bytes: 0,
        max_line_chars: 0,
    };
    let mut builder = OversizedChunkBuilder::new();
    let hard_cap = expected_max_bytes.max(MAX_OVERSIZED_UNTRACKED_INDEX_BYTES);

    loop {
        let n = match file.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to stream oversized untracked file {}: {err}",
                    canonical_file.display()
                )));
            }
        };

        let chunk = &read_buf[..n];
        hasher.update(chunk);

        if file_offset.saturating_add(n as u64) > hard_cap {
            let grown_len = file_offset.saturating_add(n as u64);
            let content_hash = hasher.finalize_hex();
            if found_nul || chunk.contains(&0) {
                return Ok(UntrackedDirectOutcome::Binary {
                    mode,
                    byte_len: usize::try_from(grown_len).unwrap_or(usize::MAX),
                    content_hash,
                });
            }
            return Ok(UntrackedDirectOutcome::GiantTextSummary {
                mode,
                byte_len: grown_len,
                content_hash,
            });
        }

        if found_nul {
            file_offset = file_offset.saturating_add(n as u64);
            continue;
        }

        if chunk.contains(&0) {
            found_nul = true;
            line_buf.clear();
            line_buf.shrink_to_fit();
            builder = OversizedChunkBuilder::new();
            file_offset = file_offset.saturating_add(n as u64);
            continue;
        }

        let mut pos = 0usize;
        while pos < n {
            let rest = &chunk[pos..n];
            if let Some(rel_nl) = rest.iter().position(|&b| b == b'\n') {
                let seg = &rest[..rel_nl];
                let seg_file_start = file_offset + pos as u64;
                let nl_file_end = seg_file_start + rel_nl as u64 + 1;

                if line_buf.is_empty() && !current_line_split {
                    line_buf_file_start = seg_file_start;
                }
                line_buf.extend_from_slice(seg);
                flush_oversized_completed_line(
                    &mut line_buf,
                    line_buf_file_start,
                    nl_file_end,
                    current_line_no,
                    current_line_split,
                    &mut counters,
                    &mut builder,
                );
                line_buf.clear();
                line_buf_file_start = nl_file_end;
                current_line_split = false;
                counters.current_line_chars = 0;
                current_line_no = current_line_no.saturating_add(1);
                last_byte_was_newline = true;
                pos += rel_nl + 1;
            } else {
                let seg_file_start = file_offset + pos as u64;
                if line_buf.is_empty() && !current_line_split {
                    line_buf_file_start = seg_file_start;
                }
                line_buf.extend_from_slice(rest);
                last_byte_was_newline = false;
                // 留出 4 字节尾缓冲以防切裂行尾 `\r` 或多字节 UTF-8 字符
                while line_buf.len() >= DIFF_CHUNK_MAX_BYTES + 4 {
                    let safe_window = line_buf.len() - 4;
                    let (take_raw, lossy_len) = safe_raw_prefix_within_lossy_limit(
                        &line_buf[..safe_window],
                        DIFF_CHUNK_MAX_BYTES,
                    );
                    if take_raw == 0 {
                        break;
                    }
                    let frag_chars =
                        count_line_chars(&String::from_utf8_lossy(&line_buf[..take_raw]));
                    counters.current_line_chars =
                        counters.current_line_chars.saturating_add(frag_chars);
                    counters.total_bytes = counters.total_bytes.saturating_add(lossy_len);
                    let frag_end = line_buf_file_start + take_raw as u64;
                    builder.push_continuation_fragment(
                        line_buf_file_start,
                        frag_end,
                        current_line_no,
                        lossy_len,
                    );
                    line_buf.drain(..take_raw);
                    line_buf_file_start = frag_end;
                    current_line_split = true;
                }
                break;
            }
        }
        file_offset = file_offset.saturating_add(n as u64);
    }

    let content_hash = hasher.finalize_hex();
    if found_nul {
        return Ok(UntrackedDirectOutcome::Binary {
            mode,
            byte_len: usize::try_from(file_offset).unwrap_or(usize::MAX),
            content_hash,
        });
    }

    if !line_buf.is_empty() || current_line_split {
        flush_oversized_completed_line(
            &mut line_buf,
            line_buf_file_start,
            file_offset,
            current_line_no,
            current_line_split,
            &mut counters,
            &mut builder,
        );
    }

    if file_offset > 0 && !last_byte_was_newline {
        counters.total_lines = counters.total_lines.saturating_add(1);
        counters.total_bytes = counters.total_bytes.saturating_add(NO_NEWLINE_TEXT.len());
        counters.max_line_chars = counters
            .max_line_chars
            .max(count_line_chars(NO_NEWLINE_TEXT));
        builder.push_no_newline();
    }

    let spans = builder.finalize();
    Ok(UntrackedDirectOutcome::OversizedText {
        mode,
        canonical_file: canonical_file.to_path_buf(),
        byte_len: file_offset,
        content_hash,
        total_lines: counters.total_lines,
        total_bytes: counters.total_bytes,
        max_line_chars: counters.max_line_chars,
        spans,
    })
}

/// 按磁盘字节区间按需读取超大未跟踪文本文件的单个分片（单次仅读取 `<= 128 KiB` 级别字节）
fn read_oversized_untracked_chunk_span(
    canonical_file: &Path,
    span: &OversizedChunkSpan,
) -> Result<Vec<DiffLine>, AppError> {
    let raw_len = span.file_end.saturating_sub(span.file_start);
    let raw_len_usize = usize::try_from(raw_len)
        .map_err(|_| AppError::internal_error("Oversized chunk byte span overflows usize"))?;
    let mut buf = vec![0u8; raw_len_usize];
    if raw_len_usize > 0 {
        let mut file = fs::File::open(canonical_file).map_err(|err| {
            AppError::io_error(format!(
                "Failed to open untracked file chunk {}: {err}",
                canonical_file.display()
            ))
        })?;
        file.seek(SeekFrom::Start(span.file_start)).map_err(|err| {
            AppError::io_error(format!(
                "Failed to seek untracked file chunk {}: {err}",
                canonical_file.display()
            ))
        })?;
        let read_n = read_up_to(&mut file, &mut buf).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read untracked file chunk {}: {err}",
                canonical_file.display()
            ))
        })?;
        if read_n != raw_len_usize {
            return Err(AppError::stale_state(
                format!(
                    "Untracked file truncated while reading diff chunk {} (expected {} bytes, read {} bytes)",
                    span.slice.chunk_index, raw_len_usize, read_n
                ),
                None,
                None,
                None,
            ));
        }
    }

    let hunk_id = span.slice.hunk_id.clone();
    let mut lines = Vec::with_capacity(span.slice.line_count);
    if span.is_continuation_fragment {
        if !buf.is_empty() {
            lines.push(DiffLine {
                kind: DiffLineKind::Addition,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: Some(span.start_line_no),
                content: String::from_utf8_lossy(&buf).into_owned(),
            });
        }
    } else {
        for (idx, line_bytes) in split_raw_lines(&buf).into_iter().enumerate() {
            lines.push(DiffLine {
                kind: DiffLineKind::Addition,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: Some(
                    span.start_line_no
                        .saturating_add(u32::try_from(idx).unwrap_or(u32::MAX)),
                ),
                content: String::from_utf8_lossy(line_bytes).into_owned(),
            });
        }
    }
    if span.append_no_newline {
        lines.push(DiffLine {
            kind: DiffLineKind::NoNewline,
            hunk_id,
            old_line_number: None,
            new_line_number: None,
            content: NO_NEWLINE_TEXT.to_string(),
        });
    }
    Ok(lines)
}

/// 直接按行构造未跟踪纯文本文件的结构化 `ParsedUnifiedDiff`（P1-10：绝不拼接未转义假补丁头二次解析）
fn build_untracked_text_parsed_diff(
    target_git_path: &str,
    mode: u32,
    bytes: &[u8],
) -> ParsedUnifiedDiff {
    let mut hunks = Vec::new();
    if !bytes.is_empty() {
        let raw_lines = split_raw_lines(bytes);
        let has_trailing_newline = bytes.ends_with(b"\n");
        let mut lines = Vec::with_capacity(raw_lines.len() + usize::from(!has_trailing_newline));
        let hunk_id = "hunk-0".to_string();
        for (idx, line_bytes) in raw_lines.into_iter().enumerate() {
            lines.push(DiffLine {
                kind: DiffLineKind::Addition,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: Some(u32::try_from(idx + 1).unwrap_or(u32::MAX)),
                content: String::from_utf8_lossy(line_bytes).into_owned(),
            });
        }
        if !has_trailing_newline {
            lines.push(DiffLine {
                kind: DiffLineKind::NoNewline,
                hunk_id: hunk_id.clone(),
                old_line_number: None,
                new_line_number: None,
                content: NO_NEWLINE_TEXT.to_string(),
            });
        }
        hunks.push(ParsedDiffHunk {
            hunk_id,
            hunk_index: 0,
            lines,
        });
    }

    ParsedUnifiedDiff {
        kind: DiffKind::Text,
        old_mode: None,
        new_mode: Some(format!("{mode:06o}")),
        old_path: None,
        new_path: Some(target_git_path.to_string()),
        hunks,
        binary_notice: None,
    }
}

/// 纯只读探测已跟踪二进制文件的字节大小用于摘要提示（P2-01：暂存删除二进制文件通过 `git cat-file -s HEAD:<path>` 读取旧 blob 实际字节数）
async fn probe_binary_byte_size_readonly(
    runner: &ProcessRunner,
    canonical_worktree_root: &Path,
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    validated: &ValidatedRepoPath,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
) -> Option<usize> {
    if basis == RawDiffBasis::Unstaged {
        let wt_owned = canonical_worktree_root.to_path_buf();
        let rel_owned = validated.rel_path.clone();
        let wt_size = tokio::task::spawn_blocking(move || {
            let candidate = wt_owned.join(rel_owned);
            let meta = fs::symlink_metadata(&candidate).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            Some(usize::try_from(meta.len()).unwrap_or(usize::MAX))
        })
        .await
        .ok()
        .flatten();
        if wt_size.is_some() {
            return wt_size;
        }
    }

    if let Some(entry) = fixed
        .entries
        .iter()
        .find(|item| item.stage == 0 && item.repo_path == canonical_repo_path)
    {
        if entry.mode != 0o160000 && entry.mode != 0o120000 {
            if let Ok(Some(size)) =
                read_git_object_size(runner, canonical_worktree_root, &entry.blob_oid, None).await
            {
                return Some(usize::try_from(size).unwrap_or(usize::MAX));
            }
        }
    }

    if basis == RawDiffBasis::Staged && snapshot.head_kind != HeadKind::Unborn {
        let mut head_spec_bytes = Vec::with_capacity(5 + validated.raw_bytes.len());
        head_spec_bytes.extend_from_slice(b"HEAD:");
        head_spec_bytes.extend_from_slice(&validated.raw_bytes);
        if let Ok(head_spec_path) = platform::path_buf_from_raw_bytes(&head_spec_bytes) {
            let head_spec_os = head_spec_path.into_os_string();
            if let Ok(Some(size)) =
                read_git_object_size_os(runner, canonical_worktree_root, &head_spec_os, None).await
            {
                return Some(usize::try_from(size).unwrap_or(usize::MAX));
            }
        }
    }

    None
}

/// 将原始字节按 `\n` 拆分为逐行切片并剥离末尾 `\r`（避免尾部换行产生虚假空行）
fn split_raw_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            let mut end = idx;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            out.push(&bytes[start..end]);
            start = idx + 1;
        }
    }
    if start < bytes.len() {
        let mut end = bytes.len();
        if end > start && bytes[end - 1] == b'\r' {
            end -= 1;
        }
        out.push(&bytes[start..end]);
    }
    out
}

/// 按 `diff --git ` 边界拆分原始差异为单文件区块列表
fn split_diff_sections(raw_bytes: &[u8]) -> Vec<Vec<&[u8]>> {
    let lines = split_raw_lines(raw_bytes);
    if lines.is_empty() {
        return Vec::new();
    }
    let mut sections: Vec<Vec<&[u8]>> = Vec::new();
    for line in lines {
        if line.starts_with(b"diff --git ") {
            sections.push(vec![line]);
        } else if let Some(last) = sections.last_mut() {
            last.push(line);
        } else {
            sections.push(vec![line]);
        }
    }
    sections
}

fn is_target_deleted_section(section: &RawParsedSection, target_path: &str) -> bool {
    section.saw_deleted_file_mode
        && !section.is_rename
        && (section.old_path.as_deref() == Some(target_path) || section.diff_header_matches_target)
}

fn is_target_new_section(section: &RawParsedSection, target_path: &str) -> bool {
    section.saw_new_file_mode
        && !section.is_rename
        && (section.new_path.as_deref() == Some(target_path) || section.diff_header_matches_target)
}

fn find_typechange_section_pair(
    sections: &[RawParsedSection],
    target_path: &str,
) -> Option<(usize, usize)> {
    let del_idx = sections
        .iter()
        .position(|sec| is_target_deleted_section(sec, target_path))?;
    let new_idx = sections
        .iter()
        .enumerate()
        .position(|(idx, sec)| idx != del_idx && is_target_new_section(sec, target_path))?;
    Some((del_idx, new_idx))
}

/// 合并同一逻辑路径的 TypeChange 删除区段与新增区段（保留双侧 mode/path/hunks 并连续重编 `hunk_index` 与 `hunk_id`）
fn merge_typechange_sections(
    del_sec: RawParsedSection,
    new_sec: RawParsedSection,
    target_path: &str,
) -> RawParsedSection {
    let mut merged_hunks = Vec::with_capacity(del_sec.hunks.len() + new_sec.hunks.len());
    for mut hunk in del_sec.hunks.into_iter().chain(new_sec.hunks) {
        let next_index = u32::try_from(merged_hunks.len()).unwrap_or(u32::MAX);
        let next_id = format!("hunk-{next_index}");
        hunk.hunk_index = next_index;
        hunk.hunk_id = next_id.clone();
        for line in &mut hunk.lines {
            line.hunk_id = next_id.clone();
        }
        merged_hunks.push(hunk);
    }

    let binary_notice = match (del_sec.binary_notice, new_sec.binary_notice) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    RawParsedSection {
        old_mode: del_sec.old_mode.or(new_sec.old_mode),
        new_mode: new_sec.new_mode.or(del_sec.new_mode),
        old_path: del_sec.old_path.or_else(|| Some(target_path.to_string())),
        new_path: new_sec.new_path.or_else(|| Some(target_path.to_string())),
        diff_header_matches_target: true,
        saw_new_file_mode: false,
        saw_deleted_file_mode: false,
        has_diff_header: del_sec.has_diff_header || new_sec.has_diff_header,
        is_rename: false,
        is_binary: del_sec.is_binary || new_sec.is_binary,
        binary_notice,
        hunks: merged_hunks,
    }
}

/// 解析单文件 Unified Diff（识别 Text / Binary / ModeOnly / RenameOnly，支持 P1-09 同路径 TypeChange 双区段合并与连续重编 Hunk）
fn parse_single_file_unified_diff(
    raw_bytes: &[u8],
    target_path: &str,
    forced_binary: bool,
) -> ParsedUnifiedDiff {
    let sections = split_diff_sections(raw_bytes);
    if sections.is_empty() {
        return ParsedUnifiedDiff {
            kind: if forced_binary {
                DiffKind::Binary
            } else {
                DiffKind::Text
            },
            old_mode: None,
            new_mode: None,
            old_path: None,
            new_path: None,
            hunks: Vec::new(),
            binary_notice: None,
        };
    }

    let mut parsed_sections: Vec<RawParsedSection> = sections
        .iter()
        .map(|sec_lines| parse_diff_section_raw(sec_lines, target_path, forced_binary))
        .collect();

    // P1-09：同路径 TypeChange（删除 + 新增两区段）合并双方元数据与行并连续重编 hunk_index；
    // 否则按目标路径匹配（覆盖 Staged 重命名传入新旧双路径且旧路径也被新建的场景）
    let mut chosen = if parsed_sections.len() > 1 {
        if let Some((del_idx, new_idx)) =
            find_typechange_section_pair(&parsed_sections, target_path)
        {
            if del_idx > new_idx {
                let del_sec = parsed_sections.remove(del_idx);
                let new_sec = parsed_sections.remove(new_idx);
                merge_typechange_sections(del_sec, new_sec, target_path)
            } else {
                let new_sec = parsed_sections.remove(new_idx);
                let del_sec = parsed_sections.remove(del_idx);
                merge_typechange_sections(del_sec, new_sec, target_path)
            }
        } else {
            let chosen_idx = parsed_sections
                .iter()
                .position(|s| s.new_path.as_deref() == Some(target_path))
                .or_else(|| {
                    parsed_sections
                        .iter()
                        .position(|s| s.diff_header_matches_target)
                })
                .or_else(|| {
                    parsed_sections
                        .iter()
                        .position(|s| s.old_path.as_deref() == Some(target_path))
                })
                .unwrap_or(0);
            parsed_sections.swap_remove(chosen_idx)
        }
    } else {
        parsed_sections.swap_remove(0)
    };

    if chosen.has_diff_header
        || chosen.is_binary
        || chosen.is_rename
        || chosen.old_mode.is_some()
        || chosen.new_mode.is_some()
    {
        if chosen.old_path.is_none() && !chosen.saw_new_file_mode {
            chosen.old_path = Some(target_path.to_string());
        }
        if chosen.new_path.is_none() && !chosen.saw_deleted_file_mode {
            chosen.new_path = Some(target_path.to_string());
        }
    }

    let kind = if chosen.is_binary {
        chosen.hunks.clear();
        DiffKind::Binary
    } else if !chosen.hunks.is_empty() {
        DiffKind::Text
    } else if chosen.is_rename {
        DiffKind::RenameOnly
    } else if chosen.old_mode.is_some()
        && chosen.new_mode.is_some()
        && chosen.old_mode != chosen.new_mode
    {
        DiffKind::ModeOnly
    } else {
        DiffKind::Text
    };

    ParsedUnifiedDiff {
        kind,
        old_mode: chosen.old_mode,
        new_mode: chosen.new_mode,
        old_path: chosen.old_path,
        new_path: chosen.new_path,
        hunks: chosen.hunks,
        binary_notice: chosen.binary_notice,
    }
}

/// 解析单个 `diff --git` 区块的头信息、二进制标记与所有 Hunk 行
fn parse_diff_section_raw(
    lines: &[&[u8]],
    target_path: &str,
    forced_binary: bool,
) -> RawParsedSection {
    let contains_nul = lines.iter().any(|line| line.contains(&0));
    let mut section = RawParsedSection {
        old_mode: None,
        new_mode: None,
        old_path: None,
        new_path: None,
        diff_header_matches_target: false,
        saw_new_file_mode: false,
        saw_deleted_file_mode: false,
        has_diff_header: false,
        is_rename: false,
        is_binary: forced_binary || contains_nul,
        binary_notice: None,
        hunks: Vec::new(),
    };

    let mut in_hunk = false;
    let mut rem_old = 0u32;
    let mut rem_new = 0u32;
    let mut old_line_no = 0u32;
    let mut new_line_no = 0u32;
    let mut current_hunk: Option<ParsedDiffHunk> = None;

    for &line_bytes in lines {
        if !in_hunk {
            let line = String::from_utf8_lossy(line_bytes);
            if let Some((os, oc, ns, nc)) = parse_hunk_header(&line) {
                let hunk_index = u32::try_from(section.hunks.len()).unwrap_or(u32::MAX);
                in_hunk = true;
                rem_old = oc;
                rem_new = nc;
                old_line_no = os;
                new_line_no = ns;
                current_hunk = Some(ParsedDiffHunk {
                    hunk_id: format!("hunk-{hunk_index}"),
                    hunk_index,
                    lines: Vec::new(),
                });
                continue;
            }

            if line.starts_with("diff --git ") {
                section.has_diff_header = true;
                if diff_git_header_targets_path(&line, target_path) {
                    section.diff_header_matches_target = true;
                }
            } else if let Some(mode) = line.strip_prefix("old mode ") {
                section.old_mode = Some(mode.trim().to_string());
            } else if let Some(mode) = line.strip_prefix("new mode ") {
                section.new_mode = Some(mode.trim().to_string());
            } else if let Some(mode) = line.strip_prefix("new file mode ") {
                section.old_mode = None;
                section.new_mode = Some(mode.trim().to_string());
                section.saw_new_file_mode = true;
            } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
                section.old_mode = Some(mode.trim().to_string());
                section.new_mode = None;
                section.saw_deleted_file_mode = true;
            } else if let Some(rest) = line.strip_prefix("index ") {
                let mut parts = rest.split_ascii_whitespace();
                let _oids = parts.next();
                if let Some(mode_tok) = parts.next() {
                    if !section.saw_new_file_mode
                        && !section.saw_deleted_file_mode
                        && section.old_mode.is_none()
                        && section.new_mode.is_none()
                    {
                        section.old_mode = Some(mode_tok.to_string());
                        section.new_mode = Some(mode_tok.to_string());
                    }
                }
            } else if let Some(path) = line.strip_prefix("rename from ") {
                section.old_path = Some(unquote_git_diff_path(path));
                section.is_rename = true;
            } else if let Some(path) = line.strip_prefix("rename to ") {
                section.new_path = Some(unquote_git_diff_path(path));
                section.is_rename = true;
            } else if let Some(path) = line.strip_prefix("copy from ") {
                section.old_path = Some(unquote_git_diff_path(path));
            } else if let Some(path) = line.strip_prefix("copy to ") {
                section.new_path = Some(unquote_git_diff_path(path));
            } else if let Some(path) = line.strip_prefix("--- ") {
                if section.old_path.is_none() {
                    section.old_path = parse_minus_plus_path(path, "a/");
                }
            } else if let Some(path) = line.strip_prefix("+++ ") {
                if section.new_path.is_none() {
                    section.new_path = parse_minus_plus_path(path, "b/");
                }
            } else if line.starts_with("Binary files ") && line.ends_with(" differ") {
                section.is_binary = true;
                section.binary_notice = Some(line.into_owned());
                if line_bytes.starts_with(b"Binary files /dev/null and ") {
                    section.saw_new_file_mode = true;
                }
                if line_bytes.ends_with(b" and /dev/null differ") {
                    section.saw_deleted_file_mode = true;
                }
            } else if line == "GIT binary patch" {
                section.is_binary = true;
                if section.binary_notice.is_none() {
                    section.binary_notice = Some("GIT binary patch".to_string());
                }
                break;
            }
            continue;
        }

        // Hunk 体内遇到下一个 `@@ -... @@` 时切入新 Hunk
        if line_bytes.starts_with(b"@@ -") {
            let line_str = String::from_utf8_lossy(line_bytes);
            if let Some((os, oc, ns, nc)) = parse_hunk_header(&line_str) {
                if let Some(finished) = current_hunk.take() {
                    section.hunks.push(finished);
                }
                let hunk_index = u32::try_from(section.hunks.len()).unwrap_or(u32::MAX);
                rem_old = oc;
                rem_new = nc;
                old_line_no = os;
                new_line_no = ns;
                current_hunk = Some(ParsedDiffHunk {
                    hunk_id: format!("hunk-{hunk_index}"),
                    hunk_index,
                    lines: Vec::new(),
                });
                continue;
            }
        }

        if section.is_binary {
            continue;
        }

        let Some(hunk) = current_hunk.as_mut() else {
            continue;
        };

        if let Some((&prefix, rest)) = line_bytes.split_first() {
            match prefix {
                b' ' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Context,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: Some(old_line_no),
                        new_line_number: Some(new_line_no),
                        content: String::from_utf8_lossy(rest).into_owned(),
                    });
                    old_line_no = old_line_no.saturating_add(1);
                    new_line_no = new_line_no.saturating_add(1);
                    rem_old = rem_old.saturating_sub(1);
                    rem_new = rem_new.saturating_sub(1);
                }
                b'+' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Addition,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: None,
                        new_line_number: Some(new_line_no),
                        content: String::from_utf8_lossy(rest).into_owned(),
                    });
                    new_line_no = new_line_no.saturating_add(1);
                    rem_new = rem_new.saturating_sub(1);
                }
                b'-' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::Deletion,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: Some(old_line_no),
                        new_line_number: None,
                        content: String::from_utf8_lossy(rest).into_owned(),
                    });
                    old_line_no = old_line_no.saturating_add(1);
                    rem_old = rem_old.saturating_sub(1);
                }
                b'\\' => {
                    hunk.lines.push(DiffLine {
                        kind: DiffLineKind::NoNewline,
                        hunk_id: hunk.hunk_id.clone(),
                        old_line_number: None,
                        new_line_number: None,
                        content: String::from_utf8_lossy(line_bytes).into_owned(),
                    });
                }
                _ => {
                    if rem_old == 0 && rem_new == 0 {
                        in_hunk = false;
                    }
                }
            }
        } else if rem_old > 0 && rem_new > 0 {
            // 兼容空上下文行缺失前导空格的非标准输出
            hunk.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                hunk_id: hunk.hunk_id.clone(),
                old_line_number: Some(old_line_no),
                new_line_number: Some(new_line_no),
                content: String::new(),
            });
            old_line_no = old_line_no.saturating_add(1);
            new_line_no = new_line_no.saturating_add(1);
            rem_old = rem_old.saturating_sub(1);
            rem_new = rem_new.saturating_sub(1);
        }
    }

    if let Some(finished) = current_hunk {
        section.hunks.push(finished);
    }

    section
}

/// 判断 `diff --git a/... b/...` 头行目标侧是否命中目标相对路径
fn diff_git_header_targets_path(header_line: &str, target_path: &str) -> bool {
    let suffix = format!(" b/{target_path}");
    if header_line.ends_with(&suffix) {
        return true;
    }
    if let Some(last_quote_start) = header_line.rfind(" \"") {
        let candidate = unquote_git_diff_path(&header_line[last_quote_start + 1..]);
        if candidate.strip_prefix("b/") == Some(target_path) {
            return true;
        }
    }
    false
}

/// 解析标准 Unified Diff Hunk 头 `@@ -old_start[,old_count] +new_start[,new_count] @@`
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let end_idx = rest.find(" @@")?;
    let range_part = &rest[..end_idx];
    let (old_part, new_with_plus) = range_part.split_once(' ')?;
    let new_part = new_with_plus.strip_prefix('+')?;
    let (old_start, old_count) = parse_hunk_range(old_part)?;
    let (new_start, new_count) = parse_hunk_range(new_part)?;
    Some((old_start, old_count, new_start, new_count))
}

fn parse_hunk_range(part: &str) -> Option<(u32, u32)> {
    if let Some((start_str, count_str)) = part.split_once(',') {
        Some((
            start_str.parse::<u32>().ok()?,
            count_str.parse::<u32>().ok()?,
        ))
    } else {
        Some((part.parse::<u32>().ok()?, 1))
    }
}

/// 解析 `--- ` / `+++ ` 路径（`/dev/null` 返回 `None`，其余剥离 `a/` / `b/` 前缀并反解 C 转义）
fn parse_minus_plus_path(raw: &str, expected_prefix: &str) -> Option<String> {
    if raw == "/dev/null" {
        return None;
    }
    let unquoted = unquote_git_diff_path(raw);
    if unquoted == "/dev/null" {
        return None;
    }
    Some(
        unquoted
            .strip_prefix(expected_prefix)
            .unwrap_or(&unquoted)
            .to_string(),
    )
}

/// 反解 Git 在路径含引号、反斜杠或控制字符时输出的 C 风格双引号路径
fn unquote_git_diff_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return raw.to_string();
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0usize;
    while i < inner.len() {
        if inner[i] == b'\\' && i + 1 < inner.len() {
            i += 1;
            match inner[i] {
                b'\\' => {
                    out.push(b'\\');
                    i += 1;
                }
                b'"' => {
                    out.push(b'"');
                    i += 1;
                }
                b'n' => {
                    out.push(b'\n');
                    i += 1;
                }
                b'r' => {
                    out.push(b'\r');
                    i += 1;
                }
                b't' => {
                    out.push(b'\t');
                    i += 1;
                }
                b'a' => {
                    out.push(0x07);
                    i += 1;
                }
                b'b' => {
                    out.push(0x08);
                    i += 1;
                }
                b'f' => {
                    out.push(0x0c);
                    i += 1;
                }
                b'v' => {
                    out.push(0x0b);
                    i += 1;
                }
                b'0'..=b'3'
                    if i + 2 < inner.len()
                        && (b'0'..=b'7').contains(&inner[i + 1])
                        && (b'0'..=b'7').contains(&inner[i + 2]) =>
                {
                    let val = ((inner[i] - b'0') << 6)
                        | ((inner[i + 1] - b'0') << 3)
                        | (inner[i + 2] - b'0');
                    out.push(val);
                    i += 3;
                }
                other => {
                    out.push(other);
                    i += 1;
                }
            }
        } else {
            out.push(inner[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 在不超过 `max_bytes` 的前提下寻找最大合法 UTF-8 字符边界字节偏移
fn floor_utf8_char_boundary(text: &str, max_bytes: usize) -> usize {
    if max_bytes >= text.len() {
        return text.len();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// P1-07：将单个 Hunk 的逻辑行展开为每条字节数严格 `<= DIFF_CHUNK_MAX_BYTES` 的 UTF-8 字符边界安全片段序列；
/// 超过 128 KiB 的单行拆分为多条共享同一 `(kind, hunk_id, old_line_number, new_line_number)` 的连续行内续片
fn expand_hunk_lines_utf8_safe(lines: &[DiffLine]) -> Vec<DiffLine> {
    let mut expanded = Vec::with_capacity(lines.len());
    for line in lines {
        if line.content.len() <= DIFF_CHUNK_MAX_BYTES {
            expanded.push(line.clone());
            continue;
        }

        let mut remaining = line.content.as_str();
        while !remaining.is_empty() {
            let split_at = floor_utf8_char_boundary(remaining, DIFF_CHUNK_MAX_BYTES);
            let take = if split_at == 0 {
                remaining
                    .chars()
                    .next()
                    .map_or(remaining.len(), char::len_utf8)
            } else {
                split_at
            };
            let (head, tail) = remaining.split_at(take);
            expanded.push(DiffLine {
                kind: line.kind,
                hunk_id: line.hunk_id.clone(),
                old_line_number: line.old_line_number,
                new_line_number: line.new_line_number,
                content: head.to_string(),
            });
            remaining = tail;
        }
    }
    expanded
}

/// 将单个 Hunk 按分片硬上限（`evaluate_chunk_limits`：500 行 / 128 KiB）切分为连续无重无漏的 `BuiltHunkChunks`
/// （严格遵守 128 KiB 硬上限，不豁免任何超长单行）
fn slice_hunk_into_chunks(
    hunk_index: u32,
    hunk_id: &str,
    logical_lines: &[DiffLine],
) -> BuiltHunkChunks {
    let bounded_lines = expand_hunk_lines_utf8_safe(logical_lines);
    if bounded_lines.is_empty() {
        return BuiltHunkChunks {
            slices: vec![DiffChunkSlice {
                hunk_id: hunk_id.to_string(),
                hunk_index,
                chunk_index: 0,
                total_chunks: 1,
                offset_lines: 0,
                offset_bytes: 0,
                line_count: 0,
                byte_size: 0,
            }],
            chunk_lines: vec![Vec::new()],
        };
    }

    let mut chunk_lines: Vec<Vec<DiffLine>> = Vec::new();
    let mut ranges: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut cursor = 0usize;
    let mut offset_bytes = 0usize;

    while cursor < bounded_lines.len() {
        let range_start = cursor;
        let mut count_lines = 0usize;
        let mut count_bytes = 0usize;

        while cursor < bounded_lines.len() {
            let line_bytes = bounded_lines[cursor].content.len();
            let candidate_lines = count_lines + 1;
            let candidate_bytes = count_bytes.saturating_add(line_bytes);

            // 每条展开片段已保证 <= DIFF_CHUNK_MAX_BYTES，严格执行分片硬上限，不再豁免单行越界
            if evaluate_chunk_limits(candidate_lines, candidate_bytes) {
                break;
            }

            count_lines = candidate_lines;
            count_bytes = candidate_bytes;
            cursor += 1;
        }

        debug_assert!(cursor > range_start);
        debug_assert!(!evaluate_chunk_limits(count_lines, count_bytes));

        chunk_lines.push(bounded_lines[range_start..cursor].to_vec());
        ranges.push((range_start, count_lines, offset_bytes, count_bytes));
        offset_bytes = offset_bytes.saturating_add(count_bytes);
    }

    let total_chunks = u32::try_from(ranges.len()).unwrap_or(u32::MAX);
    let slices = ranges
        .into_iter()
        .enumerate()
        .map(
            |(idx, (offset_lines, line_count, chunk_offset_bytes, byte_size))| DiffChunkSlice {
                hunk_id: hunk_id.to_string(),
                hunk_index,
                chunk_index: u32::try_from(idx).unwrap_or(u32::MAX),
                total_chunks,
                offset_lines,
                offset_bytes: chunk_offset_bytes,
                line_count,
                byte_size,
            },
        )
        .collect();

    BuiltHunkChunks {
        slices,
        chunk_lines,
    }
}

/// 来源指纹输入载荷（区分已跟踪原始 diff 字节与未跟踪文件直接内容哈希）
enum DiffFingerprintPayload {
    RawDiffBytes(Vec<u8>),
    UntrackedContentHash {
        mode: u32,
        byte_len: u64,
        sha256_hex: String,
    },
}

/// 来源指纹元数据视图
struct DiffFingerprintMeta<'a> {
    kind: DiffKind,
    old_mode: Option<&'a str>,
    new_mode: Option<&'a str>,
    old_path: Option<&'a str>,
    new_path: Option<&'a str>,
}

/// 计算单文件 Diff 的确定性来源指纹（绑定基准、忽略空白、路径、版本、元数据与原始内容）
fn compute_diff_source_fingerprint(
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    canonical_repo_path: &str,
    meta: &DiffFingerprintMeta<'_>,
    payload: &DiffFingerprintPayload,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"turret-file-diff-v2\0");

    let basis_tag: &[u8] = match request.basis {
        DiffBasis::Staged => b"staged",
        DiffBasis::Unstaged => b"unstaged",
        DiffBasis::Commit => b"commit",
    };
    hasher.update(basis_tag);
    hasher.update(b"\0");
    hasher.update(if request.ignore_whitespace {
        b"1\0"
    } else {
        b"0\0"
    });
    hasher.update(&(canonical_repo_path.len() as u64).to_be_bytes());
    hasher.update(canonical_repo_path.as_bytes());
    hasher.update(b"\0");
    hasher.update(&snapshot.state_version.to_be_bytes());
    hasher.update(&snapshot.index_version.to_be_bytes());

    let kind_tag: &[u8] = match meta.kind {
        DiffKind::Text => b"text",
        DiffKind::Image => b"image",
        DiffKind::ModeOnly => b"mode",
        DiffKind::RenameOnly => b"rename",
        DiffKind::Binary => b"binary",
    };
    hasher.update(kind_tag);
    hasher.update(b"\0");

    for opt in [meta.old_mode, meta.new_mode, meta.old_path, meta.new_path] {
        match opt {
            Some(val) => {
                hasher.update(b"1");
                hasher.update(&(val.len() as u64).to_be_bytes());
                hasher.update(val.as_bytes());
            }
            None => hasher.update(b"0"),
        }
        hasher.update(b"\0");
    }

    match payload {
        DiffFingerprintPayload::RawDiffBytes(raw_bytes) => {
            hasher.update(b"raw\0");
            hasher.update(&(raw_bytes.len() as u64).to_be_bytes());
            hasher.update(raw_bytes);
        }
        DiffFingerprintPayload::UntrackedContentHash {
            mode,
            byte_len,
            sha256_hex,
        } => {
            hasher.update(b"untracked\0");
            hasher.update(&mode.to_be_bytes());
            hasher.update(&byte_len.to_be_bytes());
            hasher.update(&(sha256_hex.len() as u64).to_be_bytes());
            hasher.update(sha256_hex.as_bytes());
        }
    }

    format!("sha256:{}", hasher.finalize_hex())
}

/// 组装二进制文件摘要文案（P2-01：明确区分已知真实字节数与未知大小，绝不误用补丁头长度）
fn format_binary_summary_text(
    display_path: &str,
    known_binary_bytes: Option<usize>,
    binary_notice: Option<&str>,
) -> String {
    let size_label = match known_binary_bytes {
        Some(bytes) => format!("{bytes} bytes"),
        None => "unknown size".to_string(),
    };
    match binary_notice {
        Some(notice) => format!("Binary file '{display_path}' ({size_label}): {notice}"),
        None => format!(
            "Binary file '{display_path}' ({size_label}); binary content is omitted from text diff"
        ),
    }
}

/// 将已解析的 `ParsedUnifiedDiff` 构建为可缓存、可按片切片的 `CachedFileDiff`
#[allow(clippy::too_many_arguments)]
fn build_cached_from_parsed(
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    canonical_repo_path: String,
    display_path: String,
    source_anchor: LiveDiffSourceAnchor,
    parsed: ParsedUnifiedDiff,
    known_binary_bytes: Option<usize>,
    fp_payload: DiffFingerprintPayload,
) -> CachedFileDiff {
    let fp_meta = DiffFingerprintMeta {
        kind: parsed.kind,
        old_mode: parsed.old_mode.as_deref(),
        new_mode: parsed.new_mode.as_deref(),
        old_path: parsed.old_path.as_deref(),
        new_path: parsed.new_path.as_deref(),
    };
    let source_fingerprint = compute_diff_source_fingerprint(
        snapshot,
        request,
        &canonical_repo_path,
        &fp_meta,
        &fp_payload,
    );

    if parsed.kind == DiffKind::Binary {
        let summary_text = format_binary_summary_text(
            &display_path,
            known_binary_bytes,
            parsed.binary_notice.as_deref(),
        );
        let approx_memory_bytes = summary_text.len().saturating_add(512);
        return CachedFileDiff {
            canonical_repo_path,
            display_path,
            source_anchor,
            source_fingerprint,
            kind: DiffKind::Binary,
            total_lines: 0,
            total_bytes: known_binary_bytes.unwrap_or(0),
            max_line_chars: 0,
            summary_only: true,
            truncated_reasons: Vec::new(),
            old_mode: parsed.old_mode,
            new_mode: parsed.new_mode,
            old_path: parsed.old_path,
            new_path: parsed.new_path,
            hunk_count: 0,
            approx_memory_bytes,
            payload: CachedFileDiffPayload::Binary { summary_text },
        };
    }

    let mut total_lines = 0usize;
    let mut total_bytes = 0usize;
    let mut max_line_chars = 0usize;
    for hunk in &parsed.hunks {
        for line in &hunk.lines {
            total_lines = total_lines.saturating_add(1);
            total_bytes = total_bytes.saturating_add(line.content.len());
            max_line_chars = max_line_chars.max(count_line_chars(&line.content));
        }
    }

    let limit_eval = evaluate_diff_limits(total_lines, total_bytes, max_line_chars);

    let mut hunks: Vec<BuiltHunkChunks> = Vec::with_capacity(parsed.hunks.len());
    let mut all_chunks: Vec<DiffChunkSlice> = Vec::new();
    let mut emitted_line_entries = 0usize;
    for hunk in &parsed.hunks {
        let built = slice_hunk_into_chunks(hunk.hunk_index, &hunk.hunk_id, &hunk.lines);
        for slice in &built.slices {
            emitted_line_entries = emitted_line_entries.saturating_add(slice.line_count);
            all_chunks.push(slice.clone());
        }
        hunks.push(built);
    }

    let hunk_count = u32::try_from(hunks.len()).unwrap_or(u32::MAX);
    let approx_memory_bytes = total_bytes
        .saturating_add(emitted_line_entries.saturating_mul(64))
        .saturating_add(all_chunks.len().saturating_mul(96))
        .saturating_add(512);

    CachedFileDiff {
        canonical_repo_path,
        display_path,
        source_anchor,
        source_fingerprint,
        kind: parsed.kind,
        total_lines,
        total_bytes,
        max_line_chars,
        summary_only: limit_eval.summary_only,
        truncated_reasons: limit_eval.reasons,
        old_mode: parsed.old_mode,
        new_mode: parsed.new_mode,
        old_path: parsed.old_path,
        new_path: parsed.new_path,
        hunk_count,
        approx_memory_bytes,
        payload: CachedFileDiffPayload::InMemoryText { hunks, all_chunks },
    }
}

/// 将未跟踪文件的直接只读结构化结果构造成 `CachedFileDiff`（P1-10 + P1-08）
fn build_cached_from_untracked(
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    canonical_repo_path: String,
    display_path: String,
    target_git_path: &str,
    source_anchor: LiveDiffSourceAnchor,
    untracked: UntrackedDirectOutcome,
) -> CachedFileDiff {
    match untracked {
        UntrackedDirectOutcome::Missing => {
            let empty_parsed = ParsedUnifiedDiff {
                kind: DiffKind::Text,
                old_mode: None,
                new_mode: None,
                old_path: None,
                new_path: None,
                hunks: Vec::new(),
                binary_notice: None,
            };
            build_cached_from_parsed(
                snapshot,
                request,
                canonical_repo_path,
                display_path,
                source_anchor,
                empty_parsed,
                None,
                DiffFingerprintPayload::RawDiffBytes(Vec::new()),
            )
        }
        UntrackedDirectOutcome::Binary {
            mode,
            byte_len,
            content_hash,
        } => {
            let binary_parsed = ParsedUnifiedDiff {
                kind: DiffKind::Binary,
                old_mode: None,
                new_mode: Some(format!("{mode:06o}")),
                old_path: None,
                new_path: Some(target_git_path.to_string()),
                hunks: Vec::new(),
                binary_notice: Some(format!(
                    "Binary files /dev/null and b/{target_git_path} differ"
                )),
            };
            build_cached_from_parsed(
                snapshot,
                request,
                canonical_repo_path,
                display_path,
                source_anchor,
                binary_parsed,
                Some(byte_len),
                DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len: byte_len as u64,
                    sha256_hex: content_hash,
                },
            )
        }
        UntrackedDirectOutcome::Text {
            mode,
            bytes,
            content_hash,
        } => {
            let byte_len = bytes.len() as u64;
            let parsed = build_untracked_text_parsed_diff(target_git_path, mode, &bytes);
            build_cached_from_parsed(
                snapshot,
                request,
                canonical_repo_path,
                display_path,
                source_anchor,
                parsed,
                None,
                DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                },
            )
        }
        UntrackedDirectOutcome::OversizedText {
            mode,
            canonical_file,
            byte_len,
            content_hash,
            total_lines,
            total_bytes,
            max_line_chars,
            spans,
        } => {
            let new_mode = Some(format!("{mode:06o}"));
            let new_path = Some(target_git_path.to_string());
            let fp_meta = DiffFingerprintMeta {
                kind: DiffKind::Text,
                old_mode: None,
                new_mode: new_mode.as_deref(),
                old_path: None,
                new_path: new_path.as_deref(),
            };
            let source_fingerprint = compute_diff_source_fingerprint(
                snapshot,
                request,
                &canonical_repo_path,
                &fp_meta,
                &DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                },
            );
            let limit_eval = evaluate_diff_limits(total_lines, total_bytes, max_line_chars);
            let all_chunks: Vec<DiffChunkSlice> = spans.iter().map(|s| s.slice.clone()).collect();
            let hunk_count = u32::from(!spans.is_empty());
            let approx_memory_bytes = spans.len().saturating_mul(192).saturating_add(512);
            let truncated_reasons = if limit_eval.reasons.is_empty() {
                vec![DiffTruncatedReason::MaxBytes]
            } else {
                limit_eval.reasons
            };
            CachedFileDiff {
                canonical_repo_path,
                display_path,
                source_anchor,
                source_fingerprint,
                kind: DiffKind::Text,
                total_lines,
                total_bytes,
                max_line_chars,
                summary_only: true,
                truncated_reasons,
                old_mode: None,
                new_mode,
                old_path: None,
                new_path,
                hunk_count,
                approx_memory_bytes,
                payload: CachedFileDiffPayload::OversizedUntracked {
                    canonical_file,
                    spans,
                    all_chunks,
                },
            }
        }
        UntrackedDirectOutcome::GiantTextSummary {
            mode,
            byte_len,
            content_hash,
        } => {
            let new_mode = Some(format!("{mode:06o}"));
            let new_path = Some(target_git_path.to_string());
            let fp_meta = DiffFingerprintMeta {
                kind: DiffKind::Text,
                old_mode: None,
                new_mode: new_mode.as_deref(),
                old_path: None,
                new_path: new_path.as_deref(),
            };
            let source_fingerprint = compute_diff_source_fingerprint(
                snapshot,
                request,
                &canonical_repo_path,
                &fp_meta,
                &DiffFingerprintPayload::UntrackedContentHash {
                    mode,
                    byte_len,
                    sha256_hex: content_hash,
                },
            );
            let summary_text = format!(
                "Untracked text file '{display_path}' ({byte_len} bytes) exceeds on-demand chunk indexing limit ({MAX_OVERSIZED_UNTRACKED_INDEX_BYTES} bytes); full content is omitted"
            );
            let approx_memory_bytes = summary_text.len().saturating_add(512);
            CachedFileDiff {
                canonical_repo_path,
                display_path,
                source_anchor,
                source_fingerprint,
                kind: DiffKind::Text,
                total_lines: 0,
                total_bytes: usize::try_from(byte_len).unwrap_or(usize::MAX),
                max_line_chars: 0,
                summary_only: true,
                truncated_reasons: vec![DiffTruncatedReason::MaxBytes],
                old_mode: None,
                new_mode,
                old_path: None,
                new_path,
                hunk_count: 0,
                approx_memory_bytes,
                payload: CachedFileDiffPayload::GiantTextSummary { summary_text },
            }
        }
    }
}

/// 基于已构建的 `CachedFileDiff` 组装最终 `DiffResponse`（P1-06：摘要返回全文件目录，单片响应仅返回目标 Hunk 目录）
async fn build_response_from_cached(
    cached: &CachedFileDiff,
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    handle: &RepoHandle,
) -> Result<DiffResponse, AppError> {
    match &cached.payload {
        CachedFileDiffPayload::Binary { summary_text } => {
            if request.hunk_index.is_some() {
                return Err(AppError::invalid_input(format!(
                    "Binary diff for '{}' has no hunks to slice",
                    request.repo_path
                )));
            }
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Binary,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: 0,
                total_bytes: cached.total_bytes,
                max_line_chars: 0,
                summary_only: true,
                truncated_reasons: Vec::new(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: Vec::new(),
                content_text: Some(summary_text.clone()),
                image_diff: None,
            })
        }
        CachedFileDiffPayload::GiantTextSummary { summary_text } => {
            if let Some(hi) = request.hunk_index {
                return Err(AppError::invalid_input(format!(
                    "Requested hunk_index {hi} is out of bounds (hunk_count=0)"
                )));
            }
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Text,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: 0,
                total_bytes: cached.total_bytes,
                max_line_chars: 0,
                summary_only: true,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: 0,
                chunk_index: 0,
                total_chunks: 0,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: Vec::new(),
                content_text: Some(summary_text.clone()),
                image_diff: None,
            })
        }
        CachedFileDiffPayload::InMemoryText { hunks, all_chunks } => {
            if let Some(hi) = request.hunk_index {
                let hi_usize = hi as usize;
                let Some(built_hunk) = hunks.get(hi_usize) else {
                    return Err(AppError::invalid_input(format!(
                        "Requested hunk_index {hi} is out of bounds (hunk_count={})",
                        cached.hunk_count
                    )));
                };
                let ci = request.chunk_index.unwrap_or(0);
                let ci_usize = ci as usize;
                let Some(target_slice) = built_hunk.slices.get(ci_usize) else {
                    return Err(AppError::invalid_input(format!(
                        "Requested chunk_index {ci} is out of bounds for hunk {hi} (total_chunks={})",
                        built_hunk.slices.len()
                    )));
                };
                let slice_lines = built_hunk.chunk_lines[ci_usize].clone();
                // P1-06：单片响应的 `chunks` 目录仅包含目标 Hunk `hi` 的目录项，严格对齐 `repoStore.applyDiffResponse`
                return Ok(DiffResponse {
                    repo_id: snapshot.repo_id.clone(),
                    repo_path: cached.canonical_repo_path.clone(),
                    display_path: cached.display_path.clone(),
                    basis: request.basis,
                    kind: cached.kind,
                    state_version: snapshot.state_version,
                    index_version: snapshot.index_version,
                    request_id: request.request_id.clone(),
                    ignore_whitespace: request.ignore_whitespace,
                    source_fingerprint: cached.source_fingerprint.clone(),
                    total_lines: cached.total_lines,
                    total_bytes: cached.total_bytes,
                    max_line_chars: cached.max_line_chars,
                    summary_only: false,
                    truncated_reasons: cached.truncated_reasons.clone(),
                    old_mode: cached.old_mode.clone(),
                    new_mode: cached.new_mode.clone(),
                    old_path: cached.old_path.clone(),
                    new_path: cached.new_path.clone(),
                    hunk_count: cached.hunk_count,
                    chunk_index: target_slice.chunk_index,
                    total_chunks: target_slice.total_chunks,
                    offset_lines: target_slice.offset_lines,
                    offset_bytes: target_slice.offset_bytes,
                    lines: slice_lines,
                    chunks: built_hunk.slices.clone(),
                    content_text: None,
                    image_diff: None,
                });
            }

            let all_chunks_count = u32::try_from(all_chunks.len()).unwrap_or(u32::MAX);
            if cached.summary_only {
                return Ok(DiffResponse {
                    repo_id: snapshot.repo_id.clone(),
                    repo_path: cached.canonical_repo_path.clone(),
                    display_path: cached.display_path.clone(),
                    basis: request.basis,
                    kind: cached.kind,
                    state_version: snapshot.state_version,
                    index_version: snapshot.index_version,
                    request_id: request.request_id.clone(),
                    ignore_whitespace: request.ignore_whitespace,
                    source_fingerprint: cached.source_fingerprint.clone(),
                    total_lines: cached.total_lines,
                    total_bytes: cached.total_bytes,
                    max_line_chars: cached.max_line_chars,
                    summary_only: true,
                    truncated_reasons: cached.truncated_reasons.clone(),
                    old_mode: cached.old_mode.clone(),
                    new_mode: cached.new_mode.clone(),
                    old_path: cached.old_path.clone(),
                    new_path: cached.new_path.clone(),
                    hunk_count: cached.hunk_count,
                    chunk_index: 0,
                    total_chunks: all_chunks_count,
                    offset_lines: 0,
                    offset_bytes: 0,
                    lines: Vec::new(),
                    chunks: all_chunks.clone(),
                    content_text: None,
                    image_diff: None,
                });
            }

            let mut all_lines = Vec::with_capacity(cached.total_lines);
            for built_hunk in hunks {
                for chunk in &built_hunk.chunk_lines {
                    all_lines.extend(chunk.iter().cloned());
                }
            }

            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: cached.kind,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: cached.total_lines,
                total_bytes: cached.total_bytes,
                max_line_chars: cached.max_line_chars,
                summary_only: false,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: cached.hunk_count,
                chunk_index: 0,
                total_chunks: all_chunks_count,
                offset_lines: 0,
                offset_bytes: 0,
                lines: all_lines,
                chunks: all_chunks.clone(),
                content_text: None,
                image_diff: None,
            })
        }
        CachedFileDiffPayload::OversizedUntracked {
            canonical_file,
            spans,
            all_chunks,
        } => {
            if let Some(hi) = request.hunk_index {
                if hi >= cached.hunk_count {
                    return Err(AppError::invalid_input(format!(
                        "Requested hunk_index {hi} is out of bounds (hunk_count={})",
                        cached.hunk_count
                    )));
                }
                let ci = request.chunk_index.unwrap_or(0);
                let ci_usize = ci as usize;
                let Some(span) = spans.get(ci_usize).cloned() else {
                    return Err(AppError::invalid_input(format!(
                        "Requested chunk_index {ci} is out of bounds for hunk {hi} (total_chunks={})",
                        spans.len()
                    )));
                };
                let file_owned = canonical_file.clone();
                let span_for_read = span.clone();
                let slice_lines = tokio::task::spawn_blocking(move || {
                    read_oversized_untracked_chunk_span(&file_owned, &span_for_read)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining oversized untracked chunk read: {err}"
                    ))
                })?
                .map_err(|err| {
                    let (latest_state, latest_index) = handle.current_versions();
                    err.with_latest_versions(Some(latest_state), Some(latest_index))
                })?;

                return Ok(DiffResponse {
                    repo_id: snapshot.repo_id.clone(),
                    repo_path: cached.canonical_repo_path.clone(),
                    display_path: cached.display_path.clone(),
                    basis: request.basis,
                    kind: DiffKind::Text,
                    state_version: snapshot.state_version,
                    index_version: snapshot.index_version,
                    request_id: request.request_id.clone(),
                    ignore_whitespace: request.ignore_whitespace,
                    source_fingerprint: cached.source_fingerprint.clone(),
                    total_lines: cached.total_lines,
                    total_bytes: cached.total_bytes,
                    max_line_chars: cached.max_line_chars,
                    summary_only: false,
                    truncated_reasons: cached.truncated_reasons.clone(),
                    old_mode: cached.old_mode.clone(),
                    new_mode: cached.new_mode.clone(),
                    old_path: cached.old_path.clone(),
                    new_path: cached.new_path.clone(),
                    hunk_count: cached.hunk_count,
                    chunk_index: span.slice.chunk_index,
                    total_chunks: span.slice.total_chunks,
                    offset_lines: span.slice.offset_lines,
                    offset_bytes: span.slice.offset_bytes,
                    lines: slice_lines,
                    chunks: all_chunks.clone(),
                    content_text: None,
                    image_diff: None,
                });
            }

            let all_chunks_count = u32::try_from(all_chunks.len()).unwrap_or(u32::MAX);
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Text,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: cached.total_lines,
                total_bytes: cached.total_bytes,
                max_line_chars: cached.max_line_chars,
                summary_only: true,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: cached.hunk_count,
                chunk_index: 0,
                total_chunks: all_chunks_count,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: all_chunks.clone(),
                content_text: None,
                image_diff: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use crate::ipc::AppErrorCode;
    use crate::platform::PlatformTarget;

    use super::*;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio current_thread runtime")
            .block_on(fut)
    }

    fn isolated_global_config_path() -> &'static str {
        match platform::current_platform() {
            PlatformTarget::Windows => "NUL",
            PlatformTarget::MacOs | PlatformTarget::Linux => "/dev/null",
        }
    }

    fn run_git_fixture(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new(platform::default_git_program(platform::current_platform()));
        cmd.args(args).current_dir(dir);
        platform::strip_inherited_git_env(&mut cmd);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", isolated_global_config_path())
            .env("GIT_AUTHOR_NAME", "Turret Test")
            .env("GIT_AUTHOR_EMAIL", "test@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Turret Test")
            .env("GIT_COMMITTER_EMAIL", "test@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        cmd.output().expect("execute fixture git command")
    }

    fn assert_git_ok(dir: &Path, args: &[&str]) -> String {
        let out = run_git_fixture(dir, args);
        assert!(
            out.status.success(),
            "git {args:?} failed (code={:?}): stdout={} stderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_fixture_repo(prefix: &str) -> ExclusiveTempDir {
        let dir = ExclusiveTempDir::new_or_panic(prefix);
        assert_git_ok(dir.path(), &["init"]);
        assert_git_ok(
            dir.path(),
            &["config", "--local", "user.name", "Turret Test"],
        );
        assert_git_ok(
            dir.path(),
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(dir.path(), &["config", "--local", "core.autocrlf", "false"]);
        dir
    }

    fn write_file_rel(root: &Path, rel: &str, bytes: &[u8]) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&full, bytes).expect("write fixture file");
    }

    #[test]
    fn sha256_matches_nist_standard_vectors() {
        let mut h_empty = Sha256::new();
        h_empty.update(b"");
        assert_eq!(
            h_empty.finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut h_abc = Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            h_abc.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // 56 字节输入（恰好跨越单块 55 字节填充阈值，触发双块填充路径）
        let mut h_56 = Sha256::new();
        h_56.update(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq");
        assert_eq!(
            h_56.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        // 验证分片流式更新与单次整块更新结果完全一致
        let payload: Vec<u8> = (0..10_000).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        let mut h_whole = Sha256::new();
        h_whole.update(&payload);
        let mut h_chunked = Sha256::new();
        for chunk in payload.chunks(17) {
            h_chunked.update(chunk);
        }
        assert_eq!(h_whole.finalize_hex(), h_chunked.finalize_hex());
    }

    #[test]
    fn repo_path_encoding_is_collision_free_and_lossless_for_gitraw_literals_and_non_utf8() {
        // 普通 UTF-8 原样保持
        assert_eq!(encode_repo_path_bytes(b"src/main.rs"), "src/main.rs");
        assert_eq!(
            decode_repo_path_bytes("src/main.rs").expect("decode normal utf8"),
            b"src/main.rs"
        );

        // 字面文件名 `gitraw:ff` 与原始非 UTF-8 字节 `[0xff]` 永不碰撞且双向无损
        let lit_encoded = encode_repo_path_bytes(b"gitraw:ff");
        let raw_encoded = encode_repo_path_bytes(&[0xff]);
        assert_eq!(lit_encoded, "gitraw:lit:gitraw:ff");
        assert_eq!(raw_encoded, "gitraw:ff");
        assert_ne!(lit_encoded, raw_encoded);
        assert_eq!(
            decode_repo_path_bytes(&lit_encoded).expect("decode gitraw literal"),
            b"gitraw:ff"
        );
        assert_eq!(
            decode_repo_path_bytes(&raw_encoded).expect("decode raw 0xff"),
            vec![0xff]
        );

        // 嵌套 `gitraw:lit:` 字面前缀同样完全可逆不碰撞
        let nested_lit = encode_repo_path_bytes(b"gitraw:lit:x");
        assert_eq!(nested_lit, "gitraw:lit:gitraw:lit:x");
        assert_eq!(
            decode_repo_path_bytes(&nested_lit).expect("decode nested gitraw:lit:"),
            b"gitraw:lit:x"
        );

        // 非法 hex 或空转义返回 InvalidInput
        assert_eq!(
            decode_repo_path_bytes("gitraw:")
                .expect_err("empty hex")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            decode_repo_path_bytes("gitraw:lit:")
                .expect_err("empty lit")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            decode_repo_path_bytes("gitraw:zz")
                .expect_err("invalid hex")
                .code,
            AppErrorCode::InvalidInput
        );

        // 校验 display_path 保留字面文件名而不暴露内部转义前缀
        let (rp, dp) = format_repo_and_display_path(b"gitraw:ff");
        assert_eq!(rp, "gitraw:lit:gitraw:ff");
        assert_eq!(dp, "gitraw:ff");
    }

    #[test]
    fn porcelain_z_parser_covers_all_statuses_renames_copies_conflicts_and_raw_bytes() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"A  added.txt\0");
        stream.extend_from_slice(b"MM partial.rs\0");
        stream.extend_from_slice(b" D deleted_wt.txt\0");
        stream.extend_from_slice(b"TM symlink_like.txt\0");
        stream.extend_from_slice(b"?? new_untracked.md\0");
        stream.extend_from_slice(b"RM src/new_name.rs\0src/old_name.rs\0");
        stream.extend_from_slice(b"C  docs/copy.md\0docs/origin.md\0");
        stream.extend_from_slice(b"UU conflict_uu.txt\0");
        stream.extend_from_slice(b"AA conflict_aa.txt\0");
        stream.extend_from_slice(b"DD conflict_dd.txt\0");
        stream.extend_from_slice(b"AU conflict_au.txt\0");
        stream.extend_from_slice(b"UD conflict_ud.txt\0");
        stream.extend_from_slice(b"UA conflict_ua.txt\0");
        stream.extend_from_slice(b"DU conflict_du.txt\0");
        stream.extend_from_slice(b"R  dir/new_\xff\xfe.bin\0dir/old_\x80\x81.bin\0");
        stream.extend_from_slice(b"!! ignored.log\0");

        let parsed = parse_porcelain_v1_z_entries(&stream).expect("parse porcelain-z");
        assert!(parsed.has_staged_changes);
        assert!(parsed.has_unstaged_changes);
        assert_eq!(parsed.files.len(), 15);
        assert_eq!(parsed.conflicted_paths.len(), 7);

        assert_eq!(parsed.files[0].repo_path, "added.txt");
        assert_eq!(parsed.files[0].index_status, FileChangeStatus::Added);
        assert_eq!(
            parsed.files[0].worktree_status,
            FileChangeStatus::Unmodified
        );
        assert!(!is_partially_staged(&parsed.files[0]));

        assert_eq!(parsed.files[1].repo_path, "partial.rs");
        assert_eq!(parsed.files[1].index_status, FileChangeStatus::Modified);
        assert_eq!(parsed.files[1].worktree_status, FileChangeStatus::Modified);
        assert!(is_partially_staged(&parsed.files[1]));

        assert_eq!(parsed.files[2].index_status, FileChangeStatus::Unmodified);
        assert_eq!(parsed.files[2].worktree_status, FileChangeStatus::Deleted);
        assert!(!is_partially_staged(&parsed.files[2]));

        assert_eq!(parsed.files[3].index_status, FileChangeStatus::TypeChanged);
        assert_eq!(parsed.files[3].worktree_status, FileChangeStatus::Modified);
        assert!(is_partially_staged(&parsed.files[3]));

        assert_eq!(parsed.files[4].index_status, FileChangeStatus::Untracked);
        assert_eq!(parsed.files[4].worktree_status, FileChangeStatus::Untracked);
        assert!(!is_partially_staged(&parsed.files[4]));

        assert_eq!(parsed.files[5].repo_path, "src/new_name.rs");
        assert_eq!(
            parsed.files[5].display_path,
            platform::format_display_path("src/new_name.rs", platform::current_platform())
        );
        assert_eq!(parsed.files[5].old_path.as_deref(), Some("src/old_name.rs"));
        assert_eq!(parsed.files[5].index_status, FileChangeStatus::Renamed);
        assert_eq!(parsed.files[5].worktree_status, FileChangeStatus::Modified);
        assert!(is_partially_staged(&parsed.files[5]));

        assert_eq!(parsed.files[6].repo_path, "docs/copy.md");
        assert_eq!(parsed.files[6].old_path.as_deref(), Some("docs/origin.md"));
        assert_eq!(parsed.files[6].index_status, FileChangeStatus::Copied);
        assert_eq!(
            parsed.files[6].worktree_status,
            FileChangeStatus::Unmodified
        );
        assert!(!is_partially_staged(&parsed.files[6]));

        for conflict_entry in &parsed.files[7..14] {
            assert!(conflict_entry.is_conflicted);
            assert_eq!(conflict_entry.index_status, FileChangeStatus::Conflicted);
            assert_eq!(conflict_entry.worktree_status, FileChangeStatus::Conflicted);
            assert!(!is_partially_staged(conflict_entry));
        }

        let raw_entry = &parsed.files[14];
        assert!(raw_entry.repo_path.starts_with(RAW_PATH_HEX_PREFIX));
        assert_eq!(
            decode_repo_path_bytes(&raw_entry.repo_path).expect("decode raw path"),
            b"dir/new_\xff\xfe.bin"
        );
        let raw_old = raw_entry
            .old_path
            .as_deref()
            .expect("raw rename must carry old_path");
        assert_eq!(
            decode_repo_path_bytes(raw_old).expect("decode raw old path"),
            b"dir/old_\x80\x81.bin"
        );
        assert!(!raw_entry.display_path.is_empty());

        let truncated = b"R  only_new.rs\0";
        assert!(parse_porcelain_v1_z_entries(truncated).is_err());
    }

    #[test]
    fn rm_cached_keeping_worktree_file_merges_deleted_and_untracked_into_single_partial_entry() {
        // 1. 解析器直接验证两种出现顺序（D 在前或 ?? 在前）均合并为单条半选记录
        let parsed_d_first =
            parse_porcelain_v1_z_entries(b"D  kept.txt\0?? kept.txt\0").expect("merge D then ??");
        assert_eq!(parsed_d_first.files.len(), 1);
        assert_eq!(parsed_d_first.files[0].repo_path, "kept.txt");
        assert_eq!(
            parsed_d_first.files[0].index_status,
            FileChangeStatus::Deleted
        );
        assert_eq!(
            parsed_d_first.files[0].worktree_status,
            FileChangeStatus::Untracked
        );
        assert!(is_partially_staged(&parsed_d_first.files[0]));
        assert!(parsed_d_first.has_staged_changes);
        assert!(parsed_d_first.has_unstaged_changes);

        let parsed_q_first =
            parse_porcelain_v1_z_entries(b"?? kept.txt\0D  kept.txt\0").expect("merge ?? then D");
        assert_eq!(parsed_q_first.files.len(), 1);
        assert_eq!(
            parsed_q_first.files[0].index_status,
            FileChangeStatus::Deleted
        );
        assert_eq!(
            parsed_q_first.files[0].worktree_status,
            FileChangeStatus::Untracked
        );
        assert!(is_partially_staged(&parsed_q_first.files[0]));

        // 2. 真实 Git 仓库 `git rm --cached` 保留工作区文件端到端验证
        let repo = init_fixture_repo("turret-reader-rm-cached");
        let root = repo.path();
        write_file_rel(root, "kept.txt", b"still in worktree\n");
        assert_git_ok(root, &["add", "kept.txt"]);
        assert_git_ok(root, &["commit", "-m", "initial"]);
        assert_git_ok(root, &["rm", "--cached", "kept.txt"]);

        let env_state = EnvFixState::new();
        let scan = block_on(scan_repo_snapshot(
            "repo-rm-cached",
            root,
            1,
            1,
            &env_state,
            None,
        ))
        .expect("scan after git rm --cached");

        assert_eq!(scan.snapshot.files.len(), 1);
        let entry = &scan.snapshot.files[0];
        assert_eq!(entry.repo_path, "kept.txt");
        assert_eq!(entry.index_status, FileChangeStatus::Deleted);
        assert_eq!(entry.worktree_status, FileChangeStatus::Untracked);
        assert!(is_partially_staged(entry));
        assert!(scan.snapshot.allowed_actions.has_staged_changes);
        assert!(scan.snapshot.allowed_actions.can_commit);
        assert!(scan.snapshot.allowed_actions.can_stage);
        assert!(scan.snapshot.allowed_actions.can_unstage);
    }

    #[test]
    fn literal_pathspecs_prevent_glob_expansion_and_escape_paths_are_rejected() {
        let repo = init_fixture_repo("turret-reader-literal-pathspec");
        let root = repo.path();
        write_file_rel(root, "alpha.rs", b"fn a() {}\n");
        write_file_rel(root, "beta.rs", b"fn b() {}\n");
        assert_git_ok(root, &["add", "."]);
        assert_git_ok(root, &["commit", "-m", "init rs files"]);

        write_file_rel(root, "alpha.rs", b"fn a() { let _ = 1; }\n");
        write_file_rel(root, "beta.rs", b"fn b() { let _ = 2; }\n");

        let env_state = EnvFixState::new();

        // `*.rs` 作为字面量路径，绝不能通配展开匹配 alpha.rs / beta.rs
        let glob_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("*.rs"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("literal *.rs query must not expand glob");
        assert!(
            glob_diff.raw_bytes.is_empty(),
            "*.rs must not match alpha.rs/beta.rs, got: {}",
            String::from_utf8_lossy(&glob_diff.raw_bytes)
        );

        // 越界路径、绝对路径、盘符前缀、空路径、含 NUL 字节路径一律拒绝返回 InvalidInput
        for bad_path in [
            "",
            "../secret",
            "..\\secret",
            "sub/../../secret",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "a//b.rs",
            "./alpha.rs",
            "gitraw:610062",
        ] {
            let err = block_on(read_raw_diff(
                root,
                RawDiffBasis::Unstaged,
                Some(bad_path),
                HeadKind::Normal,
                &env_state,
                None,
            ))
            .expect_err(&format!("bad path '{bad_path}' must be rejected"));
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
    }

    #[test]
    fn untracked_file_raw_diff_handles_text_empty_and_binary_files() {
        let repo = init_fixture_repo("turret-reader-untracked-diff");
        let root = repo.path();
        write_file_rel(root, "base.txt", b"base\n");
        assert_git_ok(root, &["add", "base.txt"]);
        assert_git_ok(root, &["commit", "-m", "base"]);

        write_file_rel(root, "new_text.txt", b"hello untracked\nsecond line");
        write_file_rel(root, "new_empty.txt", b"");
        write_file_rel(
            root,
            "new_bin.dat",
            &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02],
        );

        let env_state = EnvFixState::new();

        // 1. 非空文本未跟踪文件：输出完整新增 unified diff（含无末尾换行标记）
        let text_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("new_text.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("untracked text diff");
        let text_str = String::from_utf8_lossy(&text_diff.raw_bytes);
        assert!(text_str.contains("diff --git a/new_text.txt b/new_text.txt"));
        assert!(text_str.contains("new file mode "));
        assert!(text_str.contains("--- /dev/null\n+++ b/new_text.txt\n"));
        assert!(text_str.contains("+hello untracked\n+second line"));
        assert!(text_str.contains("\\ No newline at end of file"));

        // 2. 空未跟踪文件：输出合法 new file mode header，不再返回 0 字节
        let empty_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("new_empty.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("untracked empty diff");
        assert!(!empty_diff.raw_bytes.is_empty());
        let empty_str = String::from_utf8_lossy(&empty_diff.raw_bytes);
        assert!(empty_str.contains("diff --git a/new_empty.txt b/new_empty.txt"));
        assert!(empty_str.contains("new file mode "));

        // 3. 二进制未跟踪文件：输出 `Binary files /dev/null and b/<path> differ`
        let bin_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("new_bin.dat"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("untracked binary diff");
        let bin_str = String::from_utf8_lossy(&bin_diff.raw_bytes);
        assert!(bin_str.contains("new file mode "));
        assert!(bin_str.contains("Binary files /dev/null and b/new_bin.dat differ"));
    }

    #[test]
    fn fixed_index_snapshot_serves_original_snapshot_diff_or_stale_state_after_external_index_mutation(
    ) {
        let repo = init_fixture_repo("turret-reader-fixed-snapshot-isolation");
        let root = repo.path();
        write_file_rel(root, "a.txt", b"base\n");
        assert_git_ok(root, &["add", "a.txt"]);
        assert_git_ok(root, &["commit", "-m", "base commit"]);

        // 暂存 v1 并在工作区再改一版
        write_file_rel(root, "a.txt", b"base\nstaged_v1\n");
        assert_git_ok(root, &["add", "a.txt"]);
        write_file_rel(root, "a.txt", b"base\nstaged_v1\nworktree_v1\n");

        let env_state = EnvFixState::new();
        let scan1 = block_on(scan_repo_snapshot(
            "repo-fixed-1",
            root,
            1,
            1,
            &env_state,
            None,
        ))
        .expect("initial scan");
        let fixed_v1 = scan1.fixed_index_snapshot.clone();
        assert!(fixed_v1.snapshot_id.starts_with("snap-"));
        assert!(fixed_v1
            .entries
            .iter()
            .any(|e| e.repo_path == "a.txt" && e.stage == 0 && e.mode == 0o100644));
        assert!(!scan1.worktree_fingerprint.is_empty());

        // 同状态连续编辑内容 -> worktree_fingerprint 必然变化（P1-06 支撑）
        write_file_rel(root, "a.txt", b"base\nstaged_v1\nworktree_v2\n");
        let scan_wt2 = block_on(scan_repo_snapshot(
            "repo-fixed-1",
            root,
            2,
            1,
            &env_state,
            None,
        ))
        .expect("second scan after same-status edit");
        assert_ne!(
            scan_wt2.worktree_fingerprint, scan1.worktree_fingerprint,
            "worktree_fingerprint must change when modified file content changes"
        );

        // 外部悄悄改写 Index：覆盖 a.txt 为 v2 且新增暂存 b.txt
        write_file_rel(root, "a.txt", b"base\nstaged_v2_external\n");
        write_file_rel(root, "b.txt", b"external_added\n");
        assert_git_ok(root, &["add", "a.txt", "b.txt"]);

        // 1. 持旧固定快照读单路径 Staged Diff：仍精确返回原快照 v1 差异，绝不混入 staged_v2_external
        let fixed_staged_a = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_v1,
            RawDiffBasis::Staged,
            Some("a.txt"),
            &env_state,
            None,
        ))
        .expect("fixed snapshot staged diff for a.txt");
        let staged_a_text = String::from_utf8_lossy(&fixed_staged_a.raw_bytes);
        assert!(staged_a_text.contains("+staged_v1"), "got: {staged_a_text}");
        assert!(
            !staged_a_text.contains("staged_v2_external"),
            "must not leak mutated index: {staged_a_text}"
        );

        // 2. 持旧固定快照读原未暂存的 b.txt Staged Diff：返回空，绝不返回外部新暂存内容
        let fixed_staged_b = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_v1,
            RawDiffBasis::Staged,
            Some("b.txt"),
            &env_state,
            None,
        ))
        .expect("fixed snapshot staged diff for b.txt");
        assert!(fixed_staged_b.raw_bytes.is_empty());

        // 3. 持旧固定快照读全仓 Staged Diff：仅包含原快照 a.txt(+staged_v1)，不含 b.txt 与 staged_v2_external
        let fixed_staged_all = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_v1,
            RawDiffBasis::Staged,
            None,
            &env_state,
            None,
        ))
        .expect("fixed snapshot whole-repo staged diff");
        let staged_all_text = String::from_utf8_lossy(&fixed_staged_all.raw_bytes);
        assert!(staged_all_text.contains("+staged_v1"));
        assert!(!staged_all_text.contains("staged_v2_external"));
        assert!(!staged_all_text.contains("external_added"));

        // 4. 持旧固定快照读单路径 Unstaged Diff：对比旧固定 blob(staged_v1) 与当前工作区(staged_v2_external)
        let fixed_unstaged_a = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_v1,
            RawDiffBasis::Unstaged,
            Some("a.txt"),
            &env_state,
            None,
        ))
        .expect("fixed snapshot single-path unstaged diff");
        let unstaged_a_text = String::from_utf8_lossy(&fixed_unstaged_a.raw_bytes);
        assert!(
            unstaged_a_text.contains("-staged_v1"),
            "got: {unstaged_a_text}"
        );
        assert!(
            unstaged_a_text.contains("+staged_v2_external"),
            "got: {unstaged_a_text}"
        );

        // 5. 持旧固定快照读全仓 Unstaged Diff：外部已改写 Index，必须明确返回 StaleState
        let whole_unstaged_err = block_on(read_raw_diff_for_fixed_snapshot(
            &fixed_v1,
            RawDiffBasis::Unstaged,
            None,
            &env_state,
            None,
        ))
        .expect_err("whole-repo unstaged diff on mutated index must return StaleState");
        assert_eq!(whole_unstaged_err.code, AppErrorCode::StaleState);

        // 6. 对象被清理（模拟缺失 blob OID）：必须明确返回 StaleState
        let mut missing_obj_snapshot = fixed_v1;
        let entry_a = missing_obj_snapshot
            .entries
            .iter_mut()
            .find(|e| e.repo_path == "a.txt")
            .expect("fixed snapshot must contain a.txt entry");
        entry_a.blob_oid = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string();
        let missing_err = block_on(read_raw_diff_for_fixed_snapshot(
            &missing_obj_snapshot,
            RawDiffBasis::Staged,
            Some("a.txt"),
            &env_state,
            None,
        ))
        .expect_err("missing fixed snapshot blob object must return StaleState");
        assert_eq!(missing_err.code, AppErrorCode::StaleState);
    }

    #[test]
    fn safe_gitattributes_probe_enforces_size_limit_and_cancellation() {
        let repo = init_fixture_repo("turret-reader-safe-attrs");
        let root = repo.path();
        let canon_root = fs::canonicalize(root).expect("canonicalize root");

        // 写入超过 256 KiB 的超大 .gitattributes：安全读取应跳过而不无界读取
        let mut huge = vec![b'#'; (MAX_GITATTRIBUTES_FILE_BYTES as usize) + 1024];
        huge.extend_from_slice(b"\n*.huge filter=hugefilter\n");
        write_file_rel(root, ".gitattributes", &huge);

        // 在子目录写入合规大小的 .gitattributes：正常解析
        write_file_rel(root, "sub/.gitattributes", b"*.ok filter=okfilter\n");

        let filters = collect_attributes_filters_from_files_safe(
            &canon_root,
            &canon_root.join(".git"),
            &canon_root.join(".git"),
            None,
            None,
        )
        .expect("safe attributes scan succeeds");
        assert!(filters.contains(&"okfilter".to_string()));
        assert!(!filters.contains(&"hugefilter".to_string()));

        // 已触发取消令牌时立即返回 Cancelled
        let token = CancellationToken::new();
        token.cancel();
        let err = collect_attributes_filters_from_files_safe(
            &canon_root,
            &canon_root.join(".git"),
            &canon_root.join(".git"),
            None,
            Some(&token),
        )
        .expect_err("cancelled attributes scan must return Cancelled");
        assert_eq!(err.code, AppErrorCode::Cancelled);
    }

    #[test]
    fn staged_diff_lfs_detection_is_not_polluted_by_worktree_tampering() {
        let repo = init_fixture_repo("turret-reader-staged-lfs-isolation");
        let root = repo.path();
        write_file_rel(root, "doc.txt", b"initial plain text\n");
        assert_git_ok(root, &["add", "doc.txt"]);
        assert_git_ok(root, &["commit", "-m", "init"]);

        // 暂存普通文本修改
        write_file_rel(root, "doc.txt", b"initial plain text\nstaged plain text\n");
        assert_git_ok(root, &["add", "doc.txt"]);

        // 仅在工作区将 doc.txt 篡改为 LFS 指针文本，并在工作区写入未暂存的 .gitattributes
        let fake_lfs_pointer = concat!(
            "version https://git-lfs.github.com/spec/v1\n",
            "oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n",
            "size 12345\n",
        );
        write_file_rel(root, "doc.txt", fake_lfs_pointer.as_bytes());
        write_file_rel(root, ".gitattributes", b"doc.txt filter=lfs diff=lfs\n");

        let env_state = EnvFixState::new();
        let staged = block_on(read_raw_diff(
            root,
            RawDiffBasis::Staged,
            Some("doc.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("staged diff must succeed");
        assert!(
            !staged.fallback.detected_lfs_pointer,
            "Staged diff must NOT be polluted by worktree LFS pointer"
        );
        assert!(
            staged.fallback.detected_attributes_filters.is_empty(),
            "Staged diff must NOT read unstaged worktree .gitattributes"
        );

        let unstaged = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("doc.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("unstaged diff must succeed");
        assert!(
            unstaged.fallback.detected_lfs_pointer,
            "Unstaged diff should detect worktree LFS pointer"
        );
    }

    #[test]
    fn color_ui_always_does_not_inject_ansi_escapes_into_raw_diff() {
        let repo = init_fixture_repo("turret-reader-no-color");
        let root = repo.path();
        write_file_rel(root, "sample.txt", b"line 1\n");
        assert_git_ok(root, &["add", "sample.txt"]);
        assert_git_ok(root, &["commit", "-m", "init"]);

        assert_git_ok(root, &["config", "--local", "color.ui", "always"]);
        assert_git_ok(root, &["config", "--local", "color.diff", "always"]);

        write_file_rel(root, "sample.txt", b"line 1\nline 2 staged\n");
        assert_git_ok(root, &["add", "sample.txt"]);
        write_file_rel(root, "sample.txt", b"line 1\nline 2 staged\nline 3 wt\n");

        let env_state = EnvFixState::new();
        let staged = block_on(read_raw_diff(
            root,
            RawDiffBasis::Staged,
            Some("sample.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("staged diff with color.ui=always");
        assert!(
            !staged.raw_bytes.contains(&0x1b),
            "Staged raw diff must not contain ANSI escape codes"
        );
        assert!(String::from_utf8_lossy(&staged.raw_bytes).contains("+line 2 staged"));

        let unstaged = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("sample.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("unstaged diff with color.ui=always");
        assert!(
            !unstaged.raw_bytes.contains(&0x1b),
            "Unstaged raw diff must not contain ANSI escape codes"
        );
        assert!(String::from_utf8_lossy(&unstaged.raw_bytes).contains("+line 3 wt"));
    }

    #[test]
    fn broken_required_filter_degrades_scan_and_diff_without_breaking_healthy_filters() {
        let repo = init_fixture_repo("turret-reader-targeted-filter-recovery");
        let root = repo.path();
        let env_state = EnvFixState::new();

        write_file_rel(
            root,
            ".gitattributes",
            b"*.good filter=goodfilter\n*.broken filter=brokenfilter\n",
        );
        // 先配置正常工作的 goodfilter（把小写转大写后存入对象库）
        assert_git_ok(
            root,
            &["config", "--local", "filter.goodfilter.clean", "tr a-z A-Z"],
        );
        assert_git_ok(
            root,
            &["config", "--local", "filter.goodfilter.smudge", "cat"],
        );
        assert_git_ok(
            root,
            &["config", "--local", "filter.goodfilter.required", "true"],
        );

        write_file_rel(root, "clean.good", b"hello healthy filter\n");
        write_file_rel(root, "target.broken", b"broken v1\n");

        assert_git_ok(
            root,
            &[
                "-c",
                "filter.brokenfilter.clean=cat",
                "-c",
                "filter.brokenfilter.smudge=cat",
                "-c",
                "filter.brokenfilter.process=",
                "-c",
                "filter.brokenfilter.required=false",
                "add",
                ".",
            ],
        );
        assert_git_ok(
            root,
            &["commit", "-m", "baseline with good and broken filters"],
        );

        // 注入必需但故障的 brokenfilter，保持 goodfilter 正常工作
        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.brokenfilter.clean",
                "nonexistent-turret-broken-clean-99999",
            ],
        );
        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.brokenfilter.smudge",
                "nonexistent-turret-broken-smudge-99999",
            ],
        );
        assert_git_ok(
            root,
            &["config", "--local", "filter.brokenfilter.required", "true"],
        );

        // 重写 clean.good 相同内容使 stat 过期，强迫 git status/diff 必须重新执行 goodfilter.clean
        std::thread::sleep(Duration::from_millis(20));
        write_file_rel(root, "clean.good", b"hello healthy filter\n");
        write_file_rel(root, "target.broken", b"broken v2\n");

        // 1. scan_repo_snapshot 在故障必需 filter 仓下精准降级成功，且 goodfilter 不被误改
        let scan = block_on(scan_repo_snapshot(
            "repo-filter-degraded",
            root,
            1,
            1,
            &env_state,
            None,
        ))
        .expect("scan_repo_snapshot must succeed with targeted filter degradation");
        assert!(scan.status_filter_degraded);
        assert!(scan.status_degraded_reason.is_some());
        assert!(
            scan.snapshot
                .files
                .iter()
                .any(|e| e.repo_path == "target.broken"
                    && e.worktree_status == FileChangeStatus::Modified),
            "target.broken must be reported as modified"
        );
        assert!(
            !scan
                .snapshot
                .files
                .iter()
                .any(|e| e.repo_path == "clean.good"),
            "clean.good must remain clean because healthy goodfilter was NOT overridden"
        );

        // 2. 全仓 Unstaged Diff 仅覆盖 brokenfilter，goodfilter 仍正常工作不产生虚假差异
        let diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            None,
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("whole-repo diff must succeed with targeted filter override");
        assert!(diff.fallback.used_filter_fallback);
        let diff_text = String::from_utf8_lossy(&diff.raw_bytes);
        assert!(diff_text.contains("+broken v2"));
        assert!(
            !diff_text.contains("clean.good") && !diff_text.contains("HELLO HEALTHY FILTER"),
            "healthy goodfilter must NOT be overridden into cat: {diff_text}"
        );
    }

    #[test]
    fn scan_repo_snapshot_covers_real_two_column_statuses_renames_copies_typechange_and_conflicts()
    {
        let repo = init_fixture_repo("turret-reader-statuses");
        let root = repo.path();
        assert_git_ok(root, &["config", "--local", "diff.renames", "copies"]);
        assert_git_ok(root, &["config", "--local", "status.renames", "copies"]);

        let copy_payload = concat!(
            "unique copy payload line 01\n",
            "unique copy payload line 02\n",
            "unique copy payload line 03\n",
            "unique copy payload line 04\n",
            "unique copy payload line 05\n",
            "unique copy payload line 06\n",
            "unique copy payload line 07\n",
            "unique copy payload line 08\n",
            "unique copy payload line 09\n",
            "unique copy payload line 10\n",
        );

        write_file_rel(root, "keep_partial.txt", b"line1\nline2\n");
        write_file_rel(root, "to_rename.txt", b"unique rename payload 1234567890\n");
        write_file_rel(root, "copy_source.txt", copy_payload.as_bytes());
        write_file_rel(root, "type_target.txt", b"plain regular file content\n");
        write_file_rel(root, "to_delete.txt", b"will delete\n");
        assert_git_ok(root, &["add", "."]);
        assert_git_ok(root, &["commit", "-m", "initial commit"]);

        write_file_rel(root, "keep_partial.txt", b"line1\nstaged\n");
        assert_git_ok(root, &["add", "keep_partial.txt"]);
        write_file_rel(root, "keep_partial.txt", b"line1\nstaged\nunstaged\n");

        assert_git_ok(root, &["mv", "to_rename.txt", "renamed_dest.txt"]);

        write_file_rel(root, "copied_dest.txt", copy_payload.as_bytes());
        write_file_rel(
            root,
            "copy_source.txt",
            format!("{copy_payload}source edited\n").as_bytes(),
        );
        assert_git_ok(root, &["add", "copied_dest.txt", "copy_source.txt"]);

        let blob_oid = assert_git_ok(root, &["rev-parse", "HEAD:type_target.txt"])
            .trim()
            .to_string();
        assert_git_ok(
            root,
            &[
                "update-index",
                "--cacheinfo",
                &format!("120000,{blob_oid},type_target.txt"),
            ],
        );

        fs::remove_file(root.join("to_delete.txt")).expect("remove worktree file");

        write_file_rel(root, "newly_staged.txt", b"staged new\n");
        assert_git_ok(root, &["add", "newly_staged.txt"]);
        write_file_rel(root, "nested/untracked.txt", b"untracked\n");

        let env_state = EnvFixState::new();
        let scan = block_on(scan_repo_snapshot(
            "repo-status-1",
            root,
            7,
            3,
            &env_state,
            None,
        ))
        .expect("scan_repo_snapshot should succeed");

        assert_eq!(scan.snapshot.repo_id, "repo-status-1");
        assert_eq!(scan.snapshot.state_version, 7);
        assert_eq!(scan.snapshot.index_version, 3);
        assert_eq!(scan.snapshot.head_kind, HeadKind::Normal);
        assert!(scan.snapshot.head_oid.is_some());
        assert_eq!(scan.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(scan.snapshot.conflict_count, 0);
        assert!(!scan.status_filter_degraded);
        assert_eq!(scan.status_degraded_reason, None);
        assert!(scan.snapshot.allowed_actions.has_staged_changes);
        assert!(scan.snapshot.allowed_actions.can_commit);
        assert!(scan.snapshot.allowed_actions.can_stage);
        assert!(scan.snapshot.allowed_actions.can_unstage);
        assert_eq!(scan.fixed_index_snapshot.index_version, 3);
        assert_eq!(
            scan.fixed_index_snapshot.index_fingerprint,
            scan.index_fingerprint
        );
        assert_eq!(scan.fixed_index_snapshot.files, scan.snapshot.files);
        assert!(!scan.fixed_index_snapshot.entries.is_empty());

        let find = |path: &str| {
            scan.snapshot
                .files
                .iter()
                .find(|e| e.repo_path == path)
                .unwrap_or_else(|| panic!("expected entry '{path}' in {:?}", scan.snapshot.files))
        };

        let partial = find("keep_partial.txt");
        assert_eq!(partial.index_status, FileChangeStatus::Modified);
        assert_eq!(partial.worktree_status, FileChangeStatus::Modified);
        assert!(is_partially_staged(partial));

        let renamed = find("renamed_dest.txt");
        assert_eq!(renamed.index_status, FileChangeStatus::Renamed);
        assert_eq!(renamed.old_path.as_deref(), Some("to_rename.txt"));

        let copied = find("copied_dest.txt");
        assert_eq!(copied.index_status, FileChangeStatus::Copied);
        assert_eq!(copied.old_path.as_deref(), Some("copy_source.txt"));

        let typed = find("type_target.txt");
        assert_eq!(typed.index_status, FileChangeStatus::TypeChanged);

        let deleted = find("to_delete.txt");
        assert_eq!(deleted.index_status, FileChangeStatus::Unmodified);
        assert_eq!(deleted.worktree_status, FileChangeStatus::Deleted);

        let added = find("newly_staged.txt");
        assert_eq!(added.index_status, FileChangeStatus::Added);
        assert_eq!(added.worktree_status, FileChangeStatus::Unmodified);

        let untracked = find("nested/untracked.txt");
        assert_eq!(untracked.index_status, FileChangeStatus::Untracked);
        assert_eq!(untracked.worktree_status, FileChangeStatus::Untracked);
        assert_eq!(
            untracked.display_path,
            platform::format_display_path("nested/untracked.txt", platform::current_platform())
        );

        let conflict_repo = init_fixture_repo("turret-reader-conflicts");
        let croot = conflict_repo.path();
        write_file_rel(croot, "shared.txt", b"base\n");
        assert_git_ok(croot, &["add", "shared.txt"]);
        assert_git_ok(croot, &["commit", "-m", "base"]);
        let main_branch = assert_git_ok(croot, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim()
            .to_string();

        assert_git_ok(croot, &["checkout", "-b", "feature"]);
        write_file_rel(croot, "shared.txt", b"feature change\n");
        write_file_rel(croot, "both_added.txt", b"added in feature\n");
        assert_git_ok(croot, &["add", "."]);
        assert_git_ok(croot, &["commit", "-m", "feature commit"]);

        assert_git_ok(croot, &["checkout", &main_branch]);
        write_file_rel(croot, "shared.txt", b"main change\n");
        write_file_rel(croot, "both_added.txt", b"added in main\n");
        assert_git_ok(croot, &["add", "."]);
        assert_git_ok(croot, &["commit", "-m", "main commit"]);

        let merge_out = run_git_fixture(croot, &["merge", "feature"]);
        assert!(!merge_out.status.success(), "merge must produce conflicts");

        let cscan = block_on(scan_repo_snapshot(
            "repo-conflict-1",
            croot,
            2,
            2,
            &env_state,
            None,
        ))
        .expect("scan conflicted repo");
        assert_eq!(cscan.snapshot.operation_kind, RepoOperationKind::Merging);
        assert_eq!(cscan.snapshot.conflict_count, 2);
        assert_eq!(
            cscan.snapshot.conflicted_paths,
            vec!["both_added.txt".to_string(), "shared.txt".to_string()]
        );
        assert!(!cscan.snapshot.allowed_actions.can_commit);
        assert!(cscan.snapshot.allowed_actions.can_abort_operation);
        assert!(!cscan.snapshot.allowed_actions.can_continue_operation);
        for entry in &cscan.snapshot.files {
            assert!(entry.is_conflicted);
            assert_eq!(entry.index_status, FileChangeStatus::Conflicted);
            assert_eq!(entry.worktree_status, FileChangeStatus::Conflicted);
            assert!(!is_partially_staged(entry));
        }
    }

    #[test]
    fn tracked_ignored_file_modifications_are_reported_while_ignored_dirs_produce_no_noise() {
        let repo = init_fixture_repo("turret-reader-gitignore");
        let root = repo.path();

        write_file_rel(root, ".gitignore", b"node_modules/\ntarget/\n*.secret\n");
        write_file_rel(root, "config.secret", b"initial tracked secret\n");
        assert_git_ok(root, &["add", ".gitignore"]);
        assert_git_ok(root, &["add", "-f", "config.secret"]);
        assert_git_ok(root, &["commit", "-m", "track ignored file"]);

        for i in 0..25 {
            write_file_rel(
                root,
                &format!("node_modules/pkg-{i}/index.js"),
                b"module.exports = {};\n",
            );
            write_file_rel(
                root,
                &format!("target/debug/artifact-{i}.o"),
                b"binary-noise",
            );
        }
        write_file_rel(root, "untracked.secret", b"ignored untracked\n");

        write_file_rel(root, "config.secret", b"modified tracked secret\n");

        let env_state = EnvFixState::new();
        let scan = block_on(scan_repo_snapshot(
            "repo-ignore-1",
            root,
            1,
            1,
            &env_state,
            None,
        ))
        .expect("scan repo with ignored files");

        assert_eq!(scan.snapshot.files.len(), 1);
        assert_eq!(scan.snapshot.files[0].repo_path, "config.secret");
        assert_eq!(
            scan.snapshot.files[0].index_status,
            FileChangeStatus::Unmodified
        );
        assert_eq!(
            scan.snapshot.files[0].worktree_status,
            FileChangeStatus::Modified
        );
    }

    #[test]
    fn repeated_readonly_scans_and_diffs_never_mutate_git_index_bytes_or_mtime() {
        let repo = init_fixture_repo("turret-reader-immutable-index");
        let root = repo.path();

        write_file_rel(root, "tracked.txt", b"hello world\n");
        assert_git_ok(root, &["add", "tracked.txt"]);
        assert_git_ok(root, &["commit", "-m", "initial"]);

        // 延迟后覆写相同内容触发 stat 缓存过期（验证 -c diff.autoRefreshIndex=false 与 --no-optional-locks 彻底防刷新）
        std::thread::sleep(Duration::from_millis(25));
        write_file_rel(root, "tracked.txt", b"hello world\n");
        write_file_rel(root, "untracked.txt", b"extra\n");

        let index_path = root.join(".git").join("index");
        let before_bytes = fs::read(&index_path).expect("read index before");
        let before_mtime = fs::metadata(&index_path)
            .expect("stat index before")
            .modified()
            .expect("index mtime before");
        let before_fp = compute_index_fingerprint(&root.join(".git")).expect("fp before");
        assert!(before_fp.exists);
        assert_eq!(before_fp.byte_len, before_bytes.len() as u64);

        let env_state = EnvFixState::new();
        for round in 1..=5_u64 {
            let scan = block_on(scan_repo_snapshot(
                "repo-ro-1",
                root,
                round,
                1,
                &env_state,
                None,
            ))
            .expect("readonly scan succeeds");
            assert_eq!(scan.index_fingerprint, before_fp);

            let _staged = block_on(read_raw_diff(
                root,
                RawDiffBasis::Staged,
                None,
                HeadKind::Normal,
                &env_state,
                None,
            ))
            .expect("readonly staged diff succeeds");

            let _unstaged_all = block_on(read_raw_diff(
                root,
                RawDiffBasis::Unstaged,
                None,
                HeadKind::Normal,
                &env_state,
                None,
            ))
            .expect("readonly unstaged diff succeeds");

            let _unstaged_tracked = block_on(read_raw_diff(
                root,
                RawDiffBasis::Unstaged,
                Some("tracked.txt"),
                HeadKind::Normal,
                &env_state,
                None,
            ))
            .expect("readonly single-path unstaged diff succeeds");
        }

        let after_bytes = fs::read(&index_path).expect("read index after");
        let after_mtime = fs::metadata(&index_path)
            .expect("stat index after")
            .modified()
            .expect("index mtime after");
        let after_fp = compute_index_fingerprint(&root.join(".git")).expect("fp after");

        assert_eq!(
            after_bytes, before_bytes,
            ".git/index bytes must not change"
        );
        assert_eq!(
            after_mtime, before_mtime,
            ".git/index mtime must not change"
        );
        assert_eq!(
            after_fp, before_fp,
            "IndexFingerprint must remain identical"
        );
    }

    #[test]
    fn fixed_index_snapshot_and_index_fingerprint_detect_absent_and_mutations() {
        let repo = init_fixture_repo("turret-reader-fingerprint");
        let root = repo.path();
        let git_dir = root.join(".git");

        let absent_fp = compute_index_fingerprint(&git_dir).expect("compute absent fingerprint");
        assert!(!absent_fp.exists);
        assert_eq!(absent_fp.byte_len, 0);
        assert_eq!(absent_fp.modified_nanos, None);
        assert_eq!(absent_fp.content_hash, "absent");

        let env_state = EnvFixState::new();
        let scan_unborn_empty = block_on(scan_repo_snapshot(
            "repo-fp-1",
            root,
            1,
            1,
            &env_state,
            None,
        ))
        .expect("scan empty unborn repo");
        assert_eq!(scan_unborn_empty.snapshot.head_kind, HeadKind::Unborn);
        assert_eq!(scan_unborn_empty.index_fingerprint, absent_fp);
        assert_eq!(
            scan_unborn_empty.fixed_index_snapshot.head_kind,
            HeadKind::Unborn
        );
        assert_eq!(scan_unborn_empty.fixed_index_snapshot.head_oid, None);
        assert_eq!(
            scan_unborn_empty.fixed_index_snapshot.index_fingerprint,
            absent_fp
        );
        assert!(scan_unborn_empty.fixed_index_snapshot.entries.is_empty());

        write_file_rel(root, "a.txt", b"alpha\n");
        assert_git_ok(root, &["add", "a.txt"]);
        let scan_staged_1 = block_on(scan_repo_snapshot(
            "repo-fp-1",
            root,
            2,
            2,
            &env_state,
            None,
        ))
        .expect("scan after first stage");
        assert!(scan_staged_1.index_fingerprint.exists);
        assert!(scan_staged_1.index_fingerprint.byte_len > 0);
        assert_eq!(scan_staged_1.index_fingerprint.content_hash.len(), 64);
        assert_ne!(scan_staged_1.index_fingerprint, absent_fp);
        assert_eq!(scan_staged_1.fixed_index_snapshot.index_version, 2);
        assert_eq!(scan_staged_1.fixed_index_snapshot.files.len(), 1);
        assert_eq!(scan_staged_1.fixed_index_snapshot.entries.len(), 1);

        // `content_equals` 仅比较存在性、长度与内容哈希，忽略 mtime 差异
        let mut same_content_diff_mtime = scan_staged_1.index_fingerprint.clone();
        same_content_diff_mtime.modified_nanos = Some(123_456_789);
        assert!(scan_staged_1
            .index_fingerprint
            .content_equals(&same_content_diff_mtime));

        write_file_rel(root, "b.txt", b"beta\n");
        assert_git_ok(root, &["add", "b.txt"]);
        let scan_staged_2 = block_on(scan_repo_snapshot(
            "repo-fp-1",
            root,
            3,
            3,
            &env_state,
            None,
        ))
        .expect("scan after second stage");
        assert_ne!(
            scan_staged_2.index_fingerprint.content_hash,
            scan_staged_1.index_fingerprint.content_hash
        );
        assert!(!scan_staged_2
            .index_fingerprint
            .content_equals(&scan_staged_1.index_fingerprint));
        assert_ne!(
            scan_staged_2.fixed_index_snapshot.snapshot_id,
            scan_staged_1.fixed_index_snapshot.snapshot_id
        );
        assert_eq!(scan_staged_2.fixed_index_snapshot.files.len(), 2);
        assert_eq!(scan_staged_2.fixed_index_snapshot.entries.len(), 2);
    }

    #[test]
    fn read_raw_diff_supports_unborn_staged_normal_staged_and_unstaged_and_cancellation() {
        let repo = init_fixture_repo("turret-reader-raw-diff");
        let root = repo.path();
        let env_state = EnvFixState::new();

        let empty_unborn_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Staged,
            None,
            HeadKind::Unborn,
            &env_state,
            None,
        ))
        .expect("empty unborn staged diff must succeed");
        assert!(empty_unborn_diff.raw_bytes.is_empty());

        write_file_rel(root, "first.txt", b"first commit line\n");
        assert_git_ok(root, &["add", "first.txt"]);

        let unborn_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Staged,
            Some("first.txt"),
            HeadKind::Unborn,
            &env_state,
            None,
        ))
        .expect("unborn staged diff must succeed");
        assert_eq!(unborn_diff.basis, RawDiffBasis::Staged);
        assert_eq!(unborn_diff.repo_path.as_deref(), Some("first.txt"));
        assert!(!unborn_diff.fallback.used_filter_fallback);
        assert!(!unborn_diff.fallback.detected_lfs_pointer);
        let unborn_text = String::from_utf8_lossy(&unborn_diff.raw_bytes);
        assert!(unborn_text.contains("+first commit line"));

        assert_git_ok(root, &["commit", "-m", "initial"]);
        write_file_rel(root, "first.txt", b"first commit line\nstaged line\n");
        assert_git_ok(root, &["add", "first.txt"]);
        write_file_rel(
            root,
            "first.txt",
            b"first commit line\nstaged line\nunstaged line\n",
        );

        let staged_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Staged,
            Some("first.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("normal staged diff");
        let staged_text = String::from_utf8_lossy(&staged_diff.raw_bytes);
        assert!(staged_text.contains("+staged line"));
        assert!(!staged_text.contains("+unstaged line"));

        let unstaged_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("first.txt"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("normal unstaged diff");
        let unstaged_text = String::from_utf8_lossy(&unstaged_diff.raw_bytes);
        assert!(unstaged_text.contains("+unstaged line"));
        assert!(!unstaged_text.contains("+staged line"));

        let token = CancellationToken::new();
        token.cancel();
        let cancel_err = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("first.txt"),
            HeadKind::Normal,
            &env_state,
            Some(&token),
        ))
        .expect_err("cancelled raw diff must fail with Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
    }

    #[test]
    fn read_raw_diff_detects_lfs_pointer_and_falls_back_on_broken_filters_without_mutating_repo() {
        let repo = init_fixture_repo("turret-reader-lfs-filter");
        let root = repo.path();
        let env_state = EnvFixState::new();

        let lfs_pointer_v1 = b"version https://git-lfs.github.com/spec/v1\noid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\nsize 12345\n";
        let lfs_pointer_v2 = b"version https://git-lfs.github.com/spec/v1\noid sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\nsize 67890\n";

        write_file_rel(
            root,
            ".gitattributes",
            b"*.bin filter=lfs diff=lfs merge=lfs -text\n*.secret filter=brokenfilter\n",
        );
        write_file_rel(root, "asset.bin", lfs_pointer_v1);
        write_file_rel(root, "vault.secret", b"secret v1\n");

        assert_git_ok(
            root,
            &[
                "-c",
                "filter.lfs.clean=cat",
                "-c",
                "filter.lfs.smudge=cat",
                "-c",
                "filter.lfs.process=",
                "-c",
                "filter.lfs.required=false",
                "-c",
                "filter.brokenfilter.clean=cat",
                "-c",
                "filter.brokenfilter.smudge=cat",
                "-c",
                "filter.brokenfilter.process=",
                "-c",
                "filter.brokenfilter.required=false",
                "add",
                ".",
            ],
        );
        assert_git_ok(root, &["commit", "-m", "baseline with attributes"]);

        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.lfs.clean",
                "nonexistent-turret-lfs-clean-99999",
            ],
        );
        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.lfs.smudge",
                "nonexistent-turret-lfs-smudge-99999",
            ],
        );
        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.lfs.process",
                "nonexistent-turret-lfs-process-99999",
            ],
        );
        assert_git_ok(root, &["config", "--local", "filter.lfs.required", "true"]);

        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.brokenfilter.clean",
                "nonexistent-turret-broken-clean-99999",
            ],
        );
        assert_git_ok(
            root,
            &[
                "config",
                "--local",
                "filter.brokenfilter.smudge",
                "nonexistent-turret-broken-smudge-99999",
            ],
        );
        assert_git_ok(
            root,
            &["config", "--local", "filter.brokenfilter.required", "true"],
        );

        write_file_rel(root, "asset.bin", lfs_pointer_v2);
        write_file_rel(root, "vault.secret", b"secret v2\n");

        let index_path = root.join(".git").join("index");
        let index_bytes_before = fs::read(&index_path).expect("read index before");
        let index_mtime_before = fs::metadata(&index_path)
            .expect("stat index before")
            .modified()
            .expect("index mtime before");
        let asset_bytes_before = fs::read(root.join("asset.bin")).expect("read asset before");
        let secret_bytes_before = fs::read(root.join("vault.secret")).expect("read secret before");

        let lfs_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("asset.bin"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("LFS raw diff should succeed via readonly filter fallback");
        assert!(lfs_diff.fallback.used_filter_fallback);
        assert!(lfs_diff.fallback.detected_lfs_pointer);
        assert_eq!(
            lfs_diff.fallback.detected_attributes_filters,
            vec!["lfs".to_string()]
        );
        assert!(lfs_diff.fallback.reason.is_some());
        let lfs_text = String::from_utf8_lossy(&lfs_diff.raw_bytes);
        assert!(lfs_text.contains("size 67890"));

        let secret_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            Some("vault.secret"),
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("broken custom filter raw diff should succeed via readonly fallback");
        assert!(secret_diff.fallback.used_filter_fallback);
        assert!(!secret_diff.fallback.detected_lfs_pointer);
        assert_eq!(
            secret_diff.fallback.detected_attributes_filters,
            vec!["brokenfilter".to_string()]
        );
        assert!(secret_diff.fallback.reason.is_some());
        let secret_text = String::from_utf8_lossy(&secret_diff.raw_bytes);
        assert!(secret_text.contains("+secret v2"));

        let all_diff = block_on(read_raw_diff(
            root,
            RawDiffBasis::Unstaged,
            None,
            HeadKind::Normal,
            &env_state,
            None,
        ))
        .expect("whole-repo diff with broken filters should succeed via readonly fallback");
        assert!(all_diff.fallback.used_filter_fallback);
        assert!(all_diff.fallback.detected_lfs_pointer);
        assert!(all_diff
            .fallback
            .detected_attributes_filters
            .contains(&"lfs".to_string()));
        assert!(all_diff
            .fallback
            .detected_attributes_filters
            .contains(&"brokenfilter".to_string()));

        assert_eq!(
            fs::read(&index_path).expect("read index after"),
            index_bytes_before
        );
        assert_eq!(
            fs::metadata(&index_path)
                .expect("stat index after")
                .modified()
                .expect("index mtime after"),
            index_mtime_before
        );
        assert_eq!(
            fs::read(root.join("asset.bin")).expect("read asset after"),
            asset_bytes_before
        );
        assert_eq!(
            fs::read(root.join("vault.secret")).expect("read secret after"),
            secret_bytes_before
        );
    }

    // ========================================================================
    // 10D.1 单元测试：双基准 Unified Diff、忽略空白、二进制、元数据与三维阈值分块
    // ========================================================================

    fn make_diff_request(
        snapshot: &RepoSnapshot,
        repo_path: &str,
        basis: DiffBasis,
        ignore_whitespace: bool,
    ) -> DiffRequest {
        DiffRequest {
            repo_id: snapshot.repo_id.clone(),
            repo_path: repo_path.to_string(),
            basis,
            ignore_whitespace,
            state_version: snapshot.state_version,
            index_version: snapshot.index_version,
            request_id: Some("req-10d1-test".to_string()),
            hunk_index: None,
            chunk_index: None,
        }
    }

    #[test]
    fn file_diff_dual_basis_abc_unborn_untracked_and_ignore_whitespace_are_readonly() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-10d1-dual-basis");
        let root = repo.path();
        let git_dir = root.join(".git");
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());

        // 1. Unborn HEAD：暂存首文件应相对空树产出 Staged 新增差异，且未跟踪文件只读不写 Index
        write_file_rel(root, "first.txt", b"unborn line 1\n\tindented line 2\n");
        assert_git_ok(root, &["add", "first.txt"]);
        write_file_rel(root, "untracked.txt", b"  leading spaces\nsecond line");

        let (handle, snap_unborn) =
            block_on(manager.open_repo_handle(root, None)).expect("open unborn repo");
        assert_eq!(snap_unborn.head_kind, HeadKind::Unborn);
        let fp_unborn_before = compute_index_fingerprint(&git_dir).expect("fp before unborn diff");

        let unborn_staged = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_unborn, "first.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("unborn staged diff");
        assert_eq!(unborn_staged.kind, DiffKind::Text);
        assert_eq!(unborn_staged.hunk_count, 1);
        assert_eq!(unborn_staged.lines.len(), 2);
        assert_eq!(unborn_staged.lines[0].kind, DiffLineKind::Addition);
        assert_eq!(unborn_staged.lines[0].hunk_id, "hunk-0");
        assert_eq!(unborn_staged.lines[0].old_line_number, None);
        assert_eq!(unborn_staged.lines[0].new_line_number, Some(1));
        assert_eq!(unborn_staged.lines[0].content, "unborn line 1");
        assert_eq!(unborn_staged.lines[1].content, "\tindented line 2");
        assert_eq!(unborn_staged.old_mode, None);
        assert_eq!(unborn_staged.new_mode.as_deref(), Some("100644"));

        // 未跟踪文件在 Unstaged 下生成虚拟新增行且含 NoNewline，同时不改动 Index
        let untracked_diff = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_unborn, "untracked.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("untracked unstaged diff");
        assert_eq!(untracked_diff.kind, DiffKind::Text);
        assert_eq!(untracked_diff.lines.len(), 3);
        assert_eq!(untracked_diff.lines[0].content, "  leading spaces");
        assert_eq!(untracked_diff.lines[1].content, "second line");
        assert_eq!(untracked_diff.lines[2].kind, DiffLineKind::NoNewline);
        assert_eq!(untracked_diff.lines[2].old_line_number, None);
        assert_eq!(untracked_diff.lines[2].new_line_number, None);

        let untracked_staged = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_unborn, "untracked.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("untracked staged diff should be empty");
        assert_eq!(untracked_staged.kind, DiffKind::Text);
        assert_eq!(untracked_staged.total_lines, 0);
        assert!(untracked_staged.lines.is_empty());

        assert_eq!(
            compute_index_fingerprint(&git_dir).expect("fp after unborn diff"),
            fp_unborn_before,
            "readonly diffs must never mutate .git/index"
        );

        // 2. a07 核心场景：HEAD=A，Index=B，Worktree=C（先提交空白基线，再暂存 abc.txt 避免被一并提交）
        write_file_rel(root, "ws.txt", b"let value = 1;\n");
        assert_git_ok(root, &["add", "ws.txt"]);
        assert_git_ok(root, &["commit", "-m", "commit ws baseline"]);
        write_file_rel(root, "ws.txt", b"let    value   =   1;\n");

        write_file_rel(root, "abc.txt", b"A\n");
        assert_git_ok(root, &["add", "abc.txt"]);
        assert_git_ok(root, &["commit", "-m", "commit A"]);
        write_file_rel(root, "abc.txt", b"B\n");
        assert_git_ok(root, &["add", "abc.txt"]);
        write_file_rel(root, "abc.txt", b"C\n");

        let snap_abc = block_on(handle.refresh_snapshot(None)).expect("refresh snapshot");
        let fp_before = compute_index_fingerprint(&git_dir).expect("fp before abc diff");

        let staged_abc = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_abc, "abc.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("staged abc diff");
        assert_eq!(staged_abc.kind, DiffKind::Text);
        assert_eq!(staged_abc.lines.len(), 2);
        assert_eq!(staged_abc.lines[0].kind, DiffLineKind::Deletion);
        assert_eq!(staged_abc.lines[0].old_line_number, Some(1));
        assert_eq!(staged_abc.lines[0].new_line_number, None);
        assert_eq!(staged_abc.lines[0].content, "A");
        assert_eq!(staged_abc.lines[1].kind, DiffLineKind::Addition);
        assert_eq!(staged_abc.lines[1].old_line_number, None);
        assert_eq!(staged_abc.lines[1].new_line_number, Some(1));
        assert_eq!(staged_abc.lines[1].content, "B");
        assert!(!staged_abc.lines.iter().any(|l| l.content == "C"));

        let unstaged_abc = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_abc, "abc.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("unstaged abc diff");
        assert_eq!(unstaged_abc.kind, DiffKind::Text);
        assert_eq!(unstaged_abc.lines.len(), 2);
        assert_eq!(unstaged_abc.lines[0].kind, DiffLineKind::Deletion);
        assert_eq!(unstaged_abc.lines[0].content, "B");
        assert_eq!(unstaged_abc.lines[1].kind, DiffLineKind::Addition);
        assert_eq!(unstaged_abc.lines[1].content, "C");
        assert!(!unstaged_abc.lines.iter().any(|l| l.content == "A"));
        assert_ne!(
            staged_abc.source_fingerprint,
            unstaged_abc.source_fingerprint
        );

        // 3. 忽略空白开关切换
        let ws_raw = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_abc, "ws.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("whitespace diff without -w");
        assert_eq!(ws_raw.hunk_count, 1);
        assert_eq!(ws_raw.total_lines, 2);
        assert!(!ws_raw.ignore_whitespace);

        let ws_ignored = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap_abc, "ws.txt", DiffBasis::Unstaged, true),
            &env_state,
        ))
        .expect("whitespace diff with -w");
        assert_eq!(ws_ignored.hunk_count, 0);
        assert_eq!(ws_ignored.total_lines, 0);
        assert!(ws_ignored.lines.is_empty());
        assert!(ws_ignored.ignore_whitespace);
        assert_ne!(ws_raw.source_fingerprint, ws_ignored.source_fingerprint);

        assert_eq!(
            compute_index_fingerprint(&git_dir).expect("fp after abc diff"),
            fp_before
        );
    }

    #[test]
    fn file_diff_rejects_stale_state_invalid_inputs_and_commit_basis() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-10d1-guards");
        let root = repo.path();
        write_file_rel(root, "doc.txt", b"v1\n");
        assert_git_ok(root, &["add", "doc.txt"]);
        assert_git_ok(root, &["commit", "-m", "init"]);
        write_file_rel(root, "doc.txt", b"v2\n");

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap1) =
            block_on(manager.open_repo_handle(root, None)).expect("open guard repo");

        // Commit 基准明确返回 NotImplemented("11B")
        let commit_err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap1, "doc.txt", DiffBasis::Commit, false),
            &env_state,
        ))
        .expect_err("Commit basis must return NotImplemented");
        assert_eq!(commit_err.code, AppErrorCode::NotImplemented);
        assert!(commit_err.message.contains("11B"));

        // repo_id 不一致返回 InvalidInput
        let mut wrong_repo_req = make_diff_request(&snap1, "doc.txt", DiffBasis::Unstaged, false);
        wrong_repo_req.repo_id = "repo-other".to_string();
        assert_eq!(
            block_on(read_file_diff_with_env(&handle, wrong_repo_req, &env_state))
                .expect_err("mismatched repo_id")
                .code,
            AppErrorCode::InvalidInput
        );

        // 空路径、路径穿越、绝对路径返回 InvalidInput
        for bad_path in ["", "../outside.txt", "a/../b.txt", "/etc/passwd", "C:\\x"] {
            let err = block_on(read_file_diff_with_env(
                &handle,
                make_diff_request(&snap1, bad_path, DiffBasis::Unstaged, false),
                &env_state,
            ))
            .expect_err("unsafe path must fail");
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "path '{bad_path}' should be rejected as InvalidInput"
            );
        }

        // 旧 state_version 或旧 index_version 返回 StaleState 并携带最新版本号
        let mut stale_state_req = make_diff_request(&snap1, "doc.txt", DiffBasis::Unstaged, false);
        stale_state_req.state_version = snap1.state_version.saturating_add(99);
        let stale_state_err = block_on(read_file_diff_with_env(
            &handle,
            stale_state_req,
            &env_state,
        ))
        .expect_err("mismatched state_version must fail");
        assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_state_err.latest_state_version,
            Some(snap1.state_version)
        );
        assert_eq!(
            stale_state_err.latest_index_version,
            Some(snap1.index_version)
        );

        // 外部推进 Index 与版本后，沿用旧快照版本号请求必须返回 StaleState
        assert_git_ok(root, &["add", "doc.txt"]);
        let snap2 = block_on(handle.refresh_snapshot(None)).expect("refresh after stage");
        assert!(snap2.state_version > snap1.state_version);
        assert!(snap2.index_version > snap1.index_version);

        let stale_after_stage = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap1, "doc.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect_err("old snapshot version must be rejected after refresh");
        assert_eq!(stale_after_stage.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_after_stage.latest_state_version,
            Some(snap2.state_version)
        );
        assert_eq!(
            stale_after_stage.latest_index_version,
            Some(snap2.index_version)
        );

        // 验证默认包装入口 `read_file_diff` 使用共享环境也可正常工作
        let ok_via_default = block_on(read_file_diff(
            &handle,
            make_diff_request(&snap2, "doc.txt", DiffBasis::Staged, false),
        ))
        .expect("read_file_diff default wrapper should succeed");
        assert_eq!(ok_via_default.kind, DiffKind::Text);
        assert_eq!(ok_via_default.state_version, snap2.state_version);
        assert_eq!(ok_via_default.index_version, snap2.index_version);
    }

    #[test]
    fn file_diff_detects_binary_mode_only_and_rename_only() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-10d1-kinds");
        let root = repo.path();
        write_file_rel(
            root,
            "blob.bin",
            &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x01, 0x02],
        );
        write_file_rel(root, "script.sh", b"#!/bin/sh\necho hi\n");
        write_file_rel(root, "old_name.txt", b"unchanged content\n");
        assert_git_ok(root, &["add", "."]);
        assert_git_ok(root, &["commit", "-m", "baseline"]);

        // 1. 已跟踪二进制修改 + 未跟踪二进制文件
        write_file_rel(
            root,
            "blob.bin",
            &[0x89, 0x50, 0x4e, 0x47, 0x00, 0x09, 0x0a, 0x0b],
        );
        write_file_rel(root, "new_raw.bin", &[0x01, 0x02, 0x00, 0x03, 0x04]);
        // 2. 纯 Mode 变更（跨平台统一通过 Index 权限位构造）
        assert_git_ok(root, &["update-index", "--chmod=+x", "script.sh"]);
        // 3. 纯重命名
        assert_git_ok(root, &["mv", "old_name.txt", "new_name.txt"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open kinds repo");

        let tracked_bin = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "blob.bin", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("tracked binary diff");
        assert_eq!(tracked_bin.kind, DiffKind::Binary);
        assert!(tracked_bin.summary_only);
        assert!(tracked_bin.lines.is_empty());
        assert!(tracked_bin.chunks.is_empty());
        assert_eq!(tracked_bin.hunk_count, 0);
        assert_eq!(tracked_bin.total_chunks, 0);
        let tracked_summary = tracked_bin
            .content_text
            .as_deref()
            .expect("binary summary text");
        assert!(tracked_summary.contains("blob.bin"));
        assert!(tracked_summary.contains("8 bytes"));

        // 二进制文件请求指定 hunk_index 越界返回 InvalidInput
        let mut bin_hunk_req = make_diff_request(&snap, "blob.bin", DiffBasis::Unstaged, false);
        bin_hunk_req.hunk_index = Some(0);
        assert_eq!(
            block_on(read_file_diff_with_env(&handle, bin_hunk_req, &env_state))
                .expect_err("binary hunk_index must fail")
                .code,
            AppErrorCode::InvalidInput
        );

        let untracked_bin = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "new_raw.bin", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("untracked binary diff");
        assert_eq!(untracked_bin.kind, DiffKind::Binary);
        assert!(untracked_bin.summary_only);
        assert_eq!(untracked_bin.total_bytes, 5);
        assert!(untracked_bin
            .content_text
            .as_deref()
            .is_some_and(|s| s.contains("new_raw.bin") && s.contains("5 bytes")));

        // 验证解析器同样识别 GIT binary patch
        let git_bin_patch =
            b"diff --git a/p.bin b/p.bin\nindex 1111111..2222222 100644\nGIT binary patch\nliteral 4\nLcmZQzU|<0R002M$\n";
        let parsed_bin_patch = parse_single_file_unified_diff(git_bin_patch, "p.bin", false);
        assert_eq!(parsed_bin_patch.kind, DiffKind::Binary);
        assert!(parsed_bin_patch.hunks.is_empty());

        // 纯 Mode 变更
        let mode_only = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "script.sh", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("mode only diff");
        assert_eq!(mode_only.kind, DiffKind::ModeOnly);
        assert_eq!(mode_only.old_mode.as_deref(), Some("100644"));
        assert_eq!(mode_only.new_mode.as_deref(), Some("100755"));
        assert_eq!(mode_only.hunk_count, 0);
        assert!(mode_only.lines.is_empty());

        // 纯重命名
        let rename_only = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "new_name.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("rename only diff");
        assert_eq!(rename_only.kind, DiffKind::RenameOnly);
        assert_eq!(rename_only.old_path.as_deref(), Some("old_name.txt"));
        assert_eq!(rename_only.new_path.as_deref(), Some("new_name.txt"));
        assert_eq!(rename_only.hunk_count, 0);
        assert!(rename_only.lines.is_empty());
    }

    #[test]
    fn file_diff_thresholds_cover_below_exact_over_and_all_three_reasons() {
        use std::fmt::Write as _;

        use crate::ipc::DiffTruncatedReason;
        use crate::repo_manager::RepoManager;
        use crate::thresholds::{MAX_DIFF_BYTES, MAX_DIFF_LINES, MAX_DIFF_LINE_CHARS};

        let repo = init_fixture_repo("turret-reader-10d1-thresholds");
        let root = repo.path();

        // 1. 行数维度：2999 / 3000 / 3001
        let mk_lines = |count: usize| -> Vec<u8> {
            let mut buf = String::with_capacity(count * 8);
            for i in 0..count {
                let _ = writeln!(buf, "l{i}");
            }
            buf.into_bytes()
        };
        write_file_rel(root, "lines_below.txt", &mk_lines(MAX_DIFF_LINES - 1));
        write_file_rel(root, "lines_exact.txt", &mk_lines(MAX_DIFF_LINES));
        write_file_rel(root, "lines_over.txt", &mk_lines(MAX_DIFF_LINES + 1));

        // 2. 总字节维度（每行 <= 1024 字节，共 512 行，严格控制总行内容字节数）：524287 / 524288 / 524289
        let mk_exact_bytes = |target_bytes: usize| -> Vec<u8> {
            let full_lines = target_bytes / 1024;
            let rem = target_bytes % 1024;
            let mut out = Vec::with_capacity(target_bytes + full_lines + 2);
            let row = [b'b'; 1024];
            for _ in 0..full_lines {
                out.extend_from_slice(&row);
                out.push(b'\n');
            }
            if rem > 0 {
                out.extend(std::iter::repeat_n(b'b', rem));
                out.push(b'\n');
            }
            out
        };
        write_file_rel(root, "bytes_below.txt", &mk_exact_bytes(MAX_DIFF_BYTES - 1));
        write_file_rel(root, "bytes_exact.txt", &mk_exact_bytes(MAX_DIFF_BYTES));
        write_file_rel(root, "bytes_over.txt", &mk_exact_bytes(MAX_DIFF_BYTES + 1));

        // 3. 单行字符数维度（含多字节 Unicode 标量值 `🚀`）：1999 / 2000 / 2001
        let mk_unicode_line = |chars: usize| -> Vec<u8> {
            let mut s = String::with_capacity(chars + 8);
            s.push('🚀');
            for _ in 1..chars {
                s.push('x');
            }
            s.push('\n');
            s.into_bytes()
        };
        write_file_rel(
            root,
            "chars_below.txt",
            &mk_unicode_line(MAX_DIFF_LINE_CHARS - 1),
        );
        write_file_rel(
            root,
            "chars_exact.txt",
            &mk_unicode_line(MAX_DIFF_LINE_CHARS),
        );
        write_file_rel(
            root,
            "chars_over.txt",
            &mk_unicode_line(MAX_DIFF_LINE_CHARS + 1),
        );

        // 4. 三维度同时超限
        let mut all_over = String::with_capacity(MAX_DIFF_BYTES + 4096);
        for _ in 0..(MAX_DIFF_LINE_CHARS + 5) {
            all_over.push('z');
        }
        all_over.push('\n');
        let pad_line = "p".repeat(200);
        for _ in 0..MAX_DIFF_LINES {
            all_over.push_str(&pad_line);
            all_over.push('\n');
        }
        write_file_rel(root, "all_over.txt", all_over.as_bytes());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open threshold repo");

        let read = |path: &str| {
            block_on(read_file_diff_with_env(
                &handle,
                make_diff_request(&snap, path, DiffBasis::Unstaged, false),
                &env_state,
            ))
            .expect("read threshold file diff")
        };

        let lb = read("lines_below.txt");
        assert!(!lb.summary_only);
        assert!(lb.truncated_reasons.is_empty());
        assert_eq!(lb.total_lines, MAX_DIFF_LINES - 1);
        assert_eq!(lb.lines.len(), MAX_DIFF_LINES - 1);

        let le = read("lines_exact.txt");
        assert!(!le.summary_only);
        assert!(le.truncated_reasons.is_empty());
        assert_eq!(le.total_lines, MAX_DIFF_LINES);
        assert_eq!(le.lines.len(), MAX_DIFF_LINES);

        let lo = read("lines_over.txt");
        assert!(lo.summary_only);
        assert_eq!(lo.truncated_reasons, vec![DiffTruncatedReason::MaxLines]);
        assert_eq!(lo.total_lines, MAX_DIFF_LINES + 1);
        assert!(lo.lines.is_empty());
        assert_eq!(lo.total_chunks, 7);

        let bb = read("bytes_below.txt");
        assert!(!bb.summary_only);
        assert_eq!(bb.total_bytes, MAX_DIFF_BYTES - 1);

        let be = read("bytes_exact.txt");
        assert!(!be.summary_only);
        assert_eq!(be.total_bytes, MAX_DIFF_BYTES);

        let bo = read("bytes_over.txt");
        assert!(bo.summary_only);
        assert_eq!(bo.truncated_reasons, vec![DiffTruncatedReason::MaxBytes]);
        assert_eq!(bo.total_bytes, MAX_DIFF_BYTES + 1);
        assert!(bo.lines.is_empty());

        let cb = read("chars_below.txt");
        assert!(!cb.summary_only);
        assert_eq!(cb.max_line_chars, MAX_DIFF_LINE_CHARS - 1);

        let ce = read("chars_exact.txt");
        assert!(!ce.summary_only);
        assert_eq!(ce.max_line_chars, MAX_DIFF_LINE_CHARS);

        let co = read("chars_over.txt");
        assert!(co.summary_only);
        assert_eq!(
            co.truncated_reasons,
            vec![DiffTruncatedReason::MaxLineChars]
        );
        assert_eq!(co.max_line_chars, MAX_DIFF_LINE_CHARS + 1);
        assert!(co.lines.is_empty());

        let ao = read("all_over.txt");
        assert!(ao.summary_only);
        assert_eq!(
            ao.truncated_reasons,
            vec![
                DiffTruncatedReason::MaxLines,
                DiffTruncatedReason::MaxBytes,
                DiffTruncatedReason::MaxLineChars,
            ]
        );
        assert!(ao.lines.is_empty());
    }

    #[test]
    fn file_diff_chunk_slicing_reassembles_100_percent_including_oversized_single_line() {
        use std::fmt::Write as _;

        use crate::repo_manager::RepoManager;
        use crate::thresholds::{DIFF_CHUNK_MAX_BYTES, DIFF_CHUNK_MAX_LINES, MAX_DIFF_LINES};

        let repo = init_fixture_repo("turret-reader-10d1-chunks");
        let root = repo.path();

        // 构造超过总行数阈值的多行文件，验证跨 7 个分片的完整拼接还原
        let total_expected = MAX_DIFF_LINES + 25;
        let mut expected_contents: Vec<String> = Vec::with_capacity(total_expected);
        let mut big_buf = String::with_capacity(total_expected * 16);
        for i in 0..total_expected {
            let row = format!("row-{i:04}-payload");
            big_buf.push_str(&row);
            big_buf.push('\n');
            expected_contents.push(row);
        }
        write_file_rel(root, "many_lines.txt", big_buf.as_bytes());

        // 构造单行超过 128 KiB（DIFF_CHUNK_MAX_BYTES）且前后有普通行的文件，验证单行推进无死循环且拼接 100% 完整
        let giant_line = "G".repeat(DIFF_CHUNK_MAX_BYTES + 256);
        let giant_expected = [
            "prefix-line".to_string(),
            giant_line.clone(),
            "suffix-line".to_string(),
        ];
        let giant_text = format!("prefix-line\n{giant_line}\nsuffix-line\n");
        write_file_rel(root, "giant_single_line.txt", giant_text.as_bytes());

        // 构造小型多 Hunk 文件，验证非摘要模式同样支持按 hunk_index 精确切片与越界拒绝
        let mut base_multi = String::new();
        for i in 1..=20 {
            let _ = writeln!(base_multi, "base-{i}");
        }
        write_file_rel(root, "multi_hunk.txt", base_multi.as_bytes());
        assert_git_ok(root, &["add", "multi_hunk.txt"]);
        assert_git_ok(root, &["commit", "-m", "base multi hunk"]);
        let modified_multi = base_multi
            .replace("base-2\n", "changed-2\n")
            .replace("base-19\n", "changed-19\n");
        write_file_rel(root, "multi_hunk.txt", modified_multi.as_bytes());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open chunk repo");

        // A. 超大行数文件按 chunks 目录逐片拉取并 100% 还原
        let summary = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("many_lines summary");
        assert!(summary.summary_only);
        assert!(summary.lines.is_empty());
        assert_eq!(summary.hunk_count, 1);
        assert_eq!(summary.total_lines, total_expected);
        assert_eq!(summary.chunks.len(), summary.total_chunks as usize);
        assert!(summary.chunks.len() > 1);
        assert_eq!(summary.chunks[0].line_count, DIFF_CHUNK_MAX_LINES);

        let mut reassembled: Vec<DiffLine> = Vec::with_capacity(total_expected);
        let mut running_lines = 0usize;
        let mut running_bytes = 0usize;
        for slice in &summary.chunks {
            assert_eq!(slice.offset_lines, running_lines);
            assert_eq!(slice.offset_bytes, running_bytes);

            let mut req = make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false);
            req.hunk_index = Some(slice.hunk_index);
            req.chunk_index = Some(slice.chunk_index);
            let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                .expect("fetch chunk slice");
            assert!(!part.summary_only);
            assert_eq!(part.source_fingerprint, summary.source_fingerprint);
            assert_eq!(part.chunk_index, slice.chunk_index);
            assert_eq!(part.total_chunks, slice.total_chunks);
            assert_eq!(part.offset_lines, slice.offset_lines);
            assert_eq!(part.offset_bytes, slice.offset_bytes);
            assert_eq!(part.lines.len(), slice.line_count);
            assert_eq!(part.chunks, summary.chunks);

            let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
            assert_eq!(part_bytes, slice.byte_size);
            running_lines += slice.line_count;
            running_bytes += slice.byte_size;
            reassembled.extend(part.lines);
        }

        assert_eq!(running_lines, summary.total_lines);
        assert_eq!(running_bytes, summary.total_bytes);
        let reassembled_contents: Vec<String> =
            reassembled.iter().map(|l| l.content.clone()).collect();
        assert_eq!(reassembled_contents, expected_contents);
        for (idx, line) in reassembled.iter().enumerate() {
            assert_eq!(line.kind, DiffLineKind::Addition);
            assert_eq!(line.hunk_id, "hunk-0");
            assert_eq!(line.new_line_number, Some((idx + 1) as u32));
        }

        // 越界 hunk_index / chunk_index 均返回 InvalidInput
        let mut bad_hunk = make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false);
        bad_hunk.hunk_index = Some(summary.hunk_count);
        assert_eq!(
            block_on(read_file_diff_with_env(&handle, bad_hunk, &env_state))
                .expect_err("out-of-bounds hunk_index")
                .code,
            AppErrorCode::InvalidInput
        );
        let mut bad_chunk = make_diff_request(&snap, "many_lines.txt", DiffBasis::Unstaged, false);
        bad_chunk.hunk_index = Some(0);
        bad_chunk.chunk_index = Some(summary.total_chunks);
        assert_eq!(
            block_on(read_file_diff_with_env(&handle, bad_chunk, &env_state))
                .expect_err("out-of-bounds chunk_index")
                .code,
            AppErrorCode::InvalidInput
        );

        // B. 单行超过 128 KiB（P1-07）：严格遵守 128 KiB 分片硬上限，行内续片拼接后与原行 100% 一致
        let giant_summary = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "giant_single_line.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("giant line summary");
        assert!(giant_summary.summary_only);
        assert_eq!(giant_summary.total_lines, 3);
        assert_eq!(
            giant_summary.total_bytes,
            "prefix-line".len() + giant_line.len() + "suffix-line".len()
        );
        assert!(giant_summary.chunks.len() >= 3);
        let mut giant_raw_lines = Vec::new();
        for slice in &giant_summary.chunks {
            assert!(
                slice.byte_size <= DIFF_CHUNK_MAX_BYTES,
                "every chunk slice must strictly obey 128 KiB cap, got {}",
                slice.byte_size
            );
            let mut req =
                make_diff_request(&snap, "giant_single_line.txt", DiffBasis::Unstaged, false);
            req.hunk_index = Some(slice.hunk_index);
            req.chunk_index = Some(slice.chunk_index);
            let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                .expect("fetch giant chunk");
            let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
            assert_eq!(part_bytes, slice.byte_size);
            assert!(part_bytes <= DIFF_CHUNK_MAX_BYTES);
            assert_eq!(part.lines.len(), slice.line_count);
            giant_raw_lines.extend(part.lines);
        }
        let giant_logical = reassemble_continuation_lines(giant_raw_lines);
        let giant_reassembled: Vec<String> =
            giant_logical.iter().map(|l| l.content.clone()).collect();
        assert_eq!(giant_reassembled, giant_expected);
        assert_eq!(
            giant_logical
                .iter()
                .map(|l| l.new_line_number)
                .collect::<Vec<_>>(),
            vec![Some(1), Some(2), Some(3)]
        );

        // C. 非摘要多 Hunk 文件：全量读取与按 Hunk 切片结果 100% 一致，且单片响应 chunks 仅含目标 Hunk（P1-06）
        let full_multi = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "multi_hunk.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("full multi hunk diff");
        assert!(!full_multi.summary_only);
        assert_eq!(full_multi.hunk_count, 2);
        assert_eq!(full_multi.chunks.len(), 2);

        let mut stitched_multi = Vec::new();
        for slice in &full_multi.chunks {
            let mut req = make_diff_request(&snap, "multi_hunk.txt", DiffBasis::Unstaged, false);
            req.hunk_index = Some(slice.hunk_index);
            req.chunk_index = Some(slice.chunk_index);
            let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                .expect("fetch small hunk slice");
            assert_eq!(part.source_fingerprint, full_multi.source_fingerprint);
            assert_eq!(part.chunks.len(), 1);
            assert!(
                part.chunks
                    .iter()
                    .all(|c| c.hunk_index == slice.hunk_index && c.hunk_id == slice.hunk_id),
                "single-hunk response chunks must only contain slices for target hunk {}",
                slice.hunk_index
            );
            assert!(part.lines.iter().all(|l| l.hunk_id == slice.hunk_id));
            stitched_multi.extend(part.lines);
        }
        assert_eq!(stitched_multi, full_multi.lines);
    }

    /// 测试辅助：按 `(kind, hunk_id, old_line_number, new_line_number)` 顺序合并超长单行的行内续片
    fn reassemble_continuation_lines(lines: Vec<DiffLine>) -> Vec<DiffLine> {
        let mut merged: Vec<DiffLine> = Vec::with_capacity(lines.len());
        for line in lines {
            let is_continuation = merged.last().is_some_and(|prev| {
                prev.kind != DiffLineKind::NoNewline
                    && prev.kind == line.kind
                    && prev.hunk_id == line.hunk_id
                    && prev.old_line_number == line.old_line_number
                    && prev.new_line_number == line.new_line_number
            });
            if is_continuation {
                if let Some(last) = merged.last_mut() {
                    last.content.push_str(&line.content);
                }
            } else {
                merged.push(line);
            }
        }
        merged
    }

    #[test]
    fn file_diff_p1_04_enforces_snapshot_scope_and_preserves_tracked_ignored_files() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-10d1-p104-scope");
        let root = repo.path();
        write_file_rel(root, ".gitignore", b"*.ignored\n*.secret\n");
        write_file_rel(root, "assets/tracked.txt", b"asset v1\n");
        write_file_rel(root, "tracked.secret", b"secret v1\n");
        assert_git_ok(root, &["add", ".gitignore", "assets/tracked.txt"]);
        assert_git_ok(root, &["add", "-f", "tracked.secret"]);
        assert_git_ok(
            root,
            &["commit", "-m", "baseline with tracked ignored file"],
        );

        // 修改已跟踪但被 .gitignore 匹配的文件，同时写入被忽略未跟踪文件
        write_file_rel(root, "tracked.secret", b"secret v2\n");
        write_file_rel(root, "untracked.ignored", b"should never be read\n");

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p104 repo");

        // 快照之后外部新写入的未跟踪文件（不在当前快照集合内）
        write_file_rel(root, "out_of_snapshot.txt", b"appeared after snapshot\n");

        // 1. 拒绝 .git 管理目录（含大小写变体与子路径）、目录路径、被忽略未跟踪文件与快照外未跟踪文件
        for disallowed in [
            ".git/HEAD",
            ".git/config",
            ".GIT/HEAD",
            "assets/.git/HEAD",
            "assets",
            "untracked.ignored",
            "out_of_snapshot.txt",
        ] {
            for basis in [DiffBasis::Unstaged, DiffBasis::Staged] {
                let err = match block_on(read_file_diff_with_env(
                    &handle,
                    make_diff_request(&snap, disallowed, basis, false),
                    &env_state,
                )) {
                    Ok(ok) => panic!(
                        "disallowed path '{disallowed}' ({basis:?}) must be rejected, got Ok({ok:?})"
                    ),
                    Err(err) => err,
                };
                assert_eq!(
                    err.code,
                    AppErrorCode::InvalidInput,
                    "path '{disallowed}' ({basis:?}) should fail with InvalidInput, got {:?}",
                    err
                );
            }
        }

        // 2. 保留已跟踪但被 .gitignore 忽略文件的正常 Diff 读取能力
        let tracked_ignored = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "tracked.secret", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("tracked ignored file diff must still succeed");
        assert_eq!(tracked_ignored.kind, DiffKind::Text);
        assert!(tracked_ignored
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion && l.content == "secret v1"));
        assert!(tracked_ignored
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition && l.content == "secret v2"));
    }

    #[test]
    fn file_diff_p1_05_detects_live_worktree_index_head_and_identity_drift() {
        use std::fmt::Write as _;

        use crate::repo_manager::RepoManager;
        use crate::thresholds::MAX_DIFF_LINES;

        let repo = init_fixture_repo("turret-reader-10d1-p105-stale");
        let root = repo.path();

        // 准备大文件（触发摘要 + 后续分片）与已暂存文件
        let mut big = String::new();
        for i in 0..(MAX_DIFF_LINES + 20) {
            let _ = writeln!(big, "orig-line-{i:04}");
        }
        write_file_rel(root, "chunked.txt", big.as_bytes());
        write_file_rel(root, "staged.txt", b"v1\n");
        assert_git_ok(root, &["add", "staged.txt"]);
        assert_git_ok(root, &["commit", "-m", "base"]);
        write_file_rel(root, "staged.txt", b"v2\n");
        assert_git_ok(root, &["add", "staged.txt"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap1) =
            block_on(manager.open_repo_handle(root, None)).expect("open p105 repo");

        // 1. 先获取分块摘要（绑定来源），再在未刷新快照的情况下外部修改工作区文件 -> 拉取后续分片必返 StaleState
        let summary = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap1, "chunked.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("initial summary succeeds");
        assert!(summary.summary_only);

        std::thread::sleep(Duration::from_millis(20));
        let mutated_big = big.replace("orig-line-0000", "mutated-line-0000");
        write_file_rel(root, "chunked.txt", mutated_big.as_bytes());

        let mut chunk_req = make_diff_request(&snap1, "chunked.txt", DiffBasis::Unstaged, false);
        chunk_req.hunk_index = Some(0);
        chunk_req.chunk_index = Some(0);
        let wt_drift_err = block_on(read_file_diff_with_env(&handle, chunk_req, &env_state))
            .expect_err("external worktree edit between summary and chunk must fail");
        assert_eq!(wt_drift_err.code, AppErrorCode::StaleState);
        assert_eq!(wt_drift_err.latest_state_version, Some(snap1.state_version));
        assert_eq!(wt_drift_err.latest_index_version, Some(snap1.index_version));

        // 2. 刷新后外部改写 .git/index（未刷新 handle）-> Staged 读取必返 StaleState
        let snap2 = block_on(handle.refresh_snapshot(None)).expect("refresh after wt edit");
        write_file_rel(root, "staged.txt", b"v3-external-index\n");
        assert_git_ok(root, &["add", "staged.txt"]);

        let idx_drift_err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap2, "staged.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect_err("external index mutation without refresh must return StaleState");
        assert_eq!(idx_drift_err.code, AppErrorCode::StaleState);
        assert_eq!(
            idx_drift_err.latest_state_version,
            Some(snap2.state_version)
        );
        assert_eq!(
            idx_drift_err.latest_index_version,
            Some(snap2.index_version)
        );

        // 3. 刷新后外部推进 HEAD（空提交不改 Index 内容但移动 HEAD）-> Staged 读取必返 StaleState
        let snap3 = block_on(handle.refresh_snapshot(None)).expect("refresh after index edit");
        assert_git_ok(
            root,
            &["commit", "--allow-empty", "-m", "external head move"],
        );

        let head_drift_err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap3, "staged.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect_err("external HEAD move without refresh must return StaleState");
        assert_eq!(head_drift_err.code, AppErrorCode::StaleState);
        assert_eq!(
            head_drift_err.latest_state_version,
            Some(snap3.state_version)
        );
        assert_eq!(
            head_drift_err.latest_index_version,
            Some(snap3.index_version)
        );

        // 4. 工作区根路径 `.git` 被移除/破坏（身份漂移）-> 必返 StaleState
        let snap4 = block_on(handle.refresh_snapshot(None)).expect("refresh after head move");
        fs::rename(root.join(".git"), root.join(".git-moved-away")).expect("move .git away");
        let identity_drift_err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap4, "staged.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect_err("missing/replaced .git identity must return StaleState");
        assert_eq!(identity_drift_err.code, AppErrorCode::StaleState);
        assert_eq!(
            identity_drift_err.latest_state_version,
            Some(snap4.state_version)
        );
        assert_eq!(
            identity_drift_err.latest_index_version,
            Some(snap4.index_version)
        );
    }

    #[test]
    fn file_diff_p1_06_multi_hunk_summary_and_slice_directories_match_repo_store_contract() {
        use std::fmt::Write as _;

        use crate::repo_manager::RepoManager;
        use crate::thresholds::DIFF_CHUNK_MAX_LINES;

        let repo = init_fixture_repo("turret-reader-10d1-p106-multihunk");
        let root = repo.path();

        // 构造双 Hunk 超大文件（中间隔 20 行未修改上下文，每侧各修改 > 600 行，每个 Hunk 至少跨 2 个分片）
        let mut base = String::new();
        for i in 0..700 {
            let _ = writeln!(base, "top-old-{i:04}");
        }
        for i in 0..20 {
            let _ = writeln!(base, "stable-middle-context-{i:02}");
        }
        for i in 0..900 {
            let _ = writeln!(base, "bot-old-{i:04}");
        }
        write_file_rel(root, "two_large_hunks.txt", base.as_bytes());
        assert_git_ok(root, &["add", "two_large_hunks.txt"]);
        assert_git_ok(root, &["commit", "-m", "base two large hunks"]);

        let mut modified = String::new();
        for i in 0..700 {
            let _ = writeln!(modified, "top-new-{i:04}");
        }
        for i in 0..20 {
            let _ = writeln!(modified, "stable-middle-context-{i:02}");
        }
        for i in 0..900 {
            let _ = writeln!(modified, "bot-new-{i:04}");
        }
        write_file_rel(root, "two_large_hunks.txt", modified.as_bytes());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p106 repo");

        // 摘要包（hunk_index == None）：返回全文件双 Hunk chunks 目录
        let summary = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "two_large_hunks.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("multi-hunk summary");
        assert!(summary.summary_only);
        assert_eq!(summary.hunk_count, 2);
        let h0_slices: Vec<DiffChunkSlice> = summary
            .chunks
            .iter()
            .filter(|c| c.hunk_index == 0)
            .cloned()
            .collect();
        let h1_slices: Vec<DiffChunkSlice> = summary
            .chunks
            .iter()
            .filter(|c| c.hunk_index == 1)
            .cloned()
            .collect();
        assert!(h0_slices.len() >= 2);
        assert!(h1_slices.len() >= 2);
        assert_eq!(h0_slices[0].offset_lines, 0);
        assert_eq!(h1_slices[0].offset_lines, 0);

        // 单片响应（hunk_index == Some(hi)）：chunks 仅包含目标 hunk hi 的目录项，完全对齐 repoStore.applyDiffResponse
        for (target_hi, expected_dir) in [(0u32, &h0_slices), (1u32, &h1_slices)] {
            let mut hunk_offset_lines = 0usize;
            let mut hunk_offset_bytes = 0usize;
            for slice in expected_dir {
                assert_eq!(slice.offset_lines, hunk_offset_lines);
                assert_eq!(slice.offset_bytes, hunk_offset_bytes);
                assert!(slice.line_count <= DIFF_CHUNK_MAX_LINES);
                assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);

                let mut req =
                    make_diff_request(&snap, "two_large_hunks.txt", DiffBasis::Unstaged, false);
                req.hunk_index = Some(target_hi);
                req.chunk_index = Some(slice.chunk_index);
                let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                    .expect("fetch multi-hunk chunk");
                assert_eq!(part.source_fingerprint, summary.source_fingerprint);
                assert_eq!(part.chunks, *expected_dir);
                assert!(part
                    .chunks
                    .iter()
                    .all(|c| c.hunk_index == target_hi && c.hunk_id == slice.hunk_id));
                assert!(part.lines.iter().all(|l| l.hunk_id == slice.hunk_id));
                assert_eq!(part.lines.len(), slice.line_count);
                hunk_offset_lines += slice.line_count;
                hunk_offset_bytes += slice.byte_size;
            }
        }
    }

    #[test]
    fn file_diff_p1_07_utf8_multibyte_giant_lines_split_safely_within_128kib_cap() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-10d1-p107-utf8");
        let root = repo.path();

        // 1 字节 ASCII 前缀 + 40,000 个 4 字节 emoji（160,001 字节），使 128 KiB（131,072）恰好落在 4 字节字符内部
        let emoji_line = format!("a{}", "🚀".repeat(40_000));
        // 50,000 个 3 字节汉字（150,000 字节），使 128 KiB 落在 3 字节汉字内部
        let cjk_line = "中".repeat(50_000);
        assert!(emoji_line.len() > DIFF_CHUNK_MAX_BYTES);
        assert!(cjk_line.len() > DIFF_CHUNK_MAX_BYTES);
        let content = format!("{emoji_line}\n{cjk_line}\n");
        write_file_rel(root, "utf8_giant.txt", content.as_bytes());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p107 repo");

        let summary = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "utf8_giant.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("utf8 giant summary");
        assert!(summary.summary_only);
        assert_eq!(summary.total_lines, 2);
        assert_eq!(summary.total_bytes, emoji_line.len() + cjk_line.len());

        let mut all_emitted = Vec::new();
        for slice in &summary.chunks {
            assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);
            let mut req = make_diff_request(&snap, "utf8_giant.txt", DiffBasis::Unstaged, false);
            req.hunk_index = Some(slice.hunk_index);
            req.chunk_index = Some(slice.chunk_index);
            let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                .expect("fetch utf8 continuation chunk");
            let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
            assert_eq!(part_bytes, slice.byte_size);
            assert!(part_bytes <= DIFF_CHUNK_MAX_BYTES);
            for line in &part.lines {
                assert!(
                    !line.content.contains('\u{FFFD}'),
                    "UTF-8 continuation slice must never split multi-byte characters"
                );
            }
            all_emitted.extend(part.lines);
        }

        let logical = reassemble_continuation_lines(all_emitted);
        assert_eq!(logical.len(), 2);
        assert_eq!(logical[0].content, emoji_line);
        assert_eq!(logical[0].new_line_number, Some(1));
        assert_eq!(logical[1].content, cjk_line);
        assert_eq!(logical[1].new_line_number, Some(2));
    }

    #[test]
    fn file_diff_p1_08_oversized_untracked_text_over_16mib_returns_bounded_summary_and_chunks() {
        use crate::repo_manager::RepoManager;
        use crate::thresholds::DIFF_CHUNK_MAX_LINES;

        let repo = init_fixture_repo("turret-reader-10d1-p108-oversized");
        let root = repo.path();

        // 构造略大于 16 MiB 的未跟踪纯文本（16,400 条 1024 字节常规行 + 尾部 150 KiB 多字节超长单行，无末尾换行）
        let regular_count = 16_400usize;
        let row_pad = "x".repeat(1013);
        let mut payload = Vec::with_capacity(17 * 1024 * 1024);
        for i in 0..regular_count {
            let line = format!("R{i:05}_{row_pad}\n");
            payload.extend_from_slice(line.as_bytes());
        }
        let giant_tail_line = format!("T{}", "🚀".repeat(38_000));
        assert!(giant_tail_line.len() > DIFF_CHUNK_MAX_BYTES);
        payload.extend_from_slice(giant_tail_line.as_bytes());
        assert!((payload.len() as u64) > MAX_READONLY_DIFF_FILE_BYTES);
        write_file_rel(root, "huge_untracked.txt", &payload);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p108 repo");

        let summary = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "huge_untracked.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect(">16 MiB untracked text must return bounded summary instead of InvalidInput");
        assert_eq!(summary.kind, DiffKind::Text);
        assert!(summary.summary_only);
        assert!(summary.lines.is_empty());
        assert_eq!(summary.hunk_count, 1);
        // 总逻辑行数 = regular_count + 1 条尾部超长行 + 1 条 NoNewline
        assert_eq!(summary.total_lines, regular_count + 2);
        assert!(!summary.chunks.is_empty());
        for slice in &summary.chunks {
            assert!(slice.line_count <= DIFF_CHUNK_MAX_LINES);
            assert!(slice.byte_size <= DIFF_CHUNK_MAX_BYTES);
        }

        // 读取首片并校验首行内容与行号
        let mut first_req =
            make_diff_request(&snap, "huge_untracked.txt", DiffBasis::Unstaged, false);
        first_req.hunk_index = Some(0);
        first_req.chunk_index = Some(0);
        let first_part = block_on(read_file_diff_with_env(&handle, first_req, &env_state))
            .expect("fetch first oversized chunk");
        assert_eq!(first_part.lines[0].new_line_number, Some(1));
        assert_eq!(first_part.lines[0].content, format!("R00000_{row_pad}"));

        // 读取末尾 3 片（包含 150 KiB 超长续片 + NoNewline）并验证无损拼接还原
        let total_chunks = summary.chunks.len();
        let start_tail = total_chunks.saturating_sub(3);
        let mut tail_lines = Vec::new();
        for ci in start_tail..total_chunks {
            let mut req =
                make_diff_request(&snap, "huge_untracked.txt", DiffBasis::Unstaged, false);
            req.hunk_index = Some(0);
            req.chunk_index = Some(ci as u32);
            let part = block_on(read_file_diff_with_env(&handle, req, &env_state))
                .expect("fetch oversized tail chunk");
            let part_bytes: usize = part.lines.iter().map(|l| l.content.len()).sum();
            assert!(part_bytes <= DIFF_CHUNK_MAX_BYTES);
            tail_lines.extend(part.lines);
        }
        let logical_tail = reassemble_continuation_lines(tail_lines);
        assert!(logical_tail.iter().any(|l| {
            l.kind == DiffLineKind::Addition
                && l.new_line_number == Some((regular_count + 1) as u32)
                && l.content == giant_tail_line
        }));
        assert_eq!(
            logical_tail.last().map(|l| l.kind),
            Some(DiffLineKind::NoNewline)
        );
    }

    #[test]
    fn file_diff_p1_09_merges_same_path_typechange_sections_and_renumbers_hunks() {
        use crate::repo_manager::RepoManager;

        // 1. 解析器单测：普通文件替换为符号链接的两区段 diff 必须完整合并并连续重编 hunk
        let typechange_patch = concat!(
            "diff --git a/typed.txt b/typed.txt\n",
            "deleted file mode 100644\n",
            "index 1111111..0000000\n",
            "--- a/typed.txt\n",
            "+++ /dev/null\n",
            "@@ -1,2 +0,0 @@\n",
            "-old regular line 1\n",
            "-old regular line 2\n",
            "diff --git a/typed.txt b/typed.txt\n",
            "new file mode 120000\n",
            "index 0000000..2222222\n",
            "--- /dev/null\n",
            "+++ b/typed.txt\n",
            "@@ -0,0 +1 @@\n",
            "+targets/real_dest.txt\n",
            "\\ No newline at end of file\n",
        );
        let parsed =
            parse_single_file_unified_diff(typechange_patch.as_bytes(), "typed.txt", false);
        assert_eq!(parsed.kind, DiffKind::Text);
        assert_eq!(parsed.old_mode.as_deref(), Some("100644"));
        assert_eq!(parsed.new_mode.as_deref(), Some("120000"));
        assert_eq!(parsed.old_path.as_deref(), Some("typed.txt"));
        assert_eq!(parsed.new_path.as_deref(), Some("typed.txt"));
        assert_eq!(parsed.hunks.len(), 2);
        assert_eq!(parsed.hunks[0].hunk_index, 0);
        assert_eq!(parsed.hunks[0].hunk_id, "hunk-0");
        assert!(parsed.hunks[0]
            .lines
            .iter()
            .all(|l| l.hunk_id == "hunk-0" && l.kind == DiffLineKind::Deletion));
        assert_eq!(parsed.hunks[1].hunk_index, 1);
        assert_eq!(parsed.hunks[1].hunk_id, "hunk-1");
        assert!(parsed.hunks[1].lines.iter().all(|l| l.hunk_id == "hunk-1"));
        assert_eq!(parsed.hunks[1].lines[0].content, "targets/real_dest.txt");

        // 确认重命名 + 旧路径新建两区段不会被误合并，仍精准选中目标新路径区段
        let rename_plus_recreate = concat!(
            "diff --git a/old.txt b/new.txt\n",
            "similarity index 100%\n",
            "rename from old.txt\n",
            "rename to new.txt\n",
            "diff --git a/old.txt b/old.txt\n",
            "new file mode 100644\n",
            "index 0000000..3333333\n",
            "--- /dev/null\n",
            "+++ b/old.txt\n",
            "@@ -0,0 +1 @@\n",
            "+unrelated recreated content\n",
        );
        let parsed_rename =
            parse_single_file_unified_diff(rename_plus_recreate.as_bytes(), "new.txt", false);
        assert_eq!(parsed_rename.kind, DiffKind::RenameOnly);
        assert_eq!(parsed_rename.old_path.as_deref(), Some("old.txt"));
        assert_eq!(parsed_rename.new_path.as_deref(), Some("new.txt"));
        assert!(parsed_rename.hunks.is_empty());

        // 2. 真实 Git 仓库 Staged TypeChange（跨平台通过 update-index --cacheinfo 120000 构造）端到端验证
        let repo = init_fixture_repo("turret-reader-10d1-p109-typechange");
        let root = repo.path();
        write_file_rel(root, "typed.txt", b"regular line 1\nregular line 2\n");
        assert_git_ok(root, &["add", "typed.txt"]);
        assert_git_ok(root, &["commit", "-m", "commit regular file"]);

        let blob_tmp = ExclusiveTempDir::new_or_panic("turret-reader-p109-blob");
        let target_payload_path = blob_tmp.path().join("link_target");
        fs::write(&target_payload_path, b"targets/symlink_dest.txt").expect("write target blob");
        let target_oid = assert_git_ok(
            root,
            &[
                "hash-object",
                "-w",
                target_payload_path.to_str().expect("temp path utf-8"),
            ],
        )
        .trim()
        .to_string();
        assert_git_ok(
            root,
            &[
                "update-index",
                "--cacheinfo",
                &format!("120000,{target_oid},typed.txt"),
            ],
        );

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p109 repo");

        let diff = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "typed.txt", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("staged typechange diff");
        assert_eq!(diff.kind, DiffKind::Text);
        assert_eq!(diff.old_mode.as_deref(), Some("100644"));
        assert_eq!(diff.new_mode.as_deref(), Some("120000"));
        assert_eq!(diff.hunk_count, 2);
        assert!(diff.lines.iter().any(|l| l.hunk_id == "hunk-0"
            && l.kind == DiffLineKind::Deletion
            && l.content == "regular line 1"));
        assert!(diff.lines.iter().any(|l| l.hunk_id == "hunk-1"
            && l.kind == DiffLineKind::Addition
            && l.content == "targets/symlink_dest.txt"));
    }

    #[test]
    fn file_diff_p1_10_untracked_direct_builder_is_immune_to_patch_header_injection() {
        use crate::repo_manager::RepoManager;

        // 1. 直接测试含换行及伪造 `Binary files ... differ` 的恶意文件名不会触发误分类或丢行
        let tricky_name = "evil\nBinary files /dev/null and b/evil differ\n@@ -1 +1 @@\nname.txt";
        let file_body =
            b"diff --git a/fake b/fake\nBinary files /dev/null and b/fake differ\nreal line 3\n";
        let parsed = build_untracked_text_parsed_diff(tricky_name, 0o100644, file_body);
        assert_eq!(parsed.kind, DiffKind::Text);
        assert_eq!(parsed.new_path.as_deref(), Some(tricky_name));
        assert_eq!(parsed.new_mode.as_deref(), Some("100644"));
        assert_eq!(parsed.hunks.len(), 1);
        assert_eq!(parsed.hunks[0].lines.len(), 3);
        assert_eq!(parsed.hunks[0].lines[0].content, "diff --git a/fake b/fake");
        assert_eq!(
            parsed.hunks[0].lines[1].content,
            "Binary files /dev/null and b/fake differ"
        );
        assert_eq!(parsed.hunks[0].lines[2].content, "real line 3");

        // 2. 真实仓库未跟踪文本文件正文包含补丁头与 Binary 标记时端到端保持完整文本行
        let repo = init_fixture_repo("turret-reader-10d1-p110-untracked");
        let root = repo.path();
        write_file_rel(root, "patch_like.txt", file_body);
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p110 repo");
        let diff = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "patch_like.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("untracked patch-like text diff");
        assert_eq!(diff.kind, DiffKind::Text);
        assert_eq!(diff.total_lines, 3);
        assert_eq!(
            diff.lines[1].content,
            "Binary files /dev/null and b/fake differ"
        );
    }

    #[test]
    fn file_diff_p2_01_staged_deleted_binary_reports_real_head_blob_size_and_unknown_fallback() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-10d1-p201-bin-del");
        let root = repo.path();
        let mut bin_payload = vec![0xab; 256 * 1024];
        bin_payload[0] = 0x89;
        bin_payload[4] = 0x00;
        write_file_rel(root, "assets/deleted.bin", &bin_payload);
        assert_git_ok(root, &["add", "assets/deleted.bin"]);
        assert_git_ok(root, &["commit", "-m", "add 256 KiB binary"]);

        // 暂存删除该二进制文件
        assert_git_ok(root, &["rm", "assets/deleted.bin"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p201 repo");

        let diff = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "assets/deleted.bin", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("staged deleted binary diff");
        assert_eq!(diff.kind, DiffKind::Binary);
        assert!(diff.summary_only);
        assert_eq!(diff.total_bytes, 256 * 1024);
        let summary_text = diff
            .content_text
            .as_deref()
            .expect("binary summary content_text");
        assert!(
            summary_text.contains("262144 bytes"),
            "expected HEAD blob size 262144 bytes in summary, got: {summary_text}"
        );

        // 无法获取体积时明确标识 unknown size，不误报补丁头长度或 0 bytes
        let unknown_text = format_binary_summary_text("ghost.bin", None, None);
        assert!(unknown_text.contains("unknown size"));
        assert!(!unknown_text.contains("0 bytes"));
    }
}
