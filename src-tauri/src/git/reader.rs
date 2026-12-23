//! Git 纯只读扫描引擎：工作区/暂存区两列状态解析、Index 只读指纹、固定快照与原始 Diff（含 LFS / Filter 精准只读兜底）

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock};
use std::task::Poll;
use std::time::{Duration, UNIX_EPOCH};

use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::watch;

use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState, ProcessRunner};
use crate::git::state;
use crate::ipc::{
    sanitize_diagnostic, validate_commit_diff_request, validate_history_request,
    AmendBaselineRequest, AmendBaselineResponse, AppError, CommitDetailRequest,
    CommitDetailResponse, CommitFileEntry, CommitHistoryCursor, CommitHistoryPage,
    CommitHistoryRequest, CommitParentSummary, CommitSummaryEntry, DiffBasis, DiffChunkSlice,
    DiffKind, DiffLine, DiffLineKind, DiffRequest, DiffResponse, DiffTruncatedReason,
    FileChangeStatus, FileStatusEntry, HeadKind, ImageDiffMetadata, ImageSideMetadata,
    ListRefsRequest, RefAheadBehind, RefEntry, RefKind, RefTreeSnapshot, RepoOperationKind,
    RepoSnapshot, MAX_JS_SAFE_INT,
};
use crate::platform::{self, AuthMode, ExclusiveTempDir, GitRawPath, PathResolutionMode};
use crate::repo_manager::{RepoHandle, RepoSessionToken};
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

/// 图片预览与元数据解析单侧字节硬上限（10 MiB）
pub const MAX_IMAGE_PREVIEW_BYTES: u64 = 10 * 1024 * 1024;

/// 图片解码内存预算硬上限（防止小体积压缩炸弹触发巨量 RGBA 解码分配）
pub const MAX_IMAGE_DECODE_DIMENSION: u32 = 16_384;
pub const MAX_IMAGE_DECODE_PIXELS: u64 = 64_000_000;
pub const MAX_IMAGE_DECODE_RGBA_BYTES: u64 = 256 * 1024 * 1024;
const MAX_ICO_DIRECTORY_ENTRIES: usize = 64;
const MAX_GIF_FRAMES: usize = 1_024;

/// SVG 安全审计与线性复杂度保护硬上限
const MAX_SVG_ENTITY_SCAN_WINDOW: usize = 64;
const MAX_SVG_ELEMENTS: usize = 20_000;
const MAX_SVG_ATTRIBUTES: usize = 80_000;
const MAX_SVG_STYLE_BLOCKS: usize = 256;
const MAX_SVG_STYLE_TOTAL_BYTES: usize = 512 * 1024;
const MAX_SVG_AUDIT_BYTES: usize = 4 * 1024 * 1024;

/// 超大对象受控子进程树终止宽限与退出确认窗口
const PROCESS_TERM_GRACE: Duration = Duration::from_millis(200);
const POST_KILL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(500);

/// 超限图片仅嗅探魔数与头部尺寸时的有界前缀大小（64 KiB）
const IMAGE_HEADER_SNIFF_BYTES: usize = 64 * 1024;

/// 超限图片流式计算完整指纹时的硬读取上限（256 MiB），防止极端恶意巨型对象导致长时间阻塞
const MAX_OVERSIZED_IMAGE_HASH_BYTES: u64 = 256 * 1024 * 1024;

/// 进程级安全图片预览缓存的共享字节预算、共享对象上限与独立租约上限
const MAX_IMAGE_PREVIEW_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_IMAGE_PREVIEW_ENTRIES: usize = 64;
const MAX_IMAGE_PREVIEW_LEASES: usize = 256;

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
    pub common_dir_path: String,
    pub is_linked_worktree: bool,
    pub index_version: u64,
    pub head_kind: HeadKind,
    pub head_oid: Option<String>,
    pub index_fingerprint: IndexFingerprint,
    pub files: Vec<FileStatusEntry>,
    pub entries: Vec<FixedIndexEntry>,
    pub snapshot_id: String,
    canonical_worktree_root: PathBuf,
    canonical_git_dir: PathBuf,
    canonical_common_dir: PathBuf,
}

impl FixedIndexSnapshot {
    /// 返回快照捕获时冻结的规范仓库身份绑定（复核期绝不再对预期路径调用 `canonicalize`，杜绝双漂移）
    fn frozen_repo_binding(&self) -> GitRepoBinding {
        let worktree_root = if !self.canonical_worktree_root.as_os_str().is_empty()
            && self.canonical_worktree_root.to_string_lossy() == self.worktree_path
        {
            self.canonical_worktree_root.clone()
        } else {
            PathBuf::from(&self.worktree_path)
        };
        let git_dir = if !self.canonical_git_dir.as_os_str().is_empty()
            && self.canonical_git_dir.to_string_lossy() == self.git_dir_path
        {
            self.canonical_git_dir.clone()
        } else {
            PathBuf::from(&self.git_dir_path)
        };
        let common_dir = if !self.canonical_common_dir.as_os_str().is_empty()
            && self.canonical_common_dir.to_string_lossy() == self.common_dir_path
        {
            self.canonical_common_dir.clone()
        } else {
            PathBuf::from(&self.common_dir_path)
        };
        GitRepoBinding {
            worktree_root,
            git_dir,
            common_dir,
            is_linked_worktree: self.is_linked_worktree,
        }
    }

    /// 返回快照捕获时冻结的规范 `(worktree_root, git_dir, common_dir, is_linked_worktree)` 身份元组
    pub fn frozen_canonical_identity(&self) -> (&Path, &Path, &Path, bool) {
        (
            &self.canonical_worktree_root,
            &self.canonical_git_dir,
            &self.canonical_common_dir,
            self.is_linked_worktree,
        )
    }
}

/// 由 `RepoHandle` 或首次打开阶段冻结的预期规范仓库身份（跨 `repo_manager` 与 `reader` 共享，绝不重解析预期值）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrozenRepoIdentity {
    pub worktree_root: PathBuf,
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub is_linked_worktree: bool,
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
/// - 包含任意控制字符（如 `\t`、`\n`、`\r`）或修剪后为空（如纯空格文件名 `" "`）的合法 UTF-8 路径，
///   以及非 UTF-8 原始字节序列统一编码为 `gitraw:<hex>`，确保通过冻结 IPC 的 `validate_required_token` 校验并 100% 无损往返；
/// - 其余字面以 `gitraw:` 开头的合法 UTF-8 路径转义为 `gitraw:lit:<原串>`（由于 `l` 非十六进制字符，二者 100% 永不碰撞）。
pub fn encode_repo_path_bytes(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    match std::str::from_utf8(raw) {
        Ok(utf8) => {
            if utf8.trim().is_empty() || utf8.chars().any(char::is_control) {
                let raw_path = GitRawPath::from_bytes(raw);
                format!("{RAW_PATH_HEX_PREFIX}{}", raw_path.raw_bytes_hex)
            } else if utf8.starts_with(RAW_PATH_HEX_PREFIX) {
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
    scan_repo_snapshot_with_expected_identity(
        repo_id,
        worktree_path,
        None,
        state_version,
        index_version,
        env_state,
        cancel,
    )
    .await
}

/// 绑定已冻结预期规范身份执行纯只读仓库扫描：扫描前后均比对冻结身份，且在最后一次异步读取完成后复核实时身份
pub(crate) async fn scan_repo_snapshot_with_expected_identity(
    repo_id: &str,
    worktree_path: &Path,
    expected_identity: Option<&FrozenRepoIdentity>,
    state_version: u64,
    index_version: u64,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RepoScanResult, AppError> {
    scan_repo_snapshot_with_expected_identity_and_envs(
        repo_id,
        worktree_path,
        expected_identity,
        state_version,
        index_version,
        env_state,
        &[],
        cancel,
    )
    .await
}

/// 绑定已冻结预期规范身份与受控隔离环境变量覆盖执行纯只读仓库扫描（透传 `HOME`/`XDG_CONFIG_HOME`/`GIT_CONFIG_*` 避免读取宿主配置）
#[allow(clippy::too_many_arguments)]
pub(crate) async fn scan_repo_snapshot_with_expected_identity_and_envs(
    repo_id: &str,
    worktree_path: &Path,
    expected_identity: Option<&FrozenRepoIdentity>,
    state_version: u64,
    index_version: u64,
    env_state: &EnvFixState,
    extra_envs: &[(OsString, OsString)],
    cancel: Option<&CancellationToken>,
) -> Result<RepoScanResult, AppError> {
    check_cancelled(cancel, "Repository scan cancelled")?;

    let expected_binding_opt = expected_identity.map(GitRepoBinding::from_frozen);
    if let Some(expected_binding) = expected_binding_opt.as_ref() {
        verify_live_binding_matches_async(
            worktree_path,
            expected_binding,
            Some(repo_id),
            Some(index_version),
        )
        .await?;
    }

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(extra_envs.to_vec());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        check_cancelled(cancel, "Repository scan cancelled")?;
        let scan_start_seq = NEXT_SCAN_WORKTREE_SEQ.fetch_add(1, Ordering::SeqCst);

        // 1. 扫描前边界：采集规范仓库身份、HEAD、流程状态与 Index 指纹
        let (before_paths, before_anchor) =
            probe_consistency_anchor(&runner, worktree_path, cancel).await?;
        let before_binding = GitRepoBinding::from_anchor(&before_anchor);
        if let Some(expected_binding) = expected_binding_opt.as_ref() {
            if &before_binding != expected_binding {
                let (latest_state, latest_index) =
                    resolve_stale_versions_for_repo_hint(Some(repo_id), Some(index_version));
                return Err(AppError::stale_state(
                    format!(
                        "Repository identity drifted before scan at '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                        worktree_path.display(),
                        expected_binding.worktree_root.display(),
                        expected_binding.git_dir.display(),
                        expected_binding.common_dir.display(),
                        expected_binding.is_linked_worktree,
                        before_binding.worktree_root.display(),
                        before_binding.git_dir.display(),
                        before_binding.common_dir.display(),
                        before_binding.is_linked_worktree,
                    ),
                    None,
                    latest_state,
                    latest_index,
                ));
            }
        }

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
            &before_binding,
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
            &before_binding,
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
        if let Some(expected_binding) = expected_binding_opt.as_ref() {
            let after_binding = GitRepoBinding::from_anchor(&after_anchor);
            if &after_binding != expected_binding {
                let (latest_state, latest_index) =
                    resolve_stale_versions_for_repo_hint(Some(repo_id), Some(index_version));
                return Err(AppError::stale_state(
                    format!(
                        "Repository identity drifted during scan at '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                        worktree_path.display(),
                        expected_binding.worktree_root.display(),
                        expected_binding.git_dir.display(),
                        expected_binding.common_dir.display(),
                        expected_binding.is_linked_worktree,
                        after_binding.worktree_root.display(),
                        after_binding.git_dir.display(),
                        after_binding.common_dir.display(),
                        after_binding.is_linked_worktree,
                    ),
                    None,
                    latest_state,
                    latest_index,
                ));
            }
        }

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

        // 6. 在最后一次异步读取（含 probe_head_state_readonly）全部完成后再次复核实时规范身份
        let final_expected_binding = expected_binding_opt.as_ref().unwrap_or(&before_binding);
        verify_live_binding_matches_async(
            worktree_path,
            final_expected_binding,
            Some(repo_id),
            Some(index_version),
        )
        .await?;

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
        let common_dir_str = after_anchor
            .canonical_common_dir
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
            common_dir_path: common_dir_str,
            is_linked_worktree: after_anchor.is_linked_worktree,
            index_version,
            head_kind: after_anchor.head_kind,
            head_oid: after_anchor.head_oid,
            index_fingerprint: after_anchor.index_fingerprint.clone(),
            files: parsed.files,
            entries: fixed_entries,
            snapshot_id,
            canonical_worktree_root: after_anchor.canonical_worktree_root.clone(),
            canonical_git_dir: after_anchor.canonical_git_dir.clone(),
            canonical_common_dir: after_anchor.canonical_common_dir.clone(),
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
    let (paths, binding) = tokio::task::spawn_blocking(move || {
        let paths = state::resolve_git_paths(&wt_owned)?;
        let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root")?;
        let canon_git = canonicalize_path(&paths.git_dir, "git_dir")?;
        let canon_common = canonicalize_path(&paths.common_dir, "common_dir")?;
        let binding = GitRepoBinding {
            worktree_root: canon_wt,
            git_dir: canon_git,
            common_dir: canon_common,
            is_linked_worktree: paths.is_linked_worktree,
        };
        Ok::<_, AppError>((paths, binding))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining git path resolution: {err}"))
    })??;

    let validated = match repo_path {
        Some(path_str) => Some(validate_and_resolve_repo_path(
            &binding.worktree_root,
            path_str,
        )?),
        None => None,
    };

    let runner = ProcessRunner::new(env_state.clone());

    let output = read_raw_diff_resolved(
        &runner,
        &paths,
        &binding,
        basis,
        repo_path,
        validated.as_ref(),
        head_kind,
        cancel,
    )
    .await?;

    // 读取完成后复核工作区 `.git` 解析出的规范仓库身份未发生漂移
    verify_live_binding_matches_async(worktree_path, &binding, None, None).await?;

    Ok(output)
}

/// 基于不可变 `FixedIndexSnapshot` 读取精确原快照原始差异（使用冻结的规范 `(worktree_root, git_dir, common_dir)` 身份，外部改写 Index 时重构原对象差异，仓库身份漂移时明确返回 `StaleState`）
pub async fn read_raw_diff_for_fixed_snapshot(
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    read_raw_diff_for_fixed_snapshot_internal(
        fixed, basis, repo_path, env_state, cancel, None, None,
    )
    .await
}

/// 绑定 `RepoHandle` 打开时冻结的规范 `(worktree_root, git_dir, common_dir)` 身份读取固定快照原始差异
pub async fn read_raw_diff_for_handle_fixed_snapshot(
    handle: &RepoHandle,
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    if fixed.repo_id != handle.repo_id() {
        return Err(make_stale_state_error(
            handle,
            format!(
                "FixedIndexSnapshot repo_id '{}' does not match RepoHandle '{}'",
                fixed.repo_id,
                handle.repo_id()
            ),
        ));
    }
    let handle_binding = GitRepoBinding::from_handle(handle);
    let fixed_binding = fixed.frozen_repo_binding();
    if fixed_binding != handle_binding {
        return Err(make_stale_state_error(
            handle,
            format!(
                "FixedIndexSnapshot '{}' canonical identity does not match RepoHandle '{}'",
                fixed.snapshot_id,
                handle.repo_id()
            ),
        ));
    }
    read_raw_diff_for_fixed_snapshot_internal(
        fixed,
        basis,
        repo_path,
        env_state,
        cancel,
        Some(handle_binding),
        None,
    )
    .await
}

/// 测试钩子类型：允许在最后一次异步读取完成与最终身份复核之间注入确定性并发变更
type PostReadHook = Box<dyn FnOnce() + Send>;

async fn read_raw_diff_for_fixed_snapshot_internal(
    fixed: &FixedIndexSnapshot,
    basis: RawDiffBasis,
    repo_path: Option<&str>,
    env_state: &EnvFixState,
    cancel: Option<&CancellationToken>,
    expected_override: Option<GitRepoBinding>,
    mut after_read_hook: Option<PostReadHook>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot raw diff cancelled")?;

    // P1-01：始终以打开/捕获快照时冻结的规范 `(worktree_root, git_dir, common_dir, is_linked_worktree)` 为预期值，
    // 绝不再次对预期路径执行 `fs::canonicalize` 以防目录/符号链接整体切换造成双漂移漏检。
    let expected_binding = expected_override.unwrap_or_else(|| fixed.frozen_repo_binding());
    let worktree_path = expected_binding.worktree_root.clone();

    let wt_owned = worktree_path.clone();
    let snapshot_id_owned = fixed.snapshot_id.clone();
    let repo_id_for_check = fixed.repo_id.clone();
    let fixed_index_version = fixed.index_version;
    let (paths, binding, current_index_fp) = tokio::task::spawn_blocking(move || {
        let (latest_state, latest_index) = resolve_stale_versions_for_repo_hint(
            Some(&repo_id_for_check),
            Some(fixed_index_version),
        );
        let make_drift =
            |detail: String| AppError::stale_state(detail, None, latest_state, latest_index);
        let paths = state::resolve_git_paths(&wt_owned).map_err(|err| {
            make_drift(format!(
                "Repository identity drifted or became unavailable for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root").map_err(|err| {
            make_drift(format!(
                "Worktree root identity drifted for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        let canon_git = canonicalize_path(&paths.git_dir, "git_dir").map_err(|err| {
            make_drift(format!(
                "Git dir identity drifted for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        let canon_common = canonicalize_path(&paths.common_dir, "common_dir").map_err(|err| {
            make_drift(format!(
                "Git common_dir identity drifted for fixed snapshot '{snapshot_id_owned}': {}",
                err.message
            ))
        })?;
        if canon_wt != expected_binding.worktree_root
            || canon_git != expected_binding.git_dir
            || canon_common != expected_binding.common_dir
            || paths.is_linked_worktree != expected_binding.is_linked_worktree
        {
            return Err(make_drift(format!(
                "Repository identity drifted from fixed snapshot '{snapshot_id_owned}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
                expected_binding.worktree_root.display(),
                expected_binding.git_dir.display(),
                expected_binding.common_dir.display(),
                expected_binding.is_linked_worktree,
                canon_wt.display(),
                canon_git.display(),
                canon_common.display(),
                paths.is_linked_worktree,
            )));
        }
        let current_fp = compute_index_fingerprint(&expected_binding.git_dir)?;
        Ok::<_, AppError>((paths, expected_binding, current_fp))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining fixed snapshot repository check: {err}"
        ))
    })??;

    let validated = match repo_path {
        Some(path_str) => Some(validate_and_resolve_repo_path(
            &binding.worktree_root,
            path_str,
        )?),
        None => None,
    };

    let runner = ProcessRunner::new(env_state.clone());
    let index_unchanged = current_index_fp.content_equals(&fixed.index_fingerprint);

    match basis {
        RawDiffBasis::Staged => {
            let (cur_head_kind, _cur_branch, cur_head_oid) =
                match probe_head_state_readonly(&runner, &paths, &binding, cancel).await {
                    Ok(head) => head,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };
            let head_unchanged = cur_head_kind == fixed.head_kind && cur_head_oid == fixed.head_oid;

            if index_unchanged && head_unchanged {
                let output = match read_raw_diff_resolved(
                    &runner,
                    &paths,
                    &binding,
                    RawDiffBasis::Staged,
                    repo_path,
                    validated.as_ref(),
                    fixed.head_kind,
                    cancel,
                )
                .await
                {
                    Ok(out) => out,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };

                // 先完成全部后置异步一致性读取（Index 指纹与 HEAD 探针），若期间被改写则转入固定不可变对象重构
                let git_dir_after = binding.git_dir.clone();
                let after_fp = match tokio::task::spawn_blocking(move || {
                    compute_index_fingerprint(&git_dir_after)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining post-diff index fingerprint: {err}"
                    ))
                })? {
                    Ok(fp) => fp,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };
                let (after_head_kind, _after_branch, after_head_oid) =
                    match probe_head_state_readonly(&runner, &paths, &binding, cancel).await {
                        Ok(head) => head,
                        Err(err) => {
                            verify_live_binding_matches_async(
                                &worktree_path,
                                &binding,
                                Some(&fixed.repo_id),
                                Some(fixed.index_version),
                            )
                            .await?;
                            return Err(err);
                        }
                    };

                if after_fp.content_equals(&fixed.index_fingerprint)
                    && after_head_kind == fixed.head_kind
                    && after_head_oid == fixed.head_oid
                {
                    if let Some(hook) = after_read_hook.take() {
                        tokio::task::spawn_blocking(hook).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining fixed snapshot post-read test hook: {err}"
                            ))
                        })?;
                    }

                    // P1-01：在最后一次异步读取（含 Index 指纹与 HEAD 复核）全部完成后执行实时规范身份复核
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;

                    return Ok(output);
                }
            }

            // Index 或 HEAD 已被外部改写：严格基于不可变 `fixed.head_oid` 与 `fixed.entries` 重构原快照 Staged Diff
            let output = match reconstruct_fixed_staged_diff(
                &runner,
                &binding,
                fixed,
                repo_path,
                validated.as_ref(),
                cancel,
            )
            .await
            {
                Ok(out) => out,
                Err(err) => {
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;
                    return Err(err);
                }
            };

            if let Some(hook) = after_read_hook.take() {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining fixed snapshot post-read test hook: {err}"
                    ))
                })?;
            }

            // P1-01：固定快照重构及全部异步读取完成后执行最终实时规范身份复核
            verify_live_binding_matches_async(
                &worktree_path,
                &binding,
                Some(&fixed.repo_id),
                Some(fixed.index_version),
            )
            .await?;

            Ok(output)
        }
        RawDiffBasis::Unstaged => {
            if index_unchanged {
                let output = match read_raw_diff_resolved(
                    &runner,
                    &paths,
                    &binding,
                    RawDiffBasis::Unstaged,
                    repo_path,
                    validated.as_ref(),
                    fixed.head_kind,
                    cancel,
                )
                .await
                {
                    Ok(out) => out,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };

                // 先完成最后一次异步读取（Index 指纹复核），确认未变更后再执行最终实时规范身份复核
                let git_dir_after = binding.git_dir.clone();
                let after_fp = match tokio::task::spawn_blocking(move || {
                    compute_index_fingerprint(&git_dir_after)
                })
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining post-diff index fingerprint: {err}"
                    ))
                })? {
                    Ok(fp) => fp,
                    Err(err) => {
                        verify_live_binding_matches_async(
                            &worktree_path,
                            &binding,
                            Some(&fixed.repo_id),
                            Some(fixed.index_version),
                        )
                        .await?;
                        return Err(err);
                    }
                };
                if after_fp.content_equals(&fixed.index_fingerprint) {
                    if let Some(hook) = after_read_hook.take() {
                        tokio::task::spawn_blocking(hook).await.map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining fixed snapshot post-read test hook: {err}"
                            ))
                        })?;
                    }

                    // P1-01：在最后一次异步读取全部完成后执行实时规范身份复核
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;

                    return Ok(output);
                }
            }

            // 外部已改写 Index：全仓无法保证一致性返回 StaleState；单路径基于固定 blob_oid 与工作区只读对比
            let Some(valid_target) = validated.as_ref() else {
                let (latest_state, latest_index) = resolve_stale_versions_for_repo_hint(
                    Some(&fixed.repo_id),
                    Some(fixed.index_version),
                );
                return Err(AppError::stale_state(
                    format!(
                        "Git index changed after fixed snapshot '{}' was captured; whole-repo unstaged diff cannot be served consistently",
                        fixed.snapshot_id
                    ),
                    None,
                    latest_state,
                    latest_index,
                ));
            };

            let output = match reconstruct_fixed_single_unstaged_diff(
                &runner,
                &paths,
                &binding,
                fixed,
                repo_path.expect("validated implies repo_path is Some"),
                valid_target,
                cancel,
            )
            .await
            {
                Ok(out) => out,
                Err(err) => {
                    verify_live_binding_matches_async(
                        &worktree_path,
                        &binding,
                        Some(&fixed.repo_id),
                        Some(fixed.index_version),
                    )
                    .await?;
                    return Err(err);
                }
            };

            if let Some(hook) = after_read_hook.take() {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining fixed snapshot post-read test hook: {err}"
                    ))
                })?;
            }

            // P1-01：固定快照单路径读取及全部异步读取完成后执行最终实时规范身份复核
            verify_live_binding_matches_async(
                &worktree_path,
                &binding,
                Some(&fixed.repo_id),
                Some(fixed.index_version),
            )
            .await?;

            Ok(output)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn read_raw_diff_resolved(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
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
            let is_tracked =
                is_path_tracked_in_index(runner, binding, &valid_target.os_path_spec, cancel)
                    .await?;
            if !is_tracked {
                return read_untracked_file_raw_diff(
                    runner,
                    paths,
                    binding,
                    repo_path.expect("validated implies repo_path is Some"),
                    valid_target,
                    cancel,
                )
                .await;
            }
        }
    }

    // 先按 Staged/Unstaged 分离语义发现属性过滤驱动（绝不修改工作区或 Index）
    let mut detected_filters =
        discover_attributes_filters(runner, paths, binding, basis, path_spec_os, cancel).await?;

    let empty_tree_oid = select_empty_tree_oid(&paths.git_dir, &paths.common_dir);
    let diff_args = build_raw_diff_args(basis, head_kind, empty_tree_oid, path_spec_os);

    let recovered = run_readonly_git_with_filter_recovery(
        runner,
        paths,
        binding,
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
        binding,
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
    binding: &GitRepoBinding,
    fixed: &FixedIndexSnapshot,
    repo_path: Option<&str>,
    validated: Option<&ValidatedRepoPath>,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Fixed snapshot staged diff cancelled")?;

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
                    binding,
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
                binding,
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
                    read_git_blob_prefix_if_small(runner, binding, &idx_blob.oid, cancel).await?
                {
                    detected_lfs_pointer |=
                        contains_subslice(&head_peek, LFS_POINTER_VERSION_PREFIX);
                }
            }
        }
    } else {
        let head_tree = match fixed.head_oid.as_deref() {
            Some(head_oid) => {
                read_head_tree_entries(runner, binding, head_oid, None, cancel).await?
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
                binding,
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
    binding: &GitRepoBinding,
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
            binding,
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

    let left_bytes =
        read_git_blob_by_oid_for_fixed_snapshot(runner, binding, &entry.blob_oid, cancel).await?;

    let wt_root_owned = binding.worktree_root.clone();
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
            // RES-R1-P1-11：启动任何配置读取或只读 Git 子进程前拦截 FIFO/socket/设备等特殊配置文件，防止内核阻塞拖垮重扫或关仓
            for special_candidate in [
                canon_common.join("config"),
                canon_git.join("config"),
                canon_git.join("config.worktree"),
            ] {
                if let Err(msg) =
                    crate::platform::reject_special_non_regular_entry(&special_candidate)
                {
                    return Err(AppError::io_error(msg));
                }
            }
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

    let binding = GitRepoBinding {
        worktree_root: canon_wt.clone(),
        git_dir: canon_git.clone(),
        common_dir: canon_common.clone(),
        is_linked_worktree: paths.is_linked_worktree,
    };

    let (head_kind, head_branch, head_oid) =
        probe_head_state_readonly(runner, &paths, &binding, cancel).await?;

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
    binding: &GitRepoBinding,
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
                binding,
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
    binding: &GitRepoBinding,
    invalid_placeholder_without_backend: bool,
    cancel: Option<&CancellationToken>,
) -> Result<(HeadKind, Option<String>, Option<String>), AppError> {
    let worktree_root = &binding.worktree_root;
    let sym_args = [
        OsString::from("symbolic-ref"),
        OsString::from("-q"),
        OsString::from("HEAD"),
    ];
    let sym_out = run_readonly_git(
        runner,
        binding,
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
        binding,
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
    let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&dir.join("config")) else {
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

/// 已确认的规范仓库身份绑定（用于将只读 Git 子进程显式锁定至 `GIT_DIR` / `GIT_WORK_TREE` / `GIT_COMMON_DIR`）
#[derive(Debug, Clone, PartialEq, Eq)]
struct GitRepoBinding {
    worktree_root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    is_linked_worktree: bool,
}

impl GitRepoBinding {
    fn from_handle(handle: &RepoHandle) -> Self {
        Self {
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: handle.is_linked_worktree(),
        }
    }

    fn from_anchor(anchor: &RepoConsistencyAnchor) -> Self {
        Self {
            worktree_root: anchor.canonical_worktree_root.clone(),
            git_dir: anchor.canonical_git_dir.clone(),
            common_dir: anchor.canonical_common_dir.clone(),
            is_linked_worktree: anchor.is_linked_worktree,
        }
    }

    fn from_frozen(frozen: &FrozenRepoIdentity) -> Self {
        Self {
            worktree_root: frozen.worktree_root.clone(),
            git_dir: frozen.git_dir.clone(),
            common_dir: frozen.common_dir.clone(),
            is_linked_worktree: frozen.is_linked_worktree,
        }
    }
}

/// 为 Git CLI 环境变量准备跨平台路径（在 Windows 下剥离 `\\?\` 扩展前缀，避免 Git 路径匹配异常）
fn path_for_git_env(path: &Path) -> OsString {
    if platform::current_platform() == platform::PlatformTarget::Windows {
        if let Some(text) = path.to_str() {
            if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
                return OsString::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = text.strip_prefix(r"\\?\") {
                let bytes = rest.as_bytes();
                if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                    return OsString::from(rest);
                }
            }
        }
    }
    path.as_os_str().to_os_string()
}

/// 构造显式绑定仓库规范身份（`GIT_DIR` / `GIT_WORK_TREE` / 适用时 `GIT_COMMON_DIR`）并清理外部干扰 `GIT_*` 的只读 Git 命令
fn build_readonly_git_command(
    runner: &ProcessRunner,
    cwd: &Path,
    binding: Option<&GitRepoBinding>,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
) -> std::process::Command {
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
        Some(cwd),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    if let Some(repo_binding) = binding {
        cmd.env("GIT_DIR", path_for_git_env(&repo_binding.git_dir));
        cmd.env(
            "GIT_WORK_TREE",
            path_for_git_env(&repo_binding.worktree_root),
        );
        if repo_binding.common_dir != repo_binding.git_dir {
            cmd.env("GIT_COMMON_DIR", path_for_git_env(&repo_binding.common_dir));
        } else {
            cmd.env_remove("GIT_COMMON_DIR");
        }
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    cmd
}

/// 组装显式绑定仓库规范身份并带全套防写入与防颜色污染参数的只读 Git 子进程并异步执行
async fn run_readonly_git(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        extra_global_args,
        subcommand_args,
    );
    runner.run_command(cmd, cancel, Some(timeout)).await
}

/// 在排他临时目录内执行无仓库上下文的只读 Git 命令（仅供 `git diff --no-index` 使用，不绑定仓库 `GIT_DIR`）
async fn run_readonly_git_no_repo(
    runner: &ProcessRunner,
    cwd: &Path,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let cmd = build_readonly_git_command(runner, cwd, None, extra_global_args, subcommand_args);
    runner.run_command(cmd, cancel, Some(timeout)).await
}

fn resolve_stale_versions_for_repo_hint(
    repo_id_hint: Option<&str>,
    fallback_index_version: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    if let Some(repo_id) = repo_id_hint {
        if let Ok(handle) = crate::repo_manager::RepoManager::shared().get_handle(repo_id) {
            let (s, i) = handle.current_versions();
            return (Some(s), Some(i));
        }
    }
    (None, fallback_index_version)
}

/// 同步核验当前工作区 `.git` 解析得到的规范仓库身份是否仍与预期 `GitRepoBinding` 完全一致
fn verify_live_binding_matches_sync(
    worktree_path: &Path,
    expected: &GitRepoBinding,
    repo_id_hint: Option<&str>,
    fallback_index_version: Option<u64>,
) -> Result<(), AppError> {
    let (latest_state, latest_index) =
        resolve_stale_versions_for_repo_hint(repo_id_hint, fallback_index_version);
    let make_drift =
        |detail: String| AppError::stale_state(detail, None, latest_state, latest_index);

    let paths = state::resolve_git_paths(worktree_path).map_err(|err| {
        make_drift(format!(
            "Repository identity drifted or became unavailable at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;
    let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root").map_err(|err| {
        make_drift(format!(
            "Worktree root identity drifted at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;
    let canon_git = canonicalize_path(&paths.git_dir, "git_dir").map_err(|err| {
        make_drift(format!(
            "Git dir identity drifted at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;
    let canon_common = canonicalize_path(&paths.common_dir, "common_dir").map_err(|err| {
        make_drift(format!(
            "Git common_dir identity drifted at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;

    if canon_wt != expected.worktree_root
        || canon_git != expected.git_dir
        || canon_common != expected.common_dir
        || paths.is_linked_worktree != expected.is_linked_worktree
    {
        return Err(make_drift(format!(
            "Repository identity drifted during readonly snapshot read at '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
            worktree_path.display(),
            expected.worktree_root.display(),
            expected.git_dir.display(),
            expected.common_dir.display(),
            expected.is_linked_worktree,
            canon_wt.display(),
            canon_git.display(),
            canon_common.display(),
            paths.is_linked_worktree,
        )));
    }

    Ok(())
}

async fn verify_live_binding_matches_async(
    worktree_path: &Path,
    expected: &GitRepoBinding,
    repo_id_hint: Option<&str>,
    fallback_index_version: Option<u64>,
) -> Result<(), AppError> {
    let wt = worktree_path.to_path_buf();
    let exp = expected.clone();
    let repo_id = repo_id_hint.map(ToString::to_string);
    tokio::task::spawn_blocking(move || {
        verify_live_binding_matches_sync(&wt, &exp, repo_id.as_deref(), fallback_index_version)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining post-read repository identity verification: {err}"
        ))
    })?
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
    // 检查叶节点自身若为工作区符号链接，不得指向工作区根之外
    ensure_leaf_not_escaping_symlink(canonical_worktree_root, &rel_path)?;

    let os_path_spec = rel_path.as_os_str().to_os_string();
    Ok(ValidatedRepoPath {
        raw_bytes,
        rel_path,
        os_path_spec,
    })
}

/// 纯词法路径归一化（用于判断悬空符号链接目标是否逃逸出工作区根目录）
fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else {
                    out.push("..");
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
                normal_depth += 1;
            }
        }
    }
    out
}

/// 校验目标路径末端若为工作区符号链接，不得指向工作区根目录之外（拒绝绝对越界与相对 `..` 逃逸）
fn ensure_leaf_not_escaping_symlink(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<(), AppError> {
    let full_path = canonical_worktree_root.join(rel_path);
    let Ok(meta) = fs::symlink_metadata(&full_path) else {
        return Ok(());
    };
    if !meta.file_type().is_symlink() {
        return Ok(());
    }

    let link_target = fs::read_link(&full_path).map_err(|err| {
        AppError::invalid_input(format!(
            "Failed to inspect symbolic link target for '{}': {err}",
            rel_path.display()
        ))
    })?;

    // 目标存在时以真实 OS canonicalize 为准；目标悬空时以词法解析路径判定是否逃出工作区
    let stays_inside = match fs::canonicalize(&full_path) {
        Ok(canon_target) => canon_target.starts_with(canonical_worktree_root),
        Err(_) => {
            let resolved_lexical = if link_target.is_absolute() {
                normalize_lexical_path(&link_target)
            } else {
                let base_dir = full_path.parent().unwrap_or(canonical_worktree_root);
                normalize_lexical_path(&base_dir.join(&link_target))
            };
            let canon_root_lexical = normalize_lexical_path(canonical_worktree_root);
            resolved_lexical.starts_with(canonical_worktree_root)
                || resolved_lexical.starts_with(&canon_root_lexical)
        }
    };

    if !stays_inside {
        return Err(AppError::invalid_input(format!(
            "Symbolic link '{}' points outside repository worktree root",
            rel_path.display()
        )));
    }

    Ok(())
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

/// 经逐级符号链接核验与打开后元数据身份复核的安全工作区普通文件句柄（P1-01：纯标准库跨平台防 TOCTOU）
struct SafeOpenedWorktreeFile {
    file: fs::File,
    canonical_path: PathBuf,
    opened_meta: fs::Metadata,
    mode: u32,
}

/// 比较两次 `fs::Metadata` 是否仍指向同一普通文件身份（类型、大小、只读标志与修改时间一致）
fn metadata_identity_matches(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && !a.file_type().is_symlink()
        && !b.file_type().is_symlink()
        && a.len() == b.len()
        && a.permissions().readonly() == b.permissions().readonly()
        && a.modified().ok() == b.modified().ok()
}

/// 逐级校验工作区相对路径的父目录与叶节点（严禁穿越符号链接目录或逃逸出工作区根目录）
fn verify_worktree_path_chain(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    reject_symlink_as_error: bool,
) -> Result<Option<(PathBuf, fs::Metadata, PathBuf)>, AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return Err(AppError::invalid_input("Repository path cannot be empty"));
    }

    let mut cursor = canonical_worktree_root.to_path_buf();
    for seg in &components[..components.len() - 1] {
        cursor.push(seg);
        let dir_meta = match fs::symlink_metadata(&cursor) {
            Ok(m) => m,
            Err(err)
                if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::NotADirectory =>
            {
                return Ok(None);
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to inspect worktree parent directory {}: {err}",
                    cursor.display()
                )));
            }
        };
        if dir_meta.file_type().is_symlink() {
            return Err(AppError::invalid_input(
                "Repository path traverses a symbolic link directory",
            ));
        }
        if !dir_meta.is_dir() {
            return Err(AppError::invalid_input(
                "Repository path parent segment is not a directory",
            ));
        }
        let canon_dir = fs::canonicalize(&cursor).map_err(|err| {
            AppError::io_error(format!(
                "Failed to canonicalize worktree parent directory {}: {err}",
                cursor.display()
            ))
        })?;
        if !canon_dir.starts_with(canonical_worktree_root) {
            return Err(AppError::invalid_input(
                "Repository path escapes worktree root",
            ));
        }
    }

    ensure_leaf_not_escaping_symlink(canonical_worktree_root, rel_path)?;
    cursor.push(components[components.len() - 1]);

    let leaf_meta = match fs::symlink_metadata(&cursor) {
        Ok(m) => m,
        Err(err) if err.kind() == ErrorKind::NotFound || err.kind() == ErrorKind::NotADirectory => {
            return Ok(None);
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to inspect worktree file {}: {err}",
                cursor.display()
            )));
        }
    };

    if leaf_meta.file_type().is_symlink() {
        if reject_symlink_as_error {
            return Err(AppError::invalid_input(format!(
                "Refusing to follow symbolic link for worktree file: {}",
                rel_path.display()
            )));
        }
        return Ok(None);
    }
    if !leaf_meta.is_file() {
        if reject_symlink_as_error {
            return Err(AppError::invalid_input(format!(
                "Target path is not a regular worktree file: {}",
                rel_path.display()
            )));
        }
        return Ok(None);
    }

    let canonical_file = fs::canonicalize(&cursor).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree file {}: {err}",
            cursor.display()
        ))
    })?;
    if !canonical_file.starts_with(canonical_worktree_root) {
        return Err(AppError::invalid_input(
            "Target file escapes repository worktree root",
        ));
    }

    Ok(Some((cursor, leaf_meta, canonical_file)))
}

/// 安全打开工作区普通文件并在打开后核验描述符元数据与路径归属，缩小并检测符号链接替换 TOCTOU 窗口（P1-01）
fn open_regular_worktree_file_safely(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    reject_symlink_as_error: bool,
) -> Result<Option<SafeOpenedWorktreeFile>, AppError> {
    let Some((full_path, meta_before, canonical_before)) =
        verify_worktree_path_chain(canonical_worktree_root, rel_path, reject_symlink_as_error)?
    else {
        return Ok(None);
    };

    let file = match fs::File::open(&full_path) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Err(AppError::stale_state(
                format!(
                    "Worktree file '{}' disappeared while opening; refresh repository snapshot",
                    rel_path.display()
                ),
                None,
                None,
                None,
            ));
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to open worktree file {}: {err}",
                full_path.display()
            )));
        }
    };

    let fd_meta = file.metadata().map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect opened worktree file descriptor {}: {err}",
            full_path.display()
        ))
    })?;
    if fd_meta.file_type().is_symlink() || !fd_meta.is_file() {
        return Err(AppError::invalid_input(format!(
            "Opened worktree target '{}' is not a regular file",
            rel_path.display()
        )));
    }

    // 打开后再次逐级校验父目录、叶节点符号链接与规范归属，并与已打开描述符元数据比对
    let Some((_, meta_after, canonical_after)) =
        verify_worktree_path_chain(canonical_worktree_root, rel_path, true)?
    else {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' changed or disappeared immediately after opening",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    };

    if canonical_after != canonical_before
        || !metadata_identity_matches(&fd_meta, &meta_before)
        || !metadata_identity_matches(&fd_meta, &meta_after)
    {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' changed concurrently while opening; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    }

    let mode = if platform::is_executable_file(&canonical_after) {
        0o100755
    } else {
        0o100644
    };

    Ok(Some(SafeOpenedWorktreeFile {
        file,
        canonical_path: canonical_after,
        opened_meta: fd_meta,
        mode,
    }))
}

/// 在文件字节读取完成后复核已打开描述符与工作区规范路径未发生符号链接替换或内容漂移（P1-01）
fn verify_opened_worktree_file_identity(
    file: &fs::File,
    canonical_worktree_root: &Path,
    rel_path: &Path,
    expected_canonical: &Path,
    expected_meta: &fs::Metadata,
) -> Result<(), AppError> {
    let fd_meta_post = file.metadata().map_err(|err| {
        AppError::io_error(format!(
            "Failed to re-verify opened worktree file descriptor {}: {err}",
            expected_canonical.display()
        ))
    })?;
    if !metadata_identity_matches(&fd_meta_post, expected_meta) {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' changed while reading; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    }

    let Some((_, meta_now, canonical_now)) =
        verify_worktree_path_chain(canonical_worktree_root, rel_path, true)?
    else {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' was removed while reading; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
    };

    if canonical_now != expected_canonical || !metadata_identity_matches(&fd_meta_post, &meta_now) {
        return Err(AppError::stale_state(
            format!(
                "Worktree file '{}' was replaced while reading; refresh repository snapshot",
                rel_path.display()
            ),
            None,
            None,
            None,
        ));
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
    binding: &GitRepoBinding,
    path_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("--error-unmatch"),
        OsString::from("--"),
        path_spec.to_os_string(),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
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
            binding.worktree_root.display()
        ),
        None,
    ))
}

enum WorktreeFileForDiff {
    Missing,
    Regular { mode: u32, bytes: Vec<u8> },
}

/// 安全只读读取工作区仓内普通文件（拒绝符号链接、非普通文件、越界路径与超限体积；读取前后核验描述符身份防 TOCTOU）
fn read_worktree_file_for_diff(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<WorktreeFileForDiff, AppError> {
    let Some(opened) = open_regular_worktree_file_safely(canonical_worktree_root, rel_path, true)?
    else {
        return Ok(WorktreeFileForDiff::Missing);
    };

    let file_len = opened.opened_meta.len();
    if file_len > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "File exceeds maximum readonly diff size limit ({file_len} bytes > {MAX_READONLY_DIFF_FILE_BYTES} bytes)"
        )));
    }

    let mut bytes = Vec::with_capacity(file_len.min(64 * 1024) as usize);
    let mut limited = opened.file.take(MAX_READONLY_DIFF_FILE_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read worktree file {}: {err}",
            opened.canonical_path.display()
        ))
    })?;
    if (bytes.len() as u64) > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "File grew beyond maximum readonly diff size limit ({MAX_READONLY_DIFF_FILE_BYTES} bytes)"
        )));
    }

    let file_after = limited.into_inner();
    verify_opened_worktree_file_identity(
        &file_after,
        canonical_worktree_root,
        rel_path,
        &opened.canonical_path,
        &opened.opened_meta,
    )?;

    Ok(WorktreeFileForDiff::Regular {
        mode: opened.mode,
        bytes,
    })
}

/// 为未跟踪文件生成空侧 `/dev/null` 到工作区普通文件的只读 unified diff（区分空文件、二进制文件与读取失败）
async fn read_untracked_file_raw_diff(
    runner: &ProcessRunner,
    paths: &state::RepoGitPaths,
    binding: &GitRepoBinding,
    repo_path: &str,
    valid_target: &ValidatedRepoPath,
    cancel: Option<&CancellationToken>,
) -> Result<RawDiffOutput, AppError> {
    check_cancelled(cancel, "Untracked file raw diff cancelled")?;

    let detected_filters = discover_attributes_filters(
        runner,
        paths,
        binding,
        RawDiffBasis::Unstaged,
        Some(valid_target.os_path_spec.as_os_str()),
        cancel,
    )
    .await?;

    let wt_owned = binding.worktree_root.clone();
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
    binding: &GitRepoBinding,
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

    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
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
    binding: &GitRepoBinding,
    blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<u8>, AppError> {
    let size = read_git_object_size(runner, binding, blob_oid, cancel)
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
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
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
    binding: &GitRepoBinding,
    oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<u64>, AppError> {
    read_git_object_size_os(runner, binding, OsStr::new(oid), cancel).await
}

/// 纯只读查询对象或 `HEAD:<path>` 规范的字节大小（独立参数 + `--no-optional-locks`，对象不存在时返回 `Ok(None)`）
async fn read_git_object_size_os(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    object_spec: &OsStr,
    cancel: Option<&CancellationToken>,
) -> Result<Option<u64>, AppError> {
    let args = [
        OsString::from("cat-file"),
        OsString::from("-s"),
        object_spec.to_os_string(),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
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

/// 严格读取已知存在 Git 对象的字节大小（用于树/Index 条目已确认存在但对象读取失败时返回结构化错误，绝不降级为缺侧）
async fn read_git_object_size_strict(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    side_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<u64, AppError> {
    let args = [
        OsString::from("cat-file"),
        OsString::from("-s"),
        OsString::from(blob_oid),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Git object size check cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::git_error(
            format!(
                "Failed to read size of {side_label} Git object '{blob_oid}': {}",
                output.sanitized_stderr()
            ),
            output.status_code,
            Some(output.sanitized_stderr()),
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
            "exitCode": output.status_code,
            "stderr": output.sanitized_stderr(),
        })));
    }
    let text = std::str::from_utf8(trim_ascii_bytes(&output.stdout)).map_err(|_| {
        AppError::git_error(
            format!("Malformed non-UTF-8 size output for {side_label} Git object '{blob_oid}'"),
            output.status_code,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
        }))
    })?;
    text.parse::<u64>().map_err(|_| {
        AppError::git_error(
            format!("Unparseable size '{text}' for {side_label} Git object '{blob_oid}'"),
            output.status_code,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
        }))
    })
}

/// 若对象大小不超过 LFS 指针最大体积（1024 字节），只读读取对象内容用于 LFS 指针识别
async fn read_git_blob_prefix_if_small(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    cancel: Option<&CancellationToken>,
) -> Result<Option<Vec<u8>>, AppError> {
    let Some(size) = read_git_object_size(runner, binding, blob_oid, cancel).await? else {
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
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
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
    binding: &GitRepoBinding,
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
                read_git_blob_by_oid_for_fixed_snapshot(runner, binding, &r.oid, cancel).await?;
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
                read_git_blob_by_oid_for_fixed_snapshot(runner, binding, &l.oid, cancel).await?;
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
                read_git_blob_by_oid_for_fixed_snapshot(runner, binding, &l.oid, cancel).await?;
            let right_bytes =
                read_git_blob_by_oid_for_fixed_snapshot(runner, binding, &r.oid, cancel).await?;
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
    let output = run_readonly_git_no_repo(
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
    let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&dir.join("config")) else {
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
    binding: &GitRepoBinding,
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
            binding,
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
            collect_staged_index_gitattributes_filters(runner, binding, cancel).await?;
        filters.extend(index_attr_filters);
        return Ok(filters.into_iter().collect());
    }

    // Unstaged 文件兜底：严格拒绝符号链接与非普通文件、校验规范路径位于根内、限制单文件 256 KiB 并支持取消
    let wt_clone = binding.worktree_root.clone();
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
    binding: &GitRepoBinding,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("ls-files"),
        OsString::from("-s"),
        OsString::from("-z"),
    ];
    let output =
        run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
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

        let Some(size) = read_git_object_size(runner, binding, &entry.blob_oid, cancel).await?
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
            binding,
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
    binding: &GitRepoBinding,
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
        binding,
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
        if let Ok(bytes) = crate::platform::read_regular_file_nonblocking(&cfg) {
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
    binding: &GitRepoBinding,
    subcommand_args: &[OsString],
    initial_attr_filters: &[String],
    path_spec: Option<&OsStr>,
    basis: RawDiffBasis,
    cancel: Option<&CancellationToken>,
    timeout: Duration,
    cmd_label: &str,
) -> Result<FilterRecoveredOutput, AppError> {
    let canonical_worktree_root = &binding.worktree_root;
    let first_output =
        run_readonly_git(runner, binding, &[], subcommand_args, cancel, timeout).await?;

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

    let configs = collect_all_filter_configs(runner, paths, binding, cancel).await;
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
            if let Ok(found) =
                discover_attributes_filters(runner, paths, binding, basis, path_spec, cancel).await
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
                binding,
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
            binding,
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
    binding: &GitRepoBinding,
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
            binding,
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
    binding: &GitRepoBinding,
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
            let ls_out =
                run_readonly_git(runner, binding, &[], &ls_args, cancel, READONLY_GIT_TIMEOUT)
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
            let Some(blob_head) =
                read_git_blob_prefix_if_small(runner, binding, &stage0.blob_oid, cancel).await?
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
            let wt_root = binding.worktree_root.clone();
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

/// 缓存后的单侧图片快照（数据与句柄解耦：不预签发全局句柄，按消费方请求独立签发租约）
#[derive(Clone)]
struct CachedImageSide {
    metadata: ImageSideMetadata,
    preview_blob: Option<Arc<ImagePreviewBlob>>,
}

/// 缓存后的单文件结构化 Diff 载荷形态
enum CachedFileDiffPayload {
    Binary {
        summary_text: String,
    },
    Image {
        old_side: Option<CachedImageSide>,
        new_side: Option<CachedImageSide>,
        diagnostic_text: Option<String>,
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

/// 异步复核实时工作区 `.git` 解析得到的规范仓库身份是否仍与 `RepoHandle` 完全一致（漂移时携带最新版本返回 `StaleState`）
async fn verify_live_repo_paths_match_handle_async(
    handle: &RepoHandle,
    repo_id: &str,
) -> Result<(), AppError> {
    let expected_wt = handle.worktree_root().to_path_buf();
    let expected_git = handle.git_dir().to_path_buf();
    let expected_common = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let repo_id_owned = repo_id.to_string();
    let versions = handle.current_versions();
    tokio::task::spawn_blocking(move || {
        verify_live_repo_paths_match_handle_sync(
            &expected_wt,
            &expected_git,
            &expected_common,
            expected_linked,
            &repo_id_owned,
            versions,
        )
        .map(|_| ())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining post-read handle repository identity check: {err}"
        ))
    })?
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
    binding: &GitRepoBinding,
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
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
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
                binding.worktree_root.display()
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
    probe_and_verify_live_source_anchor_internal(ctx, None).await
}

async fn probe_and_verify_live_source_anchor_internal(
    ctx: &LiveAnchorProbeCtx<'_>,
    after_async_reads_hook: Option<PostReadHook>,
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

    // 构造已核验的实时规范仓库绑定，确保后续只读 Git 子进程显式锁定 GIT_DIR / GIT_WORK_TREE
    let live_binding = GitRepoBinding {
        worktree_root: canon_wt.clone(),
        git_dir: canon_git.clone(),
        common_dir: canon_common.clone(),
        is_linked_worktree: live_paths.is_linked_worktree,
    };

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
        match probe_head_state_readonly(ctx.runner, &live_paths, &live_binding, None).await {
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
            let live_sigs = match probe_live_staged_index_entries(
                ctx.runner,
                &live_binding,
                &ctx.validated.os_path_spec,
                ctx.canonical_repo_path,
            )
            .await
            {
                Ok(sigs) => sigs,
                Err(err) => {
                    verify_live_repo_paths_match_handle_async(ctx.handle, &ctx.snapshot.repo_id)
                        .await?;
                    return Err(err);
                }
            };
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

    if let Some(hook) = after_async_reads_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("Failed joining post-anchor-read test hook: {err}"))
        })?;
    }

    // P1-01：在全部异步读取（HEAD 探针与 Staged Index 条目读取）完成后，再次按冻结的 RepoHandle 规范身份执行实时复核
    verify_live_repo_paths_match_handle_async(ctx.handle, &ctx.snapshot.repo_id).await?;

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
    read_file_diff_with_env_internal(handle, request, env_state, None).await
}

/// 统一校验 Diff 请求携带的 `(state_version, index_version)` 是否与当前权威快照一致（Staged / Unstaged / Commit 共用）
fn validate_diff_request_versions(
    handle: &RepoHandle,
    snapshot: &RepoSnapshot,
    cur_state: u64,
    cur_index: u64,
    request: &DiffRequest,
) -> Result<(), AppError> {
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
    Ok(())
}

/// 统一校验 `RepoHandle` 当前打开会话令牌仍有效且未被关闭或被新会话代次取代（P1-07）
fn verify_active_repo_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    context_label: &str,
) -> Result<(), AppError> {
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository session '{}' (generation={}) has been closed or superseded during {context_label}",
                handle.repo_id(),
                session_token.session_generation(),
            ),
        ));
    }
    Ok(())
}

async fn read_file_diff_with_env_internal(
    handle: &RepoHandle,
    request: DiffRequest,
    env_state: &EnvFixState,
    mut after_last_async_read_hook: Option<PostReadHook>,
) -> Result<DiffResponse, AppError> {
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "diff read")?;

    let snapshot = handle.latest_snapshot();
    let fixed = handle.latest_fixed_index_snapshot();
    let (cur_state, cur_index) = handle.current_versions();

    if request.repo_id.trim().is_empty() || request.repo_id != snapshot.repo_id {
        return Err(AppError::invalid_input(format!(
            "Repository id mismatch: requested '{}', handle has '{}'",
            request.repo_id, snapshot.repo_id
        )));
    }

    // Commit 基准先执行冻结参数契约校验（缺失 commitOid 等参数错误返回 InvalidInput）
    if request.basis == DiffBasis::Commit {
        validate_commit_diff_request(&request)?;
    }

    // 先做纯内存词法安全校验与 `.git` 管理目录阻断，提前拦截空路径、绝对路径、盘符前缀、`..` 穿越与 `.git/`
    let (raw_syntax_bytes, rel_path) = validate_repo_path_syntax(&request.repo_path)?;
    ensure_not_git_admin_path(&raw_syntax_bytes)?;

    if request.hunk_index.is_none() && request.chunk_index.is_some_and(|ci| ci > 0) {
        return Err(AppError::invalid_input(
            "chunk_index requires hunk_index to be specified when non-zero",
        ));
    }

    // P1-13：Staged / Unstaged / Commit 统一复用版本一致性校验，严禁在版本校验前分流
    validate_diff_request_versions(handle, &snapshot, cur_state, cur_index, &request)?;

    if request.basis == DiffBasis::Commit {
        return read_commit_file_diff_with_env_internal(
            handle,
            &session_token,
            &snapshot,
            &fixed,
            request,
            raw_syntax_bytes,
            rel_path,
            env_state,
            after_last_async_read_hook,
        )
        .await;
    }

    let raw_basis = match request.basis {
        DiffBasis::Staged => RawDiffBasis::Staged,
        DiffBasis::Unstaged => RawDiffBasis::Unstaged,
        DiffBasis::Commit => unreachable!("Commit basis handled above"),
    };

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

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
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

    // P1-08：命中同来源缓存时复用解析产物与共享图片字节，并在所有校验通过后为本次消费签发独立租约句柄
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
        let mut response = build_response_from_cached(&cached, &snapshot, &request, handle).await?;
        if needs_post_disk_recheck {
            let (_after_paths, after_anchor) = probe_and_verify_live_source_anchor_internal(
                &anchor_probe_ctx,
                after_last_async_read_hook.take(),
            )
            .await?;
            if after_anchor != before_anchor {
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Target source changed while reading diff chunk for '{}'",
                        request.repo_path
                    ),
                ));
            }
        } else {
            if let Some(hook) = after_last_async_read_hook.take() {
                tokio::task::spawn_blocking(hook).await.map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining cached diff post-read test hook: {err}"
                    ))
                })?;
            }
            // 即使命中内存缓存也在返回前按冻结规范身份复核工作区 `.git`，防止目录/指针漂移后继续返回旧仓数据
            verify_live_repo_paths_match_handle_async(handle, &snapshot.repo_id).await?;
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
        verify_active_repo_session(handle, &session_token, "cached diff read")?;
        // 所有来源、版本与活跃会话复核全部通过后，为本次消费方签发独立图片预览租约（P1-07 / P1-08）
        attach_fresh_image_preview_leases(
            &cached,
            handle,
            &session_token,
            &snapshot,
            &mut response,
        );
        verify_active_repo_session(handle, &session_token, "cached diff read")?;
        return Ok(response);
    }

    // 缓存未命中：按分支构造结构化 Diff（未跟踪文件先按扩展名+魔数双重校验识别图片，再回落直构文本/二进制）
    let built_cached = if raw_basis == RawDiffBasis::Unstaged && is_snapshot_untracked {
        let maybe_ext_fmt = detect_image_format_by_extension_bytes(&validated.raw_bytes);
        let maybe_image_cached = if let Some(expected_fmt) = maybe_ext_fmt {
            let wt_owned = before_anchor.canonical_worktree_root.clone();
            let rel_owned = validated.rel_path.clone();
            let snapshot_cloned = snapshot.clone();
            let request_cloned = request.clone();
            let canonical_repo_path_cloned = canonical_repo_path.clone();
            let display_path_cloned = display_path.clone();
            let anchor_cloned = before_anchor.clone();
            let target_git_path_cloned = target_git_path.clone();
            tokio::task::spawn_blocking(move || -> Result<Option<CachedFileDiff>, AppError> {
                let Some((mode, source)) = read_worktree_image_source(&wt_owned, &rel_owned)?
                else {
                    return Ok(None);
                };
                let mode_str = format!("{mode:06o}");
                Ok(try_build_cached_image_diff(ImageDiffBuildInput {
                    snapshot: &snapshot_cloned,
                    request: &request_cloned,
                    canonical_repo_path: canonical_repo_path_cloned,
                    display_path: display_path_cloned,
                    source_anchor: anchor_cloned,
                    expected_format: expected_fmt,
                    old_source: None,
                    new_source: Some(source),
                    old_mode: None,
                    new_mode: Some(mode_str),
                    old_path: None,
                    new_path: Some(target_git_path_cloned),
                }))
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining untracked image read/audit task: {err}"
                ))
            })??
        } else {
            None
        };

        if let Some(image_cached) = maybe_image_cached {
            image_cached
        } else {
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
        }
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
        let repo_binding = GitRepoBinding::from_handle(handle);
        let fetch_ctx = TrackedDiffFetchCtx {
            runner: &runner,
            paths: &paths,
            binding: &repo_binding,
            snapshot: &snapshot,
            validated: &validated,
            canonical_repo_path: &canonical_repo_path,
        };

        // P1-06 / P1-09 / P1-10：在完整拉取文本 git diff 前，先执行极轻量 `--raw -z`（不含 `-w`，保留原始路径字节、mode 与原始 blob OID）
        let raw_entries = fetch_tracked_raw_diff_entries(&fetch_ctx, raw_basis).await?;
        let matching_raw_entries: Vec<&TrackedRawDiffEntry> = raw_entries
            .iter()
            .filter(|entry| {
                entry.new_encoded_path == canonical_repo_path
                    || entry.old_encoded_path == canonical_repo_path
            })
            .collect();

        // 若快照认定目标文件在工作区未修改，而实时 Unstaged `--raw` 非空，说明工作区已被外部修改
        let snapshot_worktree_unmodified = snapshot_entry
            .is_none_or(|entry| entry.worktree_status == FileChangeStatus::Unmodified);
        if raw_basis == RawDiffBasis::Unstaged
            && snapshot_worktree_unmodified
            && !matching_raw_entries.is_empty()
        {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Tracked file '{}' was modified externally in worktree after snapshot was captured",
                    request.repo_path
                ),
            ));
        }

        // 仅当匹配单条普通文件记录（排除 TypeChange 双区段与 symlink/submodule 特殊 mode）时，启用前置图片与纯元数据分流（P1-06）
        let single_raw_entry = if matching_raw_entries.len() == 1 {
            let entry = matching_raw_entries[0];
            if entry.status_code != b'T'
                && !is_non_regular_mode_pair(entry.old_mode.as_deref(), entry.new_mode.as_deref())
            {
                Some(entry)
            } else {
                None
            }
        } else {
            None
        };

        let mut pre_resolved_cached: Option<CachedFileDiff> = None;
        let mut unfiltered_content_changed_cache: Option<bool> = None;

        if let Some(raw_entry) = single_raw_entry {
            let mode_changed = raw_entry.old_mode.is_some()
                && raw_entry.new_mode.is_some()
                && raw_entry.old_mode != raw_entry.new_mode;
            let path_changed = raw_entry.status_code == b'R'
                && raw_entry.old_path_bytes != raw_entry.new_path_bytes;
            let candidate_img_fmt = detect_image_format_by_extension_bytes(&validated.raw_bytes)
                .or_else(|| detect_image_format_by_extension_bytes(&raw_entry.old_path_bytes));

            // P1-07：对所有普通文件（文本/图片/二进制），只要发生改名、权限变更或命中候选图片格式，
            // 均先基于未过滤原始 OID/字节核对内容是否真正变化：
            // - 同 blob 纯改名或“同时改名 + chmod”复合纯元数据 -> RenameOnly（同时保留双侧路径与双侧 Mode，不误入空文本或二进制，不伪造文本 patch）；
            // - 同 blob 仅改权限 -> ModeOnly；
            // - 内容确实变化且为候选图片 -> 有界流式读取双侧并审计。
            if mode_changed || path_changed || candidate_img_fmt.is_some() {
                let content_changed =
                    check_raw_entry_content_changed_unfiltered(&fetch_ctx, raw_basis, raw_entry)
                        .await?;
                unfiltered_content_changed_cache = Some(content_changed);

                if !content_changed && path_changed {
                    let rename_or_compound = ParsedUnifiedDiff {
                        kind: DiffKind::RenameOnly,
                        old_mode: raw_entry.old_mode.clone(),
                        new_mode: raw_entry.new_mode.clone(),
                        old_path: Some(format_git_diff_path(&raw_entry.old_path_bytes)),
                        new_path: Some(format_git_diff_path(&raw_entry.new_path_bytes)),
                        hunks: Vec::new(),
                        binary_notice: None,
                    };
                    pre_resolved_cached = Some(build_cached_from_parsed(
                        &snapshot,
                        &request,
                        canonical_repo_path.clone(),
                        display_path.clone(),
                        before_anchor.clone(),
                        rename_or_compound,
                        None,
                        DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                    ));
                } else if !content_changed && mode_changed {
                    let meta_path = Some(format_git_diff_path(&raw_entry.new_path_bytes));
                    let mode_only = ParsedUnifiedDiff {
                        kind: DiffKind::ModeOnly,
                        old_mode: raw_entry.old_mode.clone(),
                        new_mode: raw_entry.new_mode.clone(),
                        old_path: meta_path.clone(),
                        new_path: meta_path,
                        hunks: Vec::new(),
                        binary_notice: None,
                    };
                    pre_resolved_cached = Some(build_cached_from_parsed(
                        &snapshot,
                        &request,
                        canonical_repo_path.clone(),
                        display_path.clone(),
                        before_anchor.clone(),
                        mode_only,
                        None,
                        DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                    ));
                } else if content_changed {
                    if let Some(expected_fmt) = candidate_img_fmt {
                        // P1-06：确认存在内容变更的候选图片，直接在完整文本 diff 前按有界流式方式读取双侧并评估
                        let image_ctx = TrackedImageReadCtx {
                            runner: &runner,
                            binding: &repo_binding,
                            snapshot: &snapshot,
                            fixed: &fixed,
                            validated: &validated,
                            canonical_repo_path: &canonical_repo_path,
                            snapshot_entry,
                            raw_entry: Some(raw_entry),
                            basis: raw_basis,
                        };
                        let (old_source, new_source) = read_tracked_image_sides(&image_ctx).await?;
                        let old_path_meta = if raw_entry.status_code == b'A' {
                            None
                        } else {
                            Some(format_git_diff_path(&raw_entry.old_path_bytes))
                        };
                        let new_path_meta = if raw_entry.status_code == b'D' {
                            None
                        } else {
                            Some(format_git_diff_path(&raw_entry.new_path_bytes))
                        };

                        let snapshot_cloned = snapshot.clone();
                        let request_cloned = request.clone();
                        let canonical_repo_path_cloned = canonical_repo_path.clone();
                        let display_path_cloned = display_path.clone();
                        let anchor_cloned = before_anchor.clone();
                        let old_mode_cloned = raw_entry.old_mode.clone();
                        let new_mode_cloned = raw_entry.new_mode.clone();

                        pre_resolved_cached = tokio::task::spawn_blocking(move || {
                            try_build_cached_image_diff(ImageDiffBuildInput {
                                snapshot: &snapshot_cloned,
                                request: &request_cloned,
                                canonical_repo_path: canonical_repo_path_cloned,
                                display_path: display_path_cloned,
                                source_anchor: anchor_cloned,
                                expected_format: expected_fmt,
                                old_source,
                                new_source,
                                old_mode: old_mode_cloned,
                                new_mode: new_mode_cloned,
                                old_path: old_path_meta,
                                new_path: new_path_meta,
                            })
                        })
                        .await
                        .map_err(|err| {
                            AppError::internal_error(format!(
                                "Failed joining tracked image audit task: {err}"
                            ))
                        })?;
                    }
                }
            }
        }

        if let Some(resolved) = pre_resolved_cached {
            resolved
        } else {
            let raw_bytes =
                fetch_tracked_file_diff_payload(&fetch_ctx, raw_basis, request.ignore_whitespace)
                    .await?;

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

            let mut parsed = parse_single_file_unified_diff(&raw_bytes, &target_git_path, false);

            // P1-09：忽略空白仅作用于显示层；先核对原始 blob OID 与未过滤内容是否真正一致，
            // 若真实内容存在差异（如混合 Mode/Rename + 缩进空白改动），严禁误归类为 ModeOnly / RenameOnly
            if request.ignore_whitespace
                && matches!(parsed.kind, DiffKind::ModeOnly | DiffKind::RenameOnly)
            {
                let content_actually_changed = match unfiltered_content_changed_cache {
                    Some(v) => v,
                    None => match single_raw_entry {
                        Some(raw_entry) => {
                            check_raw_entry_content_changed_unfiltered(
                                &fetch_ctx, raw_basis, raw_entry,
                            )
                            .await?
                        }
                        None => {
                            check_tracked_numstat_changed_unfiltered(&fetch_ctx, raw_basis).await?
                        }
                    },
                };
                if content_actually_changed {
                    parsed.kind = DiffKind::Text;
                }
            }

            // 纯重命名在 Git 输出中不含 mode 行，尽量从 Index 补齐一致的 old_mode / new_mode 元数据
            if parsed.kind == DiffKind::RenameOnly
                && parsed.old_mode.is_none()
                && parsed.new_mode.is_none()
            {
                if let Some(entry) = fixed
                    .entries
                    .iter()
                    .find(|item| item.stage == 0 && item.repo_path == canonical_repo_path)
                {
                    let mode_str = format!("{:06o}", entry.mode);
                    parsed.old_mode = Some(mode_str.clone());
                    parsed.new_mode = Some(mode_str);
                }
            }

            let known_binary_bytes = if parsed.kind == DiffKind::Binary {
                probe_binary_byte_size_readonly(
                    &runner,
                    &repo_binding,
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
        }
    };

    let cached_arc = Arc::new(built_cached);
    let mut response = build_response_from_cached(&cached_arc, &snapshot, &request, handle).await?;

    // P1-05 / P1-01 读后二次实时来源一致性校验 + 最终规范身份复核（严格位于最后一次异步读取之后）+ 内存版本号复核
    let (_after_paths, after_anchor) = probe_and_verify_live_source_anchor_internal(
        &anchor_probe_ctx,
        after_last_async_read_hook.take(),
    )
    .await?;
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
    verify_active_repo_session(handle, &session_token, "diff read")?;

    // 读前读后来源、版本与活跃会话均复核通过后，再绑定会话锚点、写入缓存并签发图片预览租约句柄（P1-07 / P1-08）
    bind_source_anchor(anchor_key, before_anchor);
    insert_cached_file_diff(cache_key, Arc::clone(&cached_arc));
    attach_fresh_image_preview_leases(
        &cached_arc,
        handle,
        &session_token,
        &snapshot,
        &mut response,
    );
    verify_active_repo_session(handle, &session_token, "diff read")?;

    Ok(response)
}

/// 已跟踪单文件结构化 Diff 读取上下文
struct TrackedDiffFetchCtx<'a> {
    runner: &'a ProcessRunner,
    paths: &'a state::RepoGitPaths,
    binding: &'a GitRepoBinding,
    snapshot: &'a RepoSnapshot,
    validated: &'a ValidatedRepoPath,
    canonical_repo_path: &'a str,
}

/// `git diff --raw -z` 解析出的单条原始字节元数据记录（不含正文，完整保留非 UTF-8 路径字节与原始 OID）
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedRawDiffEntry {
    old_mode: Option<String>,
    new_mode: Option<String>,
    old_oid: Option<String>,
    new_oid: Option<String>,
    status_code: u8,
    status_score: Option<u8>,
    old_path_bytes: Vec<u8>,
    new_path_bytes: Vec<u8>,
    old_encoded_path: String,
    new_encoded_path: String,
}

impl TrackedRawDiffEntry {
    fn fingerprint_seed(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(128);
        out.extend_from_slice(b"raw-meta-v1\0");
        out.push(self.status_code);
        out.push(0);
        if let Some(m) = self.old_mode.as_deref() {
            out.extend_from_slice(m.as_bytes());
        }
        out.push(0);
        if let Some(m) = self.new_mode.as_deref() {
            out.extend_from_slice(m.as_bytes());
        }
        out.push(0);
        if let Some(o) = self.old_oid.as_deref() {
            out.extend_from_slice(o.as_bytes());
        }
        out.push(0);
        if let Some(o) = self.new_oid.as_deref() {
            out.extend_from_slice(o.as_bytes());
        }
        out.push(0);
        out.extend_from_slice(&self.old_path_bytes);
        out.push(0);
        out.extend_from_slice(&self.new_path_bytes);
        out
    }
}

fn is_all_zero_oid(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|b| b == b'0')
}

fn normalize_raw_mode(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().all(|b| b == b'0') {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_raw_oid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_all_zero_oid(trimmed) {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// 构造已跟踪单文件查询所需的原始 pathspec 列表与是否开启 `-C` 复制检测
fn collect_tracked_path_specs(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
) -> (Vec<OsString>, bool) {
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
                    if let Ok(validated_old) =
                        validate_and_resolve_repo_path(&ctx.binding.worktree_root, old_path_encoded)
                    {
                        path_specs.push(validated_old.os_path_spec);
                    }
                }
            }
        }
    }
    path_specs.push(ctx.validated.os_path_spec.clone());
    (path_specs, detect_copies)
}

/// 解析 `git diff --raw -z` 输出为无损原始字节记录列表
fn parse_git_diff_raw_z(stdout: &[u8]) -> Vec<TrackedRawDiffEntry> {
    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    let mut entries = Vec::new();
    let mut idx = 0usize;

    while idx < parts.len() {
        let meta_bytes = parts[idx];
        idx += 1;
        if meta_bytes.is_empty() || !meta_bytes.starts_with(b":") {
            continue;
        }
        let Ok(meta_str) = std::str::from_utf8(&meta_bytes[1..]) else {
            continue;
        };
        let mut fields = meta_str.split_ascii_whitespace();
        let (
            Some(old_mode_raw),
            Some(new_mode_raw),
            Some(old_oid_raw),
            Some(new_oid_raw),
            Some(status_raw),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            continue;
        };
        let Some(&status_code) = status_raw.as_bytes().first() else {
            continue;
        };
        let status_score = status_raw
            .get(1..)
            .filter(|s| !s.is_empty())
            .and_then(|s| s.parse::<u8>().ok());

        let (old_path_bytes, new_path_bytes) = if matches!(status_code, b'R' | b'C') {
            if idx + 1 >= parts.len() {
                break;
            }
            let old_p = parts[idx].to_vec();
            let new_p = parts[idx + 1].to_vec();
            idx += 2;
            (old_p, new_p)
        } else {
            if idx >= parts.len() {
                break;
            }
            let p = parts[idx].to_vec();
            idx += 1;
            (p.clone(), p)
        };

        let old_encoded_path = encode_repo_path_bytes(&old_path_bytes);
        let new_encoded_path = encode_repo_path_bytes(&new_path_bytes);
        entries.push(TrackedRawDiffEntry {
            old_mode: normalize_raw_mode(old_mode_raw),
            new_mode: normalize_raw_mode(new_mode_raw),
            old_oid: normalize_raw_oid(old_oid_raw),
            new_oid: normalize_raw_oid(new_oid_raw),
            status_code,
            status_score,
            old_path_bytes,
            new_path_bytes,
            old_encoded_path,
            new_encoded_path,
        });
    }

    entries
}

/// 纯只读执行极轻量 `git diff --raw -z`（无正文差异、不传 `-w`），用于前置图片/纯元数据识别与非 UTF-8 路径保真
async fn fetch_tracked_raw_diff_entries(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
) -> Result<Vec<TrackedRawDiffEntry>, AppError> {
    let detected_filters = discover_attributes_filters(
        ctx.runner,
        ctx.paths,
        ctx.binding,
        basis,
        Some(ctx.validated.os_path_spec.as_os_str()),
        None,
    )
    .await?;
    let (path_specs, detect_copies) = collect_tracked_path_specs(ctx, basis);
    let empty_tree_oid = select_empty_tree_oid(&ctx.paths.git_dir, &ctx.paths.common_dir);

    let mut args = vec![OsString::from("diff")];
    if basis == RawDiffBasis::Staged {
        args.push(OsString::from("--cached"));
    }
    args.push(OsString::from("--raw"));
    args.push(OsString::from("-z"));
    args.push(OsString::from("--no-abbrev"));
    args.push(OsString::from("--no-color"));
    args.push(OsString::from("--no-ext-diff"));
    args.push(OsString::from("--no-textconv"));
    if basis == RawDiffBasis::Staged {
        args.push(OsString::from(if detect_copies { "-C" } else { "-M" }));
        if ctx.snapshot.head_kind == HeadKind::Unborn {
            args.push(OsString::from(empty_tree_oid));
        }
    }
    if !path_specs.is_empty() {
        args.push(OsString::from("--"));
        args.extend(path_specs);
    }

    let recovered = run_readonly_git_with_filter_recovery(
        ctx.runner,
        ctx.paths,
        ctx.binding,
        &args,
        &detected_filters,
        Some(ctx.validated.os_path_spec.as_os_str()),
        basis,
        None,
        READONLY_GIT_TIMEOUT,
        "git diff --raw",
    )
    .await?;

    Ok(parse_git_diff_raw_z(&recovered.output.stdout))
}

/// 通过极轻量无 `-w` 的 `git diff --numstat -z` 判定已跟踪目标的真实内容是否发生变化（绝不受忽略空白影响）
async fn check_tracked_numstat_changed_unfiltered(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
) -> Result<bool, AppError> {
    let detected_filters = discover_attributes_filters(
        ctx.runner,
        ctx.paths,
        ctx.binding,
        basis,
        Some(ctx.validated.os_path_spec.as_os_str()),
        None,
    )
    .await?;
    let (path_specs, detect_copies) = collect_tracked_path_specs(ctx, basis);
    let empty_tree_oid = select_empty_tree_oid(&ctx.paths.git_dir, &ctx.paths.common_dir);

    let mut args = vec![OsString::from("diff")];
    if basis == RawDiffBasis::Staged {
        args.push(OsString::from("--cached"));
    }
    args.push(OsString::from("--numstat"));
    args.push(OsString::from("-z"));
    args.push(OsString::from("--no-color"));
    args.push(OsString::from("--no-ext-diff"));
    args.push(OsString::from("--no-textconv"));
    if basis == RawDiffBasis::Staged {
        args.push(OsString::from(if detect_copies { "-C" } else { "-M" }));
        if ctx.snapshot.head_kind == HeadKind::Unborn {
            args.push(OsString::from(empty_tree_oid));
        }
    }
    if !path_specs.is_empty() {
        args.push(OsString::from("--"));
        args.extend(path_specs);
    }

    let recovered = run_readonly_git_with_filter_recovery(
        ctx.runner,
        ctx.paths,
        ctx.binding,
        &args,
        &detected_filters,
        Some(ctx.validated.os_path_spec.as_os_str()),
        basis,
        None,
        READONLY_GIT_TIMEOUT,
        "git diff --numstat",
    )
    .await?;

    let parts: Vec<&[u8]> = recovered.output.stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < parts.len() {
        let rec = parts[idx];
        idx += 1;
        if rec.is_empty() {
            continue;
        }
        let mut tabs = rec.splitn(3, |&b| b == b'\t');
        let (Some(adds), Some(dels), Some(path_part)) = (tabs.next(), tabs.next(), tabs.next())
        else {
            continue;
        };
        let entry_encoded = if path_part.is_empty() {
            // 重命名/复制格式：`adds\tdels\t\0old\0new\0`
            if idx + 1 >= parts.len() {
                break;
            }
            let new_p = parts[idx + 1];
            idx += 2;
            encode_repo_path_bytes(new_p)
        } else {
            encode_repo_path_bytes(path_part)
        };
        if entry_encoded != ctx.canonical_repo_path {
            continue;
        }
        // 二进制 `-\t-` 或任一增删行数非 0 均说明真实内容存在差异
        if adds == b"-" || dels == b"-" || adds != b"0" || dels != b"0" {
            return Ok(true);
        }
    }

    Ok(false)
}

/// 基于 `--raw -z` 原始 OID（必要时辅以无 `-w` `--numstat`）精准判定文件真实内容是否变化（P1-09）
async fn check_raw_entry_content_changed_unfiltered(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
    raw_entry: &TrackedRawDiffEntry,
) -> Result<bool, AppError> {
    if matches!(raw_entry.status_code, b'A' | b'D') {
        return Ok(true);
    }
    if let (Some(old_oid), Some(new_oid)) =
        (raw_entry.old_oid.as_deref(), raw_entry.new_oid.as_deref())
    {
        return Ok(!old_oid.eq_ignore_ascii_case(new_oid));
    }
    if matches!(raw_entry.status_code, b'R' | b'C')
        && raw_entry.status_score.is_some_and(|s| s < 100)
    {
        return Ok(true);
    }
    // Unstaged 工作区条目 `new_oid` 为全零时，通过无 `-w` 的 `--numstat -z` 精准校验内容是否实际一致
    check_tracked_numstat_changed_unfiltered(ctx, basis).await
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
    old_oid: Option<String>,
    new_oid: Option<String>,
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
        ctx.binding,
        basis,
        Some(ctx.validated.os_path_spec.as_os_str()),
        None,
    )
    .await?;

    let (path_specs, detect_copies) = collect_tracked_path_specs(ctx, basis);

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
        ctx.binding,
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

/// 纯只读直接读取未跟踪工作区普通文件（支持 <=16 MiB 内存直构、16~64 MiB 流式分片建索引、>64 MiB 有界摘要及任意体积二进制摘要；P1-01 打开后与读后身份复核）
fn read_untracked_structured_diff_direct(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<UntrackedDirectOutcome, AppError> {
    let Some(mut opened) =
        open_regular_worktree_file_safely(canonical_worktree_root, rel_path, true)?
    else {
        return Ok(UntrackedDirectOutcome::Missing);
    };

    let mode = opened.mode;
    let file_len = opened.opened_meta.len();
    let canonical_file = opened.canonical_path.clone();

    // 超出 64 MiB：有界嗅探已打开句柄并产出二进制或超大文本摘要，不再二次按路径打开
    if file_len > MAX_OVERSIZED_UNTRACKED_INDEX_BYTES {
        let mut head = [0u8; BINARY_SNIFF_LEN];
        let n = read_up_to(&mut opened.file, &mut head).map_err(|err| {
            AppError::io_error(format!(
                "Failed to sniff oversized untracked file {}: {err}",
                canonical_file.display()
            ))
        })?;
        let bounded_digest = hash_regular_file_bounded(&canonical_file, file_len).ok();
        verify_opened_worktree_file_identity(
            &opened.file,
            canonical_worktree_root,
            rel_path,
            &canonical_file,
            &opened.opened_meta,
        )?;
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

    // 16 MiB ~ 64 MiB：流式恒定内存建索引，支持按片 O(1) 磁盘寻址，并在索引后复核句柄未漂移
    if file_len > MAX_READONLY_DIFF_FILE_BYTES {
        let outcome = index_oversized_untracked_file(&canonical_file, mode, file_len)?;
        verify_opened_worktree_file_identity(
            &opened.file,
            canonical_worktree_root,
            rel_path,
            &canonical_file,
            &opened.opened_meta,
        )?;
        return Ok(outcome);
    }

    let mut bytes = Vec::with_capacity(file_len.min(64 * 1024) as usize);
    let mut limited = opened.file.take(MAX_READONLY_DIFF_FILE_BYTES + 1);
    limited.read_to_end(&mut bytes).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read untracked worktree file {}: {err}",
            canonical_file.display()
        ))
    })?;
    let file_after = limited.into_inner();
    if (bytes.len() as u64) > MAX_READONLY_DIFF_FILE_BYTES {
        // 文件在读取瞬间膨胀超过 16 MiB：转交有界流式索引处理（若继续变化则由读后身份与锚点拦截）
        return index_oversized_untracked_file(
            &canonical_file,
            mode,
            MAX_OVERSIZED_UNTRACKED_INDEX_BYTES,
        );
    }

    verify_opened_worktree_file_identity(
        &file_after,
        canonical_worktree_root,
        rel_path,
        &canonical_file,
        &opened.opened_meta,
    )?;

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
    binding: &GitRepoBinding,
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    validated: &ValidatedRepoPath,
    canonical_repo_path: &str,
    basis: RawDiffBasis,
) -> Option<usize> {
    if basis == RawDiffBasis::Unstaged {
        let wt_owned = binding.worktree_root.clone();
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
                read_git_object_size(runner, binding, &entry.blob_oid, None).await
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
                read_git_object_size_os(runner, binding, &head_spec_os, None).await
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
        old_oid: del_sec.old_oid.or(new_sec.old_oid),
        new_oid: new_sec.new_oid.or(del_sec.new_oid),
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

    let mode_changed = chosen.old_mode.is_some()
        && chosen.new_mode.is_some()
        && chosen.old_mode != chosen.new_mode;
    let path_changed = chosen.is_rename
        && chosen.old_path.is_some()
        && chosen.new_path.is_some()
        && chosen.old_path != chosen.new_path;
    let blob_oids_differ = match (chosen.old_oid.as_deref(), chosen.new_oid.as_deref()) {
        (Some(old_oid), Some(new_oid)) => !old_oid.eq_ignore_ascii_case(new_oid),
        _ => false,
    };

    let kind = if chosen.is_binary {
        chosen.hunks.clear();
        DiffKind::Binary
    } else if !chosen.hunks.is_empty() || blob_oids_differ {
        DiffKind::Text
    } else if path_changed {
        // 同时覆盖纯重命名与“同 blob 同时改名 + chmod”的复合纯元数据（保留双侧路径与双侧 Mode，不伪造文本 patch）
        DiffKind::RenameOnly
    } else if mode_changed {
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
        old_oid: None,
        new_oid: None,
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
                if let Some(oids_tok) = parts.next() {
                    if let Some((left_oid, right_oid)) = oids_tok.split_once("..") {
                        section.old_oid = normalize_raw_oid(left_oid);
                        section.new_oid = normalize_raw_oid(right_oid);
                    }
                }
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
    if let Some(b_quote_start) = header_line.rfind(" \"b/") {
        let candidate = unquote_git_diff_path(&header_line[b_quote_start + 1..]);
        if candidate.strip_prefix("b/") == Some(target_path) {
            return true;
        }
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

/// 解析 `--- ` / `+++ ` 路径（剥离 Unified Diff 尾随原始 `\t` 分隔符与可选时间戳，`/dev/null` 返回 `None`，其余剥离 `a/` / `b/` 前缀并反解 C 转义）
fn parse_minus_plus_path(raw: &str, expected_prefix: &str) -> Option<String> {
    // Git 对含真实制表符的路径必做 C 风格引号转义（`\t` 文本两字节），
    // 因此行内裸原始 `\t`（0x09）必为 Unified Diff 路径/时间戳定界符（含纯空格文件名末尾的 `\t`）
    let path_token = raw.split('\t').next().unwrap_or(raw);
    if path_token == "/dev/null" {
        return None;
    }
    let unquoted = unquote_git_diff_path(path_token);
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

/// 来源指纹输入载荷（区分已跟踪原始 diff 字节、未跟踪文件直接内容哈希与双侧图片元数据）
enum DiffFingerprintPayload {
    RawDiffBytes(Vec<u8>),
    UntrackedContentHash {
        mode: u32,
        byte_len: u64,
        sha256_hex: String,
    },
    ImagePair {
        old_fingerprint: Option<String>,
        old_byte_size: u64,
        new_fingerprint: Option<String>,
        new_byte_size: u64,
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
    if request.basis == DiffBasis::Commit {
        for opt in [request.commit_oid.as_deref(), request.parent_oid.as_deref()] {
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
    }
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
        DiffFingerprintPayload::ImagePair {
            old_fingerprint,
            old_byte_size,
            new_fingerprint,
            new_byte_size,
        } => {
            hasher.update(b"image\0");
            match old_fingerprint {
                Some(fp) => {
                    hasher.update(b"1");
                    hasher.update(&(fp.len() as u64).to_be_bytes());
                    hasher.update(fp.as_bytes());
                }
                None => hasher.update(b"0"),
            }
            hasher.update(&old_byte_size.to_be_bytes());
            match new_fingerprint {
                Some(fp) => {
                    hasher.update(b"1");
                    hasher.update(&(fp.len() as u64).to_be_bytes());
                    hasher.update(fp.as_bytes());
                }
                None => hasher.update(b"0"),
            }
            hasher.update(&new_byte_size.to_be_bytes());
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
                commit_oid: None,
                parent_oid: None,
            })
        }
        CachedFileDiffPayload::Image {
            old_side,
            new_side,
            diagnostic_text,
        } => {
            if request.hunk_index.is_some() {
                return Err(AppError::invalid_input(format!(
                    "Image diff for '{}' has no text hunks to slice",
                    request.repo_path
                )));
            }
            let image_diff = ImageDiffMetadata {
                old_side: old_side.as_ref().map(|side| side.metadata.clone()),
                new_side: new_side.as_ref().map(|side| side.metadata.clone()),
            };
            Ok(DiffResponse {
                repo_id: snapshot.repo_id.clone(),
                repo_path: cached.canonical_repo_path.clone(),
                display_path: cached.display_path.clone(),
                basis: request.basis,
                kind: DiffKind::Image,
                state_version: snapshot.state_version,
                index_version: snapshot.index_version,
                request_id: request.request_id.clone(),
                ignore_whitespace: request.ignore_whitespace,
                source_fingerprint: cached.source_fingerprint.clone(),
                total_lines: 0,
                total_bytes: cached.total_bytes,
                max_line_chars: 0,
                summary_only: cached.summary_only,
                truncated_reasons: cached.truncated_reasons.clone(),
                old_mode: cached.old_mode.clone(),
                new_mode: cached.new_mode.clone(),
                old_path: cached.old_path.clone(),
                new_path: cached.new_path.clone(),
                hunk_count: 0,
                chunk_index: 0,
                total_chunks: 1,
                offset_lines: 0,
                offset_bytes: 0,
                lines: Vec::new(),
                chunks: Vec::new(),
                content_text: diagnostic_text.clone(),
                image_diff: Some(image_diff),
                commit_oid: None,
                parent_oid: None,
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
                commit_oid: None,
                parent_oid: None,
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
                    commit_oid: None,
                    parent_oid: None,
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
                    commit_oid: None,
                    parent_oid: None,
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
                commit_oid: None,
                parent_oid: None,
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
                    commit_oid: None,
                    parent_oid: None,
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
                commit_oid: None,
                parent_oid: None,
            })
        }
    }
}

// ============================================================================
// 10E.4：六种图片纯 Rust 识别与尺寸解析、SVG 安全审计、双侧读取与有界预览句柄表
// ============================================================================

/// 支持可视化预览与元数据解析的六种图片格式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Svg,
    Webp,
    Gif,
    Ico,
}

impl ImageFormat {
    /// 返回冻结契约中的小写图片格式名称
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Svg => "svg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Ico => "ico",
        }
    }

    /// 返回对应的安全预览 MIME 类型
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Svg => "image/svg+xml",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Ico => "image/x-icon",
        }
    }
}

/// 共享不可变图片预览数据块（多个独立租约句柄通过 `Arc` 零拷贝共享字节，互不影响释放生命周期）
#[derive(Debug, Clone, PartialEq, Eq)]
struct ImagePreviewBlob {
    repo_id: String,
    basis: DiffBasis,
    state_version: u64,
    index_version: u64,
    fingerprint: String,
    format: String,
    mime_type: String,
    width: u32,
    height: u32,
    byte_size: u64,
    bytes: Vec<u8>,
}

/// 通过安全 `preview_handle` 解析得到的有界图片预览数据载荷
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePreviewPayload {
    pub repo_id: String,
    pub state_version: u64,
    pub index_version: u64,
    pub fingerprint: String,
    pub format: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub bytes: Vec<u8>,
}

impl ImagePreviewPayload {
    fn from_blob(blob: &ImagePreviewBlob) -> Self {
        Self {
            repo_id: blob.repo_id.clone(),
            state_version: blob.state_version,
            index_version: blob.index_version,
            fingerprint: blob.fingerprint.clone(),
            format: blob.format.clone(),
            mime_type: blob.mime_type.clone(),
            width: blob.width,
            height: blob.height,
            byte_size: blob.byte_size,
            bytes: blob.bytes.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ImagePreviewBlobKey {
    repo_id: String,
    session_generation: u64,
    basis: DiffBasis,
    state_version: u64,
    index_version: u64,
    fingerprint: String,
}

struct ImagePreviewBlobSlot {
    blob: Arc<ImagePreviewBlob>,
    ref_count: usize,
    last_access_seq: u64,
}

struct ImagePreviewLease {
    blob_key: ImagePreviewBlobKey,
    repo_id: String,
    session_generation: u64,
    session_token: Arc<RepoSessionToken>,
    basis: DiffBasis,
    side: String,
    state_version: u64,
    index_version: u64,
    blob: Arc<ImagePreviewBlob>,
    live_snapshot_rx: watch::Receiver<RepoSnapshot>,
    access_seq: u64,
}

/// 进程级有界图片预览租约与共享数据缓存表（P1-07 / P1-08）：
/// - `blobs` 按去重内容共享图片字节并严守 32 MiB / 64 对象上限；
/// - `leases` 为每次消费签发独立句柄，单个消费方释放仅递减引用计数，绝不影响其他消费方；
/// - 每条租约绑定仓库实时 `watch::Receiver<RepoSnapshot>`，版本升级或关仓后旧句柄立即失效。
#[derive(Default)]
struct ImagePreviewStore {
    blobs: HashMap<ImagePreviewBlobKey, ImagePreviewBlobSlot>,
    leases: HashMap<String, ImagePreviewLease>,
    total_bytes: usize,
}

impl ImagePreviewStore {
    fn decrement_blob_ref(&mut self, key: &ImagePreviewBlobKey) {
        let remove_blob = if let Some(slot) = self.blobs.get_mut(key) {
            slot.ref_count = slot.ref_count.saturating_sub(1);
            slot.ref_count == 0
        } else {
            false
        };
        if remove_blob {
            if let Some(removed) = self.blobs.remove(key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.blob.bytes.len());
            }
        }
    }

    fn remove_lease(&mut self, handle: &str) -> bool {
        if let Some(lease) = self.leases.remove(handle) {
            self.decrement_blob_ref(&lease.blob_key);
            true
        } else {
            false
        }
    }

    fn remove_repo_leases_matching<F>(&mut self, repo_id: &str, mut should_remove: F) -> usize
    where
        F: FnMut(&ImagePreviewLease) -> bool,
    {
        let victim_handles: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.repo_id == repo_id && should_remove(lease))
            .map(|(k, _)| k.clone())
            .collect();
        let count = victim_handles.len();
        for handle in victim_handles {
            let _ = self.remove_lease(&handle);
        }
        count
    }

    fn evict_oldest_blob(&mut self) -> bool {
        let Some(oldest_blob_key) = self
            .blobs
            .iter()
            .min_by_key(|(_, slot)| slot.last_access_seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        let attached_leases: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.blob_key == oldest_blob_key)
            .map(|(k, _)| k.clone())
            .collect();
        for handle in attached_leases {
            let _ = self.leases.remove(&handle);
        }
        if let Some(removed) = self.blobs.remove(&oldest_blob_key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.blob.bytes.len());
            true
        } else {
            false
        }
    }

    fn evict_oldest_lease(&mut self) -> bool {
        let Some(oldest_handle) = self
            .leases
            .iter()
            .min_by_key(|(_, lease)| lease.access_seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        self.remove_lease(&oldest_handle)
    }
}

static NEXT_IMAGE_PREVIEW_SEQ: AtomicU64 = AtomicU64::new(1);
static IMAGE_PREVIEW_STORE: OnceLock<StdMutex<ImagePreviewStore>> = OnceLock::new();

fn sanitize_preview_handle_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "repo".to_string()
    } else {
        cleaned
    }
}

fn image_preview_store() -> &'static StdMutex<ImagePreviewStore> {
    IMAGE_PREVIEW_STORE.get_or_init(|| StdMutex::new(ImagePreviewStore::default()))
}

/// 为已通过全部来源、版本与活跃会话复核的单侧图片签发独立租约句柄（共享底层 `Arc<ImagePreviewBlob>` 并严格绑定实时打开会话代次）
fn issue_image_preview_lease(
    handle: &RepoHandle,
    session_token: Arc<RepoSessionToken>,
    side_label: &str,
    blob: Arc<ImagePreviewBlob>,
    live_snapshot_rx: watch::Receiver<RepoSnapshot>,
) -> Option<String> {
    // P1-07：签发前必须验证会话仍处于活跃未关闭且未被新代次取代状态
    if !session_token.is_active()
        || !handle.is_session_token_current(&session_token)
        || session_token.repo_id() != blob.repo_id
    {
        return None;
    }

    let payload_len = blob.bytes.len();
    let exceeds_single = (payload_len as u64) > MAX_IMAGE_PREVIEW_BYTES;
    let exceeds_cache = payload_len > MAX_IMAGE_PREVIEW_CACHE_BYTES;
    if exceeds_single || exceeds_cache {
        return None;
    }

    let session_generation = session_token.session_generation();
    let blob_key = ImagePreviewBlobKey {
        repo_id: blob.repo_id.clone(),
        session_generation,
        basis: blob.basis,
        state_version: blob.state_version,
        index_version: blob.index_version,
        fingerprint: blob.fingerprint.clone(),
    };

    let store_lock = image_preview_store();
    let mut store = lock_std_mutex(store_lock);

    // 持锁期间二次复核会话未关闭、未被新代次取代且实时版本仍匹配，杜绝与 close_repo 竞态
    if !session_token.is_active() || !handle.is_session_token_current(&session_token) {
        return None;
    }
    let live_ver_matches = {
        let snap = live_snapshot_rx.borrow();
        snap.state_version == blob.state_version && snap.index_version == blob.index_version
    };
    if !live_ver_matches {
        return None;
    }

    // 清理同仓库已失效会话或同一会话旧状态/旧 Index 版本的租约，确保历史版本及时失效释放
    let target_state = blob.state_version;
    let target_index = blob.index_version;
    let _ = store.remove_repo_leases_matching(&blob.repo_id, |lease| {
        !lease.session_token.is_active()
            || (lease.session_generation == session_generation
                && (lease.state_version < target_state || lease.index_version < target_index))
    });

    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);

    if let Some(existing_slot) = store.blobs.get_mut(&blob_key) {
        existing_slot.ref_count = existing_slot.ref_count.saturating_add(1);
        existing_slot.last_access_seq = access_seq;
    } else {
        while store.blobs.len() >= MAX_IMAGE_PREVIEW_ENTRIES
            || store.total_bytes.saturating_add(payload_len) > MAX_IMAGE_PREVIEW_CACHE_BYTES
        {
            if !store.evict_oldest_blob() {
                break;
            }
        }
        store.total_bytes = store.total_bytes.saturating_add(payload_len);
        store.blobs.insert(
            blob_key.clone(),
            ImagePreviewBlobSlot {
                blob: Arc::clone(&blob),
                ref_count: 1,
                last_access_seq: access_seq,
            },
        );
    }

    while store.leases.len() >= MAX_IMAGE_PREVIEW_LEASES {
        if !store.evict_oldest_lease() {
            break;
        }
    }

    let handle_seq = NEXT_IMAGE_PREVIEW_SEQ.fetch_add(1, Ordering::SeqCst);
    let preview_handle = format!(
        "preview://{}/v{}-{}/{}/{}",
        sanitize_preview_handle_segment(&blob.repo_id),
        blob.state_version,
        blob.index_version,
        side_label,
        handle_seq,
    );

    store.leases.insert(
        preview_handle.clone(),
        ImagePreviewLease {
            blob_key,
            repo_id: blob.repo_id.clone(),
            session_generation,
            session_token,
            basis: blob.basis,
            side: side_label.to_string(),
            state_version: blob.state_version,
            index_version: blob.index_version,
            blob,
            live_snapshot_rx,
            access_seq,
        },
    );
    Some(preview_handle)
}

/// 在读前/读后来源、版本与活跃会话复核全部通过后，为图片 Diff 响应签发本次消费专属的独立预览租约句柄（P1-07 / P1-08）
fn attach_fresh_image_preview_leases(
    cached: &CachedFileDiff,
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    snapshot: &RepoSnapshot,
    response: &mut DiffResponse,
) {
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return;
    }
    let CachedFileDiffPayload::Image {
        old_side, new_side, ..
    } = &cached.payload
    else {
        return;
    };
    let Some(img_meta) = response.image_diff.as_mut() else {
        return;
    };

    if let (Some(cached_old), Some(resp_old)) = (old_side.as_ref(), img_meta.old_side.as_mut()) {
        if let Some(blob) = cached_old.preview_blob.as_ref() {
            let rx = handle.subscribe();
            let live_ver = rx.borrow();
            let version_ok = live_ver.state_version == snapshot.state_version
                && live_ver.index_version == snapshot.index_version;
            drop(live_ver);
            if version_ok
                && session_token.is_active()
                && handle.is_session_token_current(session_token)
            {
                resp_old.preview_handle = issue_image_preview_lease(
                    handle,
                    Arc::clone(session_token),
                    "old",
                    Arc::clone(blob),
                    rx,
                );
            }
        }
    }

    if let (Some(cached_new), Some(resp_new)) = (new_side.as_ref(), img_meta.new_side.as_mut()) {
        if let Some(blob) = cached_new.preview_blob.as_ref() {
            let rx = handle.subscribe();
            let live_ver = rx.borrow();
            let version_ok = live_ver.state_version == snapshot.state_version
                && live_ver.index_version == snapshot.index_version;
            drop(live_ver);
            if version_ok
                && session_token.is_active()
                && handle.is_session_token_current(session_token)
            {
                resp_new.preview_handle = issue_image_preview_lease(
                    handle,
                    Arc::clone(session_token),
                    "new",
                    Arc::clone(blob),
                    rx,
                );
            }
        }
    }
}

/// 锁外核验指定图片预览租约绑定会话是否与全局共享管理器中同代次句柄保持一致（不嵌套持有预览锁）
fn inspect_shared_session_for_lease(
    bound_repo_id: &str,
    bound_gen: u64,
    bound_token: &RepoSessionToken,
) -> (bool, Option<(u64, u64)>) {
    match crate::repo_manager::RepoManager::shared().get_handle(bound_repo_id) {
        Ok(shared_handle) if shared_handle.session_generation() == bound_gen => {
            let still_current = shared_handle.is_session_active()
                && shared_handle.is_session_token_current(bound_token);
            (still_current, Some(shared_handle.current_versions()))
        }
        _ => (bound_token.is_active(), None),
    }
}

/// 按仓库实时打开会话代次、关闭标记、当前版本与预期版本校验并解析已签发的 `preview_handle`
/// （畸形句柄返回 `InvalidInput`，已过期/仓库已关闭或会话代次失配/仓库已升版/已释放/版本错配返回 `StaleState` 并撤销旧条目）
pub fn resolve_image_preview_handle(
    preview_handle: &str,
    expected_repo_id: &str,
    expected_state_version: u64,
    expected_index_version: u64,
) -> Result<ImagePreviewPayload, AppError> {
    if preview_handle.trim().is_empty()
        || !preview_handle.starts_with("preview://")
        || preview_handle.contains("..")
        || preview_handle.contains('\0')
    {
        return Err(AppError::invalid_input(
            "Malformed or unsupported image preview handle",
        ));
    }
    if expected_repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Expected repository id cannot be empty when resolving preview handle",
        ));
    }

    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return Err(AppError::stale_state(
            "Image preview handle is unavailable or has expired",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        ));
    };

    // 先以短锁取出租约绑定的会话令牌，释放锁后再检查共享管理器，严防任何锁嵌套
    let bound_meta = {
        let store = lock_std_mutex(store_lock);
        store.leases.get(preview_handle).map(|lease| {
            (
                lease.repo_id.clone(),
                lease.session_generation,
                Arc::clone(&lease.session_token),
            )
        })
    };
    let (shared_session_ok, shared_live_versions) = match bound_meta.as_ref() {
        Some((bound_id, bound_gen, bound_token)) => {
            inspect_shared_session_for_lease(bound_id, *bound_gen, bound_token)
        }
        None => (false, None),
    };

    let mut store = lock_std_mutex(store_lock);
    let Some((
        lease_repo_id,
        lease_session_gen,
        lease_state,
        lease_index,
        blob_key,
        live_state,
        live_index,
        session_alive,
    )) = store.leases.get(preview_handle).map(|lease| {
        let snap = lease.live_snapshot_rx.borrow();
        let ls = snap.state_version;
        let li = snap.index_version;
        drop(snap);
        let token_active = lease.session_token.is_active();
        let watch_alive = lease.live_snapshot_rx.has_changed().is_ok();
        let same_gen = bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
            id == &lease.repo_id && *session_gen == lease.session_generation
        });
        let alive = token_active && watch_alive && (!same_gen || shared_session_ok);
        (
            lease.repo_id.clone(),
            lease.session_generation,
            lease.state_version,
            lease.index_version,
            lease.blob_key.clone(),
            ls,
            li,
            alive,
        )
    })
    else {
        return Err(AppError::stale_state(
            "Image preview handle has expired or been released",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        ));
    };

    // P1-07：严格核对打开会话代次与关闭标记，绝不在关闭或会话失配时退回旧 watch 版本
    if !session_alive {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active() || l.session_generation == lease_session_gen
        });
        return Err(AppError::stale_state(
            format!(
                "Repository session '{lease_repo_id}' (generation={lease_session_gen}) has been closed or superseded; preview handle revoked"
            ),
            None,
            Some(live_state),
            Some(live_index),
        ));
    }

    let (authoritative_state, authoritative_index) = match shared_live_versions {
        Some((ss, si))
            if bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
                id == &lease_repo_id && *session_gen == lease_session_gen
            }) =>
        {
            (live_state.max(ss), live_index.max(si))
        }
        _ => (live_state, live_index),
    };

    if authoritative_state != lease_state || authoritative_index != lease_index {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active()
                || (l.session_generation == lease_session_gen
                    && (l.state_version != authoritative_state
                        || l.index_version != authoritative_index))
        });
        return Err(AppError::stale_state(
            format!(
                "Image preview handle invalidated by newer repository version: handle bound to (state={lease_state}, index={lease_index}), current repository is (state={authoritative_state}, index={authoritative_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        ));
    }

    if lease_repo_id != expected_repo_id
        || lease_state != expected_state_version
        || lease_index != expected_index_version
    {
        return Err(AppError::stale_state(
            format!(
                "Image preview handle version mismatch: expected ({expected_repo_id}, state={expected_state_version}, index={expected_index_version}), handle bound to ({lease_repo_id}, state={lease_state}, index={lease_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        ));
    }

    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(slot) = store.blobs.get_mut(&blob_key) {
        slot.last_access_seq = access_seq;
    }
    let lease = store
        .leases
        .get_mut(preview_handle)
        .expect("lease presence verified above");
    lease.access_seq = access_seq;
    Ok(ImagePreviewPayload::from_blob(&lease.blob))
}

/// 按仓库实时打开会话代次、关闭标记、当前版本、Diff 基准、侧别与指纹严格校验并解析已签发的 `preview_handle`（供 `turret-preview` 协议与验收测试共用）：
/// - 畸形参数返回 `InvalidInput`（`details.reason = "invalid_preview_params"`）；
/// - 句柄缺失、已释放、仓库已关闭/会话代次失效或仓库已升版返回 `StaleState`（`details.reason = "preview_not_found_or_expired"`）；
/// - 请求版本与句柄版本不匹配返回 `StaleState`（`details.reason = "preview_version_mismatch"`）；
/// - 跨仓、跨基准、跨侧或指纹错配返回 `InvalidInput`（`details.reason = "preview_forbidden_mismatch"`）；
/// - 单图字节超过上限返回 `InvalidInput`（`details.reason = "preview_size_exceeded"`）。
pub fn resolve_image_preview_handle_strict(
    preview_handle: &str,
    expected_repo_id: &str,
    expected_basis: DiffBasis,
    expected_state_version: u64,
    expected_index_version: u64,
    expected_side: &str,
    expected_fingerprint: &str,
) -> Result<ImagePreviewPayload, AppError> {
    if preview_handle.trim().is_empty()
        || !preview_handle.starts_with("preview://")
        || preview_handle.contains("..")
        || preview_handle.contains('\0')
    {
        return Err(AppError::invalid_input("图片预览句柄格式非法或不受支持")
            .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })));
    }
    if expected_repo_id.trim().is_empty() {
        return Err(
            AppError::invalid_input("解析图片预览句柄时 repoId 不能为空")
                .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })),
        );
    }
    if !matches!(expected_side, "old" | "new") {
        return Err(AppError::invalid_input(format!(
            "解析图片预览句柄时侧别非法（仅支持 old/new）: {expected_side}"
        ))
        .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })));
    }
    if expected_fingerprint.trim().is_empty() {
        return Err(
            AppError::invalid_input("解析图片预览句柄时 fingerprint 不能为空")
                .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })),
        );
    }

    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return Err(AppError::stale_state(
            "图片预览句柄不存在或已过期",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    };

    // 先以短锁查询句柄归属的 (repo_id, session_generation, session_token)，随即释放锁并在锁外核验共享管理器，严防任何锁嵌套
    let bound_meta = {
        let store = lock_std_mutex(store_lock);
        store.leases.get(preview_handle).map(|lease| {
            (
                lease.repo_id.clone(),
                lease.session_generation,
                Arc::clone(&lease.session_token),
            )
        })
    };
    let (shared_session_ok, shared_live_versions) = match bound_meta.as_ref() {
        Some((bound_id, bound_gen, bound_token)) => {
            inspect_shared_session_for_lease(bound_id, *bound_gen, bound_token)
        }
        None => (false, None),
    };

    let mut store = lock_std_mutex(store_lock);
    let Some((
        lease_repo_id,
        lease_session_gen,
        lease_basis,
        lease_side,
        lease_fingerprint,
        lease_state,
        lease_index,
        lease_byte_len,
        blob_key,
        live_state,
        live_index,
        session_alive,
    )) = store.leases.get(preview_handle).map(|lease| {
        let snap = lease.live_snapshot_rx.borrow();
        let ls = snap.state_version;
        let li = snap.index_version;
        drop(snap);
        let token_active = lease.session_token.is_active();
        let watch_alive = lease.live_snapshot_rx.has_changed().is_ok();
        let same_gen = bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
            id == &lease.repo_id && *session_gen == lease.session_generation
        });
        let alive = token_active && watch_alive && (!same_gen || shared_session_ok);
        (
            lease.repo_id.clone(),
            lease.session_generation,
            lease.basis,
            lease.side.clone(),
            lease.blob.fingerprint.clone(),
            lease.state_version,
            lease.index_version,
            lease.blob.bytes.len(),
            lease.blob_key.clone(),
            ls,
            li,
            alive,
        )
    })
    else {
        return Err(AppError::stale_state(
            "图片预览句柄已过期或已被释放",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    };

    if !session_alive {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active() || l.session_generation == lease_session_gen
        });
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{lease_repo_id}'（generation={lease_session_gen}）已关闭或被取代，图片预览句柄已吊销"
            ),
            None,
            Some(live_state),
            Some(live_index),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    }

    let (authoritative_state, authoritative_index) = match shared_live_versions {
        Some((ss, si))
            if bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
                id == &lease_repo_id && *session_gen == lease_session_gen
            }) =>
        {
            (live_state.max(ss), live_index.max(si))
        }
        _ => (live_state, live_index),
    };

    if authoritative_state != lease_state || authoritative_index != lease_index {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active()
                || (l.session_generation == lease_session_gen
                    && (l.state_version != authoritative_state
                        || l.index_version != authoritative_index))
        });
        return Err(AppError::stale_state(
            format!(
                "仓库版本已推进，图片预览句柄失效：句柄版本=({lease_state}, {lease_index})，当前权威版本=({authoritative_state}, {authoritative_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    }

    if lease_repo_id != expected_repo_id
        || lease_basis != expected_basis
        || lease_side != expected_side
        || lease_fingerprint != expected_fingerprint
    {
        return Err(AppError::invalid_input(
            "图片预览句柄身份校验失败：请求与句柄绑定的仓库、基准、侧别或指纹不一致",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "preview_forbidden_mismatch",
            "expectedRepoId": expected_repo_id,
            "expectedSide": expected_side,
        })));
    }

    if lease_state != expected_state_version || lease_index != expected_index_version {
        return Err(AppError::stale_state(
            format!(
                "图片预览句柄版本不匹配：请求版本=({expected_state_version}, {expected_index_version})，句柄版本=({lease_state}, {lease_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_version_mismatch" })));
    }

    if (lease_byte_len as u64) > MAX_IMAGE_PREVIEW_BYTES {
        return Err(AppError::invalid_input(format!(
            "图片预览字节体积（{lease_byte_len}）超出安全上限（{MAX_IMAGE_PREVIEW_BYTES}）"
        ))
        .with_sanitized_details(serde_json::json!({ "reason": "preview_size_exceeded" })));
    }

    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(slot) = store.blobs.get_mut(&blob_key) {
        slot.last_access_seq = access_seq;
    }
    let lease = store
        .leases
        .get_mut(preview_handle)
        .expect("lease presence verified above");
    lease.access_seq = access_seq;
    Ok(ImagePreviewPayload::from_blob(&lease.blob))
}

/// 显式释放单个安全图片预览租约句柄（幂等；仅撤销该消费方租约，不影响共享同图数据的其他租约）
pub fn release_image_preview_handle(preview_handle: &str) -> bool {
    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return false;
    };
    let mut store = lock_std_mutex(store_lock);
    store.remove_lease(preview_handle)
}

/// 释放指定仓库下所有已缓存的图片预览租约句柄（用于切仓/关仓清理），同时清理该仓库关联的历史游标提交图锚点，返回释放预览条目数
pub fn release_image_previews_for_repo(repo_id: &str) -> usize {
    evict_history_cursor_anchors_for_repo(repo_id);
    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return 0;
    };
    let mut store = lock_std_mutex(store_lock);
    store.remove_repo_leases_matching(repo_id, |_| true)
}

/// 当仓库版本推进时主动撤销该仓库低于当前版本的旧预览租约（P1-07），返回撤销数量
pub fn invalidate_image_previews_for_version(
    repo_id: &str,
    current_state_version: u64,
    current_index_version: u64,
) -> usize {
    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return 0;
    };
    let mut store = lock_std_mutex(store_lock);
    store.remove_repo_leases_matching(repo_id, |lease| {
        lease.state_version != current_state_version || lease.index_version != current_index_version
    })
}

/// 按路径扩展名识别候选图片格式（不区分大小写；仅作候选，必须再与魔数/头部双重校验）
pub fn detect_image_format_by_extension(path: &str) -> Option<ImageFormat> {
    detect_image_format_by_extension_bytes(path.as_bytes())
}

/// 按原始路径字节识别候选图片扩展名（P1-10：完整兼容非 UTF-8 文件名）
fn detect_image_format_by_extension_bytes(raw_path: &[u8]) -> Option<ImageFormat> {
    let file_name = raw_path
        .rsplit(|&b| b == b'/' || b == b'\\')
        .next()
        .unwrap_or(raw_path);
    let dot_idx = file_name.iter().rposition(|&b| b == b'.')?;
    if dot_idx == 0 || dot_idx + 1 >= file_name.len() {
        return None;
    }
    let ext = &file_name[dot_idx + 1..];
    if ext.eq_ignore_ascii_case(b"png") {
        Some(ImageFormat::Png)
    } else if ext.eq_ignore_ascii_case(b"jpg") || ext.eq_ignore_ascii_case(b"jpeg") {
        Some(ImageFormat::Jpeg)
    } else if ext.eq_ignore_ascii_case(b"svg") {
        Some(ImageFormat::Svg)
    } else if ext.eq_ignore_ascii_case(b"webp") {
        Some(ImageFormat::Webp)
    } else if ext.eq_ignore_ascii_case(b"gif") {
        Some(ImageFormat::Gif)
    } else if ext.eq_ignore_ascii_case(b"ico") {
        Some(ImageFormat::Ico)
    } else {
        None
    }
}

/// 校验字节前缀是否具备指定图片格式的真实魔数或 SVG 根元素特征
pub fn has_image_magic(bytes: &[u8], expected: ImageFormat) -> bool {
    match expected {
        ImageFormat::Png => {
            bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
        }
        ImageFormat::Jpeg => {
            bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF
        }
        ImageFormat::Gif => {
            bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a")
        }
        ImageFormat::Webp => {
            bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
        }
        ImageFormat::Ico => bytes.len() >= 6 && bytes[..4] == [0x00, 0x00, 0x01, 0x00],
        ImageFormat::Svg => has_svg_root_element(bytes),
    }
}

/// 判断给定两侧 Git 模式是否包含非普通文件类型（如符号链接 `120000` 或子模块 `160000`）
fn is_non_regular_mode_pair(old_mode: Option<&str>, new_mode: Option<&str>) -> bool {
    let is_special = |mode: &str| matches!(mode.trim(), "120000" | "160000");
    old_mode.is_some_and(is_special) || new_mode.is_some_and(is_special)
}

/// 单侧原始图片来源数据（区分 10 MiB 以内全量内存与超限仅保留 64 KiB 头部）
enum RawImageSource {
    InMemory {
        bytes: Vec<u8>,
        byte_size: u64,
        fingerprint: String,
    },
    Oversized {
        prefix: Vec<u8>,
        byte_size: u64,
        fingerprint: String,
    },
}

impl RawImageSource {
    fn byte_size(&self) -> u64 {
        match self {
            Self::InMemory { byte_size, .. } | Self::Oversized { byte_size, .. } => *byte_size,
        }
    }

    fn fingerprint(&self) -> &str {
        match self {
            Self::InMemory { fingerprint, .. } | Self::Oversized { fingerprint, .. } => fingerprint,
        }
    }
}

/// 单侧图片解析与安全审计结果
enum EvaluatedImageSide {
    /// 与扩展名对应魔数完全不匹配（伪装扩展名，非该格式图片）
    NotMatchingMagic { byte_size: u64, fingerprint: String },
    /// 合法且安全，可按消费方按需签发独立租约预览句柄
    Valid {
        width: u32,
        height: u32,
        byte_size: u64,
        fingerprint: String,
        preview_bytes: Vec<u8>,
    },
    /// 魔数匹配但超过压缩字节上限或解码内存预算（P1-04），禁用预览并保留宽高/字节数/指纹
    Oversized {
        width: u32,
        height: u32,
        byte_size: u64,
        fingerprint: String,
        diagnostic: String,
    },
    /// 魔数匹配但文件头损坏或截断，禁用预览并保留字节数/指纹
    Corrupted {
        byte_size: u64,
        fingerprint: String,
        diagnostic: String,
    },
    /// SVG 包含脚本、事件处理器、DTD/实体、动画或外部资源引用，禁用预览并保留宽高/字节数/指纹
    UnsafeSvg {
        width: u32,
        height: u32,
        byte_size: u64,
        fingerprint: String,
        diagnostic: String,
    },
}

impl EvaluatedImageSide {
    fn is_recognized_image(&self) -> bool {
        !matches!(self, Self::NotMatchingMagic { .. })
    }
}

/// 构造 `CachedFileDiff`（Image 分支）的完整上下文入参
struct ImageDiffBuildInput<'a> {
    snapshot: &'a RepoSnapshot,
    request: &'a DiffRequest,
    canonical_repo_path: String,
    display_path: String,
    source_anchor: LiveDiffSourceAnchor,
    expected_format: ImageFormat,
    old_source: Option<RawImageSource>,
    new_source: Option<RawImageSource>,
    old_mode: Option<String>,
    new_mode: Option<String>,
    old_path: Option<String>,
    new_path: Option<String>,
}

/// 对双侧原始图片来源执行双重校验、解码内存预算校验与 SVG 安全审计（不预签发全局预览句柄，延迟至来源复核通过后再签发租约）
fn try_build_cached_image_diff(input: ImageDiffBuildInput<'_>) -> Option<CachedFileDiff> {
    let ImageDiffBuildInput {
        snapshot,
        request,
        canonical_repo_path,
        display_path,
        source_anchor,
        expected_format,
        old_source,
        new_source,
        old_mode,
        new_mode,
        old_path,
        new_path,
    } = input;

    let old_eval = old_source.map(|src| evaluate_image_side(src, expected_format));
    let new_eval = new_source.map(|src| evaluate_image_side(src, expected_format));

    let any_recognized = old_eval
        .as_ref()
        .is_some_and(EvaluatedImageSide::is_recognized_image)
        || new_eval
            .as_ref()
            .is_some_and(EvaluatedImageSide::is_recognized_image);
    if !any_recognized {
        return None;
    }

    let mut any_oversized = false;
    let mut diagnostics: Vec<String> = Vec::new();
    let mut approx_blob_bytes = 0usize;

    let finalize_side = |eval_opt: Option<EvaluatedImageSide>,
                         side_label: &str,
                         oversized_flag: &mut bool,
                         diags: &mut Vec<String>,
                         mem_acc: &mut usize|
     -> Option<CachedImageSide> {
        let eval = eval_opt?;
        let fmt_str = expected_format.as_str().to_string();
        match eval {
            EvaluatedImageSide::Valid {
                width,
                height,
                byte_size,
                fingerprint,
                preview_bytes,
            } => {
                let preview_blob = if (preview_bytes.len() as u64) <= MAX_IMAGE_PREVIEW_BYTES
                    && preview_bytes.len() <= MAX_IMAGE_PREVIEW_CACHE_BYTES
                {
                    *mem_acc = mem_acc.saturating_add(preview_bytes.len());
                    Some(Arc::new(ImagePreviewBlob {
                        repo_id: snapshot.repo_id.clone(),
                        basis: request.basis,
                        state_version: snapshot.state_version,
                        index_version: snapshot.index_version,
                        fingerprint: fingerprint.clone(),
                        format: fmt_str.clone(),
                        mime_type: expected_format.mime_type().to_string(),
                        width,
                        height,
                        byte_size,
                        bytes: preview_bytes,
                    }))
                } else {
                    None
                };
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width,
                        height,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob,
                })
            }
            EvaluatedImageSide::Oversized {
                width,
                height,
                byte_size,
                fingerprint,
                diagnostic,
            } => {
                *oversized_flag = true;
                diags.push(format!("{side_label}: {diagnostic}"));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width,
                        height,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
            EvaluatedImageSide::Corrupted {
                byte_size,
                fingerprint,
                diagnostic,
            } => {
                diags.push(format!("{side_label}: {diagnostic}"));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width: 0,
                        height: 0,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
            EvaluatedImageSide::UnsafeSvg {
                width,
                height,
                byte_size,
                fingerprint,
                diagnostic,
            } => {
                diags.push(format!("{side_label}: {diagnostic}"));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width,
                        height,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
            EvaluatedImageSide::NotMatchingMagic {
                byte_size,
                fingerprint,
            } => {
                diags.push(format!(
                    "{side_label}: image bytes do not match expected '{}' header",
                    expected_format.as_str()
                ));
                Some(CachedImageSide {
                    metadata: ImageSideMetadata {
                        fingerprint,
                        preview_handle: None,
                        width: 0,
                        height: 0,
                        byte_size,
                        format: fmt_str,
                    },
                    preview_blob: None,
                })
            }
        }
    };

    let old_side = finalize_side(
        old_eval,
        "old",
        &mut any_oversized,
        &mut diagnostics,
        &mut approx_blob_bytes,
    );
    let new_side = finalize_side(
        new_eval,
        "new",
        &mut any_oversized,
        &mut diagnostics,
        &mut approx_blob_bytes,
    );

    let total_bytes_u64 = new_side
        .as_ref()
        .map(|s| s.metadata.byte_size)
        .or_else(|| old_side.as_ref().map(|s| s.metadata.byte_size))
        .unwrap_or(0);
    let total_bytes = usize::try_from(total_bytes_u64).unwrap_or(usize::MAX);

    let fp_meta = DiffFingerprintMeta {
        kind: DiffKind::Image,
        old_mode: old_mode.as_deref(),
        new_mode: new_mode.as_deref(),
        old_path: old_path.as_deref(),
        new_path: new_path.as_deref(),
    };
    let fp_payload = DiffFingerprintPayload::ImagePair {
        old_fingerprint: old_side.as_ref().map(|s| s.metadata.fingerprint.clone()),
        old_byte_size: old_side.as_ref().map_or(0, |s| s.metadata.byte_size),
        new_fingerprint: new_side.as_ref().map(|s| s.metadata.fingerprint.clone()),
        new_byte_size: new_side.as_ref().map_or(0, |s| s.metadata.byte_size),
    };
    let source_fingerprint = compute_diff_source_fingerprint(
        snapshot,
        request,
        &canonical_repo_path,
        &fp_meta,
        &fp_payload,
    );

    let truncated_reasons = if any_oversized {
        vec![DiffTruncatedReason::MaxBytes]
    } else {
        Vec::new()
    };
    let diagnostic_text = if diagnostics.is_empty() {
        None
    } else {
        Some(diagnostics.join("; "))
    };
    let approx_memory_bytes = diagnostic_text
        .as_ref()
        .map_or(0, String::len)
        .saturating_add(approx_blob_bytes)
        .saturating_add(512);

    Some(CachedFileDiff {
        canonical_repo_path,
        display_path,
        source_anchor,
        source_fingerprint,
        kind: DiffKind::Image,
        total_lines: 0,
        total_bytes,
        max_line_chars: 0,
        summary_only: any_oversized,
        truncated_reasons,
        old_mode,
        new_mode,
        old_path,
        new_path,
        hunk_count: 0,
        approx_memory_bytes,
        payload: CachedFileDiffPayload::Image {
            old_side,
            new_side,
            diagnostic_text,
        },
    })
}

/// 纯 Rust 图片头部与资源预算解析统一返回形态
enum ParsedImageMetrics {
    Ok {
        width: u32,
        height: u32,
        total_decode_pixels: u64,
        unsafe_reason: Option<String>,
    },
    ExceedsDecodeBudget {
        width: u32,
        height: u32,
        reason: String,
    },
    Corrupted(String),
}

/// 使用 `checked_mul` 严格校验图片最大边长、单图/累计像素数与估算 RGBA 解码字节预算（P1-04）
fn check_image_decode_budget(
    format: ImageFormat,
    width: u32,
    height: u32,
    total_decode_pixels: u64,
) -> Result<(), String> {
    if width > MAX_IMAGE_DECODE_DIMENSION || height > MAX_IMAGE_DECODE_DIMENSION {
        return Err(format!(
            "Image '{}' dimensions ({width}x{height}) exceed max dimension budget ({MAX_IMAGE_DECODE_DIMENSION}px); preview disabled",
            format.as_str()
        ));
    }

    let single_pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| {
            format!(
                "Image '{}' pixel count overflow ({width}x{height}); preview disabled",
                format.as_str()
            )
        })?;
    let effective_pixels = total_decode_pixels.max(single_pixels);
    if effective_pixels > MAX_IMAGE_DECODE_PIXELS {
        return Err(format!(
            "Image '{}' pixel budget ({effective_pixels} pixels) exceeds max decode pixel limit ({MAX_IMAGE_DECODE_PIXELS}); preview disabled",
            format.as_str()
        ));
    }

    let rgba_bytes = effective_pixels.checked_mul(4).ok_or_else(|| {
        format!(
            "Image '{}' RGBA decode byte budget overflow; preview disabled",
            format.as_str()
        )
    })?;
    if rgba_bytes > MAX_IMAGE_DECODE_RGBA_BYTES {
        return Err(format!(
            "Image '{}' estimated RGBA decode memory ({rgba_bytes} bytes) exceeds limit ({MAX_IMAGE_DECODE_RGBA_BYTES} bytes); preview disabled",
            format.as_str()
        ));
    }

    Ok(())
}

/// 评估单侧图片的魔数、尺寸、压缩字节上限、解码内存预算与 SVG 安全策略
fn evaluate_image_side(source: RawImageSource, expected: ImageFormat) -> EvaluatedImageSide {
    let byte_size = source.byte_size();
    let fingerprint = source.fingerprint().to_string();

    match source {
        RawImageSource::Oversized { prefix, .. } => {
            if !has_image_magic(&prefix, expected) {
                return EvaluatedImageSide::NotMatchingMagic {
                    byte_size,
                    fingerprint,
                };
            }
            let (width, height) = match parse_dimensions_for_format(&prefix, expected, true) {
                ParsedImageMetrics::Ok { width, height, .. }
                | ParsedImageMetrics::ExceedsDecodeBudget { width, height, .. } => (width, height),
                ParsedImageMetrics::Corrupted(_) => (0, 0),
            };
            EvaluatedImageSide::Oversized {
                width,
                height,
                byte_size,
                fingerprint,
                diagnostic: format!(
                    "Image '{}' ({byte_size} bytes) exceeds preview byte limit ({MAX_IMAGE_PREVIEW_BYTES} bytes); preview disabled",
                    expected.as_str()
                ),
            }
        }
        RawImageSource::InMemory { bytes, .. } => {
            if !has_image_magic(&bytes, expected) {
                return EvaluatedImageSide::NotMatchingMagic {
                    byte_size,
                    fingerprint,
                };
            }
            match parse_dimensions_for_format(&bytes, expected, false) {
                ParsedImageMetrics::Ok {
                    width,
                    height,
                    total_decode_pixels,
                    unsafe_reason,
                } => {
                    if let Some(reason) = unsafe_reason {
                        return EvaluatedImageSide::UnsafeSvg {
                            width,
                            height,
                            byte_size,
                            fingerprint,
                            diagnostic: reason,
                        };
                    }
                    if let Err(budget_reason) =
                        check_image_decode_budget(expected, width, height, total_decode_pixels)
                    {
                        return EvaluatedImageSide::Oversized {
                            width,
                            height,
                            byte_size,
                            fingerprint,
                            diagnostic: budget_reason,
                        };
                    }
                    EvaluatedImageSide::Valid {
                        width,
                        height,
                        byte_size,
                        fingerprint,
                        preview_bytes: bytes,
                    }
                }
                ParsedImageMetrics::ExceedsDecodeBudget {
                    width,
                    height,
                    reason,
                } => EvaluatedImageSide::Oversized {
                    width,
                    height,
                    byte_size,
                    fingerprint,
                    diagnostic: reason,
                },
                ParsedImageMetrics::Corrupted(reason) => EvaluatedImageSide::Corrupted {
                    byte_size,
                    fingerprint,
                    diagnostic: format!(
                        "Corrupted '{}' image header ({reason}); preview disabled",
                        expected.as_str()
                    ),
                },
            }
        }
    }
}

/// 按格式解析纯 Rust 像素宽高、多帧/多图解码像素总预算与可选 SVG 安全拦截原因
fn parse_dimensions_for_format(
    bytes: &[u8],
    format: ImageFormat,
    is_prefix_only: bool,
) -> ParsedImageMetrics {
    match format {
        ImageFormat::Png => match parse_png_dimensions(bytes, is_prefix_only) {
            Ok((width, height)) => ParsedImageMetrics::Ok {
                width,
                height,
                total_decode_pixels: u64::from(width).saturating_mul(u64::from(height)),
                unsafe_reason: None,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
        ImageFormat::Jpeg => match parse_jpeg_dimensions(bytes, is_prefix_only) {
            Ok((width, height)) => ParsedImageMetrics::Ok {
                width,
                height,
                total_decode_pixels: u64::from(width).saturating_mul(u64::from(height)),
                unsafe_reason: None,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
        ImageFormat::Webp => match parse_webp_dimensions(bytes, is_prefix_only) {
            Ok((width, height)) => ParsedImageMetrics::Ok {
                width,
                height,
                total_decode_pixels: u64::from(width).saturating_mul(u64::from(height)),
                unsafe_reason: None,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
        ImageFormat::Gif => parse_gif_dimensions(bytes, is_prefix_only),
        ImageFormat::Ico => parse_ico_dimensions(bytes, is_prefix_only),
        ImageFormat::Svg => match parse_and_audit_svg(bytes, is_prefix_only) {
            Ok(inspection) => ParsedImageMetrics::Ok {
                width: inspection.width,
                height: inspection.height,
                total_decode_pixels: u64::from(inspection.width)
                    .saturating_mul(u64::from(inspection.height)),
                unsafe_reason: inspection.unsafe_reason,
            },
            Err(err) => ParsedImageMetrics::Corrupted(err),
        },
    }
}

/// 解析 PNG IHDR 像素尺寸并核验完整 chunk 结构（P0-13：首 chunk 必为 IHDR、至少存在一个有效非空 IDAT 且连续并遍历至 IEND）
fn parse_png_dimensions(bytes: &[u8], is_prefix_only: bool) -> Result<(u32, u32), String> {
    if !has_image_magic(bytes, ImageFormat::Png) {
        return Err("missing PNG signature".to_string());
    }
    let min_len = if is_prefix_only { 29 } else { 33 };
    if bytes.len() < min_len {
        return Err("truncated PNG IHDR chunk".to_string());
    }
    let ihdr_len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if ihdr_len != 13 || &bytes[12..16] != b"IHDR" {
        return Err("invalid or missing PNG IHDR chunk".to_string());
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 || width > 0x7FFF_FFFF || height > 0x7FFF_FFFF {
        return Err("PNG dimensions out of valid range".to_string());
    }

    let bit_depth = bytes[24];
    let color_type = bytes[25];
    let compression = bytes[26];
    let filter = bytes[27];
    let interlace = bytes[28];

    let valid_depth = match color_type {
        0 => matches!(bit_depth, 1 | 2 | 4 | 8 | 16),
        2 | 4 | 6 => matches!(bit_depth, 8 | 16),
        3 => matches!(bit_depth, 1 | 2 | 4 | 8),
        _ => false,
    };
    if !valid_depth || compression != 0 || filter != 0 || interlace > 1 {
        return Err("invalid PNG IHDR metadata fields".to_string());
    }

    if !is_prefix_only {
        let mut pos = 8usize;
        let mut chunks_seen = 0usize;
        let mut saw_iend = false;
        let mut saw_idat = false;
        let mut idat_ended = false;
        let mut has_non_empty_idat = false;
        while pos < bytes.len() && chunks_seen < 65_536 {
            chunks_seen += 1;
            let header_end = pos
                .checked_add(8)
                .ok_or_else(|| "PNG chunk header offset overflow".to_string())?;
            if header_end > bytes.len() {
                return Err("truncated PNG chunk header".to_string());
            }
            let chunk_len = usize::try_from(u32::from_be_bytes([
                bytes[pos],
                bytes[pos + 1],
                bytes[pos + 2],
                bytes[pos + 3],
            ]))
            .map_err(|_| "PNG chunk length exceeds usize".to_string())?;
            let chunk_type = &bytes[pos + 4..pos + 8];
            if !chunk_type.iter().all(u8::is_ascii_alphabetic) {
                return Err("invalid PNG chunk type bytes".to_string());
            }
            let chunk_end = header_end
                .checked_add(chunk_len)
                .and_then(|v| v.checked_add(4))
                .ok_or_else(|| "PNG chunk end offset overflow".to_string())?;
            if chunk_end > bytes.len() {
                return Err("truncated PNG chunk payload or CRC".to_string());
            }
            if chunks_seen == 1 {
                if chunk_type != b"IHDR" || chunk_len != 13 {
                    return Err("PNG first chunk must be 13-byte IHDR".to_string());
                }
            } else if chunk_type == b"IHDR" {
                return Err("duplicate PNG IHDR chunk".to_string());
            }
            pos = chunk_end;
            if chunk_type == b"IDAT" {
                if idat_ended {
                    return Err("non-consecutive PNG IDAT chunks".to_string());
                }
                saw_idat = true;
                if chunk_len > 0 {
                    has_non_empty_idat = true;
                }
            } else if chunk_type == b"IEND" {
                if chunk_len != 0 {
                    return Err("invalid non-empty PNG IEND chunk".to_string());
                }
                saw_iend = true;
                break;
            } else if saw_idat {
                idat_ended = true;
            }
        }
        if !saw_iend {
            return Err("truncated PNG stream missing IEND chunk".to_string());
        }
        if !saw_idat {
            return Err("invalid PNG stream missing IDAT image data chunk".to_string());
        }
        if !has_non_empty_idat {
            return Err("invalid PNG stream with only empty zero-length IDAT chunk".to_string());
        }
    }

    Ok((width, height))
}

/// 解析 JPEG 帧头（P1-05：先严格校验完整 SOF segment 边界与组件表 `8 + 3 * components` 一致性再读宽高）
fn parse_jpeg_dimensions(bytes: &[u8], is_prefix_only: bool) -> Result<(u32, u32), String> {
    if !has_image_magic(bytes, ImageFormat::Jpeg) || bytes.len() < 4 {
        return Err("missing JPEG SOI marker".to_string());
    }

    let mut pos = 2usize;
    let mut iterations = 0usize;
    while pos < bytes.len() && iterations < 4_096 {
        iterations += 1;
        if bytes[pos] != 0xFF {
            return Err("invalid JPEG marker alignment".to_string());
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err("truncated JPEG marker".to_string());
        }
        let marker = bytes[pos];
        pos += 1;

        // 跳过无载荷独立标记（TEM / RST0..RST7 / SOI）
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        // EOI 或 SOS 到达前尚未找到 SOF，说明缺少有效帧头
        if marker == 0xD9 || marker == 0xDA || marker == 0x00 {
            return Err("missing JPEG SOF frame header".to_string());
        }

        if pos.checked_add(2).is_none_or(|end| end > bytes.len()) {
            return Err("truncated JPEG segment length".to_string());
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[pos], bytes[pos + 1]]));
        if seg_len < 2 {
            return Err("invalid JPEG segment length".to_string());
        }
        let seg_end = pos
            .checked_add(seg_len)
            .ok_or_else(|| "JPEG segment offset overflow".to_string())?;
        if seg_end > bytes.len() {
            return Err("truncated JPEG segment payload".to_string());
        }

        // 所有标准 SOF 标记（排除 0xC4 DHT、0xC8 JPG、0xCC DAC）
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg_len < 8 {
                return Err("truncated JPEG SOF segment header".to_string());
            }
            let precision = bytes[pos + 2];
            let height = u32::from(u16::from_be_bytes([bytes[pos + 3], bytes[pos + 4]]));
            let width = u32::from(u16::from_be_bytes([bytes[pos + 5], bytes[pos + 6]]));
            let components = usize::from(bytes[pos + 7]);
            if !matches!(precision, 8 | 12 | 16)
                || components == 0
                || components > 4
                || width == 0
                || height == 0
            {
                return Err("invalid JPEG SOF metadata or dimensions".to_string());
            }
            // P1-05：严格核对 SOF 段声明长度与组件表（每个组件占 3 字节）精确吻合且不截断
            let expected_seg_len = components
                .checked_mul(3)
                .and_then(|v| v.checked_add(8))
                .ok_or_else(|| "JPEG SOF component table length overflow".to_string())?;
            if seg_len != expected_seg_len {
                return Err("inconsistent JPEG SOF segment length for component table".to_string());
            }
            for comp_idx in 0..components {
                let comp_off = pos + 8 + comp_idx * 3;
                let sampling = bytes[comp_off + 1];
                if (sampling >> 4) == 0 || (sampling & 0x0F) == 0 {
                    return Err("invalid JPEG SOF component sampling factor".to_string());
                }
            }
            if !is_prefix_only && seg_end.checked_add(2).is_none_or(|end| end > bytes.len()) {
                return Err("truncated JPEG stream after SOF segment".to_string());
            }
            return Ok((width, height));
        }

        pos = seg_end;
    }

    Err("JPEG SOF header not found within scan limit".to_string())
}

/// 解析 WebP（VP8 / VP8L / VP8X 三种编码格式）像素尺寸并核验 RIFF 声明长度与实际字节边界（P1-05）
fn parse_webp_dimensions(bytes: &[u8], is_prefix_only: bool) -> Result<(u32, u32), String> {
    if !has_image_magic(bytes, ImageFormat::Webp) || bytes.len() < 20 {
        return Err("missing or truncated WebP RIFF header".to_string());
    }
    let riff_size = usize::try_from(u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]))
        .map_err(|_| "WebP RIFF size exceeds usize".to_string())?;
    if riff_size < 12 {
        return Err("invalid WebP RIFF payload size".to_string());
    }
    let declared_end = 8usize
        .checked_add(riff_size)
        .ok_or_else(|| "WebP RIFF declared end overflow".to_string())?;
    if !is_prefix_only {
        if declared_end > bytes.len() {
            return Err("truncated WebP file shorter than RIFF declared size".to_string());
        }
        // 允许 RIFF 尾部至多 1 字节偶数对齐填充，超出说明声明长度与实际载荷矛盾
        if bytes.len() > declared_end.saturating_add(1) {
            return Err("WebP RIFF declared size inconsistent with actual byte length".to_string());
        }
    }
    let scan_limit = if is_prefix_only {
        bytes.len()
    } else {
        declared_end
    };

    let mut pos = 12usize;
    let mut chunks_seen = 0usize;
    let mut resolved_dims: Option<(u32, u32)> = None;
    while pos < scan_limit && chunks_seen < 256 {
        chunks_seen += 1;
        let data_start = pos
            .checked_add(8)
            .ok_or_else(|| "WebP chunk offset overflow".to_string())?;
        if data_start > scan_limit {
            return Err("truncated WebP chunk header".to_string());
        }
        let fourcc = &bytes[pos..pos + 4];
        let chunk_size = usize::try_from(u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]))
        .map_err(|_| "WebP chunk size exceeds usize".to_string())?;
        let chunk_data_end = data_start
            .checked_add(chunk_size)
            .ok_or_else(|| "WebP chunk end offset overflow".to_string())?;

        if !is_prefix_only && chunk_data_end > scan_limit {
            return Err("truncated WebP chunk payload".to_string());
        }

        if resolved_dims.is_none() {
            match fourcc {
                b"VP8X" => {
                    if chunk_size != 10
                        || data_start
                            .checked_add(10)
                            .is_none_or(|end| end > scan_limit)
                    {
                        return Err("invalid or truncated WebP VP8X chunk".to_string());
                    }
                    let w_minus_1 = u32::from(bytes[data_start + 4])
                        | (u32::from(bytes[data_start + 5]) << 8)
                        | (u32::from(bytes[data_start + 6]) << 16);
                    let h_minus_1 = u32::from(bytes[data_start + 7])
                        | (u32::from(bytes[data_start + 8]) << 8)
                        | (u32::from(bytes[data_start + 9]) << 16);
                    let width = w_minus_1
                        .checked_add(1)
                        .ok_or_else(|| "WebP VP8X width overflow".to_string())?;
                    let height = h_minus_1
                        .checked_add(1)
                        .ok_or_else(|| "WebP VP8X height overflow".to_string())?;
                    resolved_dims = Some((width, height));
                    if is_prefix_only {
                        return Ok((width, height));
                    }
                }
                b"VP8L" => {
                    if chunk_size < 5
                        || data_start.checked_add(5).is_none_or(|end| end > scan_limit)
                    {
                        return Err("truncated WebP VP8L chunk".to_string());
                    }
                    if bytes[data_start] != 0x2F {
                        return Err("invalid WebP VP8L signature byte".to_string());
                    }
                    let bits = u32::from_le_bytes([
                        bytes[data_start + 1],
                        bytes[data_start + 2],
                        bytes[data_start + 3],
                        bytes[data_start + 4],
                    ]);
                    if (bits >> 29) != 0 {
                        return Err("unsupported WebP VP8L version".to_string());
                    }
                    let width = (bits & 0x3FFF) + 1;
                    let height = ((bits >> 14) & 0x3FFF) + 1;
                    resolved_dims = Some((width, height));
                    if is_prefix_only {
                        return Ok((width, height));
                    }
                }
                b"VP8 " => {
                    if chunk_size < 10
                        || data_start
                            .checked_add(10)
                            .is_none_or(|end| end > scan_limit)
                    {
                        return Err("truncated WebP VP8 chunk".to_string());
                    }
                    // VP8 帧头最低位为 0 表示关键帧，随后 3 字节固定起始码 0x9D 0x01 0x2A
                    if (bytes[data_start] & 0x01) != 0
                        || bytes[data_start + 3] != 0x9D
                        || bytes[data_start + 4] != 0x01
                        || bytes[data_start + 5] != 0x2A
                    {
                        return Err("invalid WebP VP8 keyframe start code".to_string());
                    }
                    let raw_w = u16::from_le_bytes([bytes[data_start + 6], bytes[data_start + 7]]);
                    let raw_h = u16::from_le_bytes([bytes[data_start + 8], bytes[data_start + 9]]);
                    let width = u32::from(raw_w & 0x3FFF);
                    let height = u32::from(raw_h & 0x3FFF);
                    if width == 0 || height == 0 {
                        return Err("invalid zero WebP VP8 dimensions".to_string());
                    }
                    resolved_dims = Some((width, height));
                    if is_prefix_only {
                        return Ok((width, height));
                    }
                }
                _ => {}
            }
        }

        let pad = usize::from(!chunk_size.is_multiple_of(2));
        let next_pos = chunk_data_end
            .checked_add(pad)
            .ok_or_else(|| "WebP chunk next offset overflow".to_string())?;
        if !is_prefix_only && next_pos > scan_limit && chunk_data_end == scan_limit {
            break;
        }
        pos = next_pos;
    }

    resolved_dims.ok_or_else(|| "missing WebP VP8/VP8L/VP8X header chunk".to_string())
}

/// 跳过 GIF 子块序列（每块 1 字节长度前缀 + 载荷，遇到 0 字节终结块停止）
fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> Result<usize, String> {
    let mut blocks = 0usize;
    while pos < bytes.len() && blocks < 65_536 {
        blocks += 1;
        let block_len = usize::from(bytes[pos]);
        pos += 1;
        if block_len == 0 {
            return Ok(pos);
        }
        let next = pos
            .checked_add(block_len)
            .ok_or_else(|| "GIF sub-block offset overflow".to_string())?;
        if next > bytes.len() {
            return Err("truncated GIF data sub-block".to_string());
        }
        pos = next;
    }
    Err("unterminated GIF sub-block sequence".to_string())
}

/// 解析 GIF（GIF87a / GIF89a）逻辑屏幕尺寸、完整块结构、帧数上限与累计解码像素预算（P1-04 / P1-05）
fn parse_gif_dimensions(bytes: &[u8], is_prefix_only: bool) -> ParsedImageMetrics {
    if !has_image_magic(bytes, ImageFormat::Gif) || bytes.len() < 13 {
        return ParsedImageMetrics::Corrupted(
            "missing or truncated GIF logical screen descriptor".to_string(),
        );
    }
    let width = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let height = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    if width == 0 || height == 0 {
        return ParsedImageMetrics::Corrupted("invalid zero GIF dimensions".to_string());
    }

    let screen_pixels = match u64::from(width).checked_mul(u64::from(height)) {
        Some(p) => p,
        None => {
            return ParsedImageMetrics::ExceedsDecodeBudget {
                width,
                height,
                reason: "GIF screen pixel count overflow".to_string(),
            }
        }
    };

    if is_prefix_only {
        return ParsedImageMetrics::Ok {
            width,
            height,
            total_decode_pixels: screen_pixels,
            unsafe_reason: None,
        };
    }

    let packed = bytes[10];
    let gct_bytes = if (packed & 0x80) != 0 {
        3usize << ((packed & 0x07) + 1)
    } else {
        0usize
    };
    let mut pos = match 13usize.checked_add(gct_bytes) {
        Some(end) if end <= bytes.len() => end,
        _ => {
            return ParsedImageMetrics::Corrupted("truncated GIF global color table".to_string());
        }
    };

    let mut frame_count = 0usize;
    let mut total_frame_pixels: u64 = 0;
    let mut saw_trailer = false;

    while pos < bytes.len() {
        let introducer = bytes[pos];
        pos += 1;
        match introducer {
            0x3B => {
                saw_trailer = true;
                break;
            }
            0x2C => {
                frame_count += 1;
                if frame_count > MAX_GIF_FRAMES {
                    return ParsedImageMetrics::ExceedsDecodeBudget {
                        width,
                        height,
                        reason: format!(
                            "GIF animation frame count exceeds limit ({MAX_GIF_FRAMES} frames); preview disabled"
                        ),
                    };
                }
                if pos.checked_add(9).is_none_or(|end| end > bytes.len()) {
                    return ParsedImageMetrics::Corrupted(
                        "truncated GIF image descriptor".to_string(),
                    );
                }
                let frame_w = u32::from(u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]));
                let frame_h = u32::from(u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]));
                let frame_packed = bytes[pos + 8];
                pos += 9;
                if frame_w == 0 || frame_h == 0 {
                    return ParsedImageMetrics::Corrupted(
                        "invalid zero GIF frame dimensions".to_string(),
                    );
                }
                let frame_pixels = match u64::from(frame_w).checked_mul(u64::from(frame_h)) {
                    Some(p) => p,
                    None => {
                        return ParsedImageMetrics::ExceedsDecodeBudget {
                            width,
                            height,
                            reason: "GIF frame pixel count overflow".to_string(),
                        };
                    }
                };
                total_frame_pixels = match total_frame_pixels.checked_add(frame_pixels) {
                    Some(acc) if acc <= MAX_IMAGE_DECODE_PIXELS => acc,
                    _ => {
                        return ParsedImageMetrics::ExceedsDecodeBudget {
                            width,
                            height,
                            reason: format!(
                                "GIF cumulative multi-frame pixels exceed decode budget ({MAX_IMAGE_DECODE_PIXELS} pixels); preview disabled"
                            ),
                        };
                    }
                };
                if (frame_packed & 0x80) != 0 {
                    let lct_bytes = 3usize << ((frame_packed & 0x07) + 1);
                    pos = match pos.checked_add(lct_bytes) {
                        Some(end) if end <= bytes.len() => end,
                        _ => {
                            return ParsedImageMetrics::Corrupted(
                                "truncated GIF local color table".to_string(),
                            );
                        }
                    };
                }
                if pos >= bytes.len() {
                    return ParsedImageMetrics::Corrupted(
                        "truncated GIF LZW code size".to_string(),
                    );
                }
                let lzw_min_code = bytes[pos];
                if !(2..=12).contains(&lzw_min_code) {
                    return ParsedImageMetrics::Corrupted(
                        "invalid GIF LZW min code size".to_string(),
                    );
                }
                pos += 1;
                pos = match skip_gif_sub_blocks(bytes, pos) {
                    Ok(next) => next,
                    Err(err) => return ParsedImageMetrics::Corrupted(err),
                };
            }
            0x21 => {
                if pos >= bytes.len() {
                    return ParsedImageMetrics::Corrupted(
                        "truncated GIF extension block".to_string(),
                    );
                }
                pos += 1;
                pos = match skip_gif_sub_blocks(bytes, pos) {
                    Ok(next) => next,
                    Err(err) => return ParsedImageMetrics::Corrupted(err),
                };
            }
            0x00 => {
                // 容忍规范外的零填充字节继续向后查找 Trailer
                continue;
            }
            _ => {
                return ParsedImageMetrics::Corrupted(
                    "invalid GIF block introducer byte".to_string(),
                );
            }
        }
    }

    if !saw_trailer {
        return ParsedImageMetrics::Corrupted(
            "truncated GIF stream missing 0x3B trailer".to_string(),
        );
    }

    ParsedImageMetrics::Ok {
        width,
        height,
        total_decode_pixels: total_frame_pixels.max(screen_pixels),
        unsafe_reason: None,
    }
}

/// 解析 ICO（ICONDIR + ICONDIRENTRY；核对条目上限、完整载荷边界、内嵌 PNG/DIB 头合法性与累计像素预算，P1-04 / P1-05）
fn parse_ico_dimensions(bytes: &[u8], is_prefix_only: bool) -> ParsedImageMetrics {
    if !has_image_magic(bytes, ImageFormat::Ico) {
        return ParsedImageMetrics::Corrupted("missing ICO ICONDIR header".to_string());
    }
    let count = usize::from(u16::from_le_bytes([bytes[4], bytes[5]]));
    if count == 0 {
        return ParsedImageMetrics::Corrupted("ICO contains zero directory entries".to_string());
    }
    if count > MAX_ICO_DIRECTORY_ENTRIES {
        let (hint_w, hint_h) = if bytes.len() >= 22 {
            let w = if bytes[6] == 0 {
                256
            } else {
                u32::from(bytes[6])
            };
            let h = if bytes[7] == 0 {
                256
            } else {
                u32::from(bytes[7])
            };
            (w, h)
        } else {
            (0, 0)
        };
        return ParsedImageMetrics::ExceedsDecodeBudget {
            width: hint_w,
            height: hint_h,
            reason: format!(
                "ICO entry count ({count}) exceeds limit ({MAX_ICO_DIRECTORY_ENTRIES} entries); preview disabled"
            ),
        };
    }
    let dir_bytes = match count.checked_mul(16) {
        Some(v) => v,
        None => return ParsedImageMetrics::Corrupted("ICO directory size overflow".to_string()),
    };
    let dir_end = match 6usize.checked_add(dir_bytes) {
        Some(v) => v,
        None => return ParsedImageMetrics::Corrupted("ICO header offset overflow".to_string()),
    };
    if dir_end > bytes.len() {
        return ParsedImageMetrics::Corrupted("truncated ICO ICONDIRENTRY table".to_string());
    }

    let mut best: Option<(u32, u32, u64)> = None;
    let mut total_pixels: u64 = 0;

    for i in 0..count {
        let entry_off = 6 + i * 16;
        let raw_w = bytes[entry_off];
        let raw_h = bytes[entry_off + 1];
        // ICO 规范：宽度或高度字段为 0 表示 256 像素
        let mut width = if raw_w == 0 { 256 } else { u32::from(raw_w) };
        let mut height = if raw_h == 0 { 256 } else { u32::from(raw_h) };
        let bytes_in_res = u64::from(u32::from_le_bytes([
            bytes[entry_off + 8],
            bytes[entry_off + 9],
            bytes[entry_off + 10],
            bytes[entry_off + 11],
        ]));
        let image_offset = u64::from(u32::from_le_bytes([
            bytes[entry_off + 12],
            bytes[entry_off + 13],
            bytes[entry_off + 14],
            bytes[entry_off + 15],
        ]));

        if bytes_in_res == 0 || image_offset < dir_end as u64 {
            return ParsedImageMetrics::Corrupted(
                "invalid ICO entry offset or byte count".to_string(),
            );
        }
        if !is_prefix_only {
            let entry_end = match image_offset.checked_add(bytes_in_res) {
                Some(end) if end <= bytes.len() as u64 => end,
                _ => {
                    return ParsedImageMetrics::Corrupted(
                        "ICO entry image payload exceeds file bounds".to_string(),
                    );
                }
            };
            let start_usize = match usize::try_from(image_offset) {
                Ok(v) => v,
                Err(_) => {
                    return ParsedImageMetrics::Corrupted(
                        "ICO entry offset exceeds usize".to_string(),
                    );
                }
            };
            let end_usize = match usize::try_from(entry_end) {
                Ok(v) => v,
                Err(_) => {
                    return ParsedImageMetrics::Corrupted(
                        "ICO entry end offset exceeds usize".to_string(),
                    );
                }
            };
            let entry_payload = &bytes[start_usize..end_usize];
            if has_image_magic(entry_payload, ImageFormat::Png) {
                match parse_png_dimensions(entry_payload, false) {
                    Ok((png_w, png_h)) => {
                        width = png_w;
                        height = png_h;
                    }
                    Err(err) => {
                        return ParsedImageMetrics::Corrupted(format!(
                            "corrupted PNG payload inside ICO entry #{i}: {err}"
                        ));
                    }
                }
            } else {
                // BMP DIB 载荷基础头校验（至少 40 字节 BITMAPINFOHEADER 且宽高有效）
                if entry_payload.len() < 40 {
                    return ParsedImageMetrics::Corrupted(format!(
                        "truncated BMP DIB payload inside ICO entry #{i}"
                    ));
                }
                let dib_size = u32::from_le_bytes([
                    entry_payload[0],
                    entry_payload[1],
                    entry_payload[2],
                    entry_payload[3],
                ]);
                let dib_w = i32::from_le_bytes([
                    entry_payload[4],
                    entry_payload[5],
                    entry_payload[6],
                    entry_payload[7],
                ]);
                let dib_h = i32::from_le_bytes([
                    entry_payload[8],
                    entry_payload[9],
                    entry_payload[10],
                    entry_payload[11],
                ]);
                if !matches!(dib_size, 40 | 52 | 56 | 108 | 124)
                    || (dib_size as usize) > entry_payload.len()
                    || dib_w <= 0
                    || dib_h == 0
                {
                    return ParsedImageMetrics::Corrupted(format!(
                        "invalid BMP DIB header inside ICO entry #{i}"
                    ));
                }
            }
        }

        let area = match u64::from(width).checked_mul(u64::from(height)) {
            Some(a) => a,
            None => {
                return ParsedImageMetrics::ExceedsDecodeBudget {
                    width,
                    height,
                    reason: "ICO entry pixel area overflow".to_string(),
                };
            }
        };
        total_pixels = match total_pixels.checked_add(area) {
            Some(acc) => acc,
            None => {
                return ParsedImageMetrics::ExceedsDecodeBudget {
                    width,
                    height,
                    reason: "ICO cumulative pixel budget overflow".to_string(),
                };
            }
        };

        let replace = match best {
            None => true,
            Some((best_w, _, best_area)) => {
                area > best_area || (area == best_area && width > best_w)
            }
        };
        if replace {
            best = Some((width, height, area));
        }
    }

    match best {
        Some((w, h, _)) => {
            if total_pixels > MAX_IMAGE_DECODE_PIXELS {
                return ParsedImageMetrics::ExceedsDecodeBudget {
                    width: w,
                    height: h,
                    reason: format!(
                        "ICO cumulative entry pixels ({total_pixels}) exceed decode budget ({MAX_IMAGE_DECODE_PIXELS}); preview disabled"
                    ),
                };
            }
            ParsedImageMetrics::Ok {
                width: w,
                height: h,
                total_decode_pixels: total_pixels,
                unsafe_reason: None,
            }
        }
        None => ParsedImageMetrics::Corrupted("no valid ICO entries found".to_string()),
    }
}

/// SVG 解析与安全审计结果
struct SvgInspection {
    width: u32,
    height: u32,
    unsafe_reason: Option<String>,
}

/// 跳过 SVG 前导空白、XML 声明、注释与 `<!DOCTYPE ...>`（支持嵌套 `[...]` 子集）
fn skip_xml_prolog(mut s: &str) -> &str {
    s = s.strip_prefix('\u{FEFF}').unwrap_or(s);
    for _ in 0..64 {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("<?") {
            let Some(end) = rest.find("?>") else {
                break;
            };
            s = &rest[end + 2..];
        } else if let Some(rest) = s.strip_prefix("<!--") {
            let Some(end) = rest.find("-->") else {
                break;
            };
            s = &rest[end + 3..];
        } else if s.len() >= 9 && s.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
            let bytes = s.as_bytes();
            let mut idx = 9usize;
            let mut bracket_depth = 0usize;
            let mut quote: Option<u8> = None;
            let mut closed_end = None;
            while idx < bytes.len() {
                let b = bytes[idx];
                if let Some(q) = quote {
                    if b == q {
                        quote = None;
                    }
                } else {
                    match b {
                        b'"' | b'\'' => quote = Some(b),
                        b'[' => bracket_depth = bracket_depth.saturating_add(1),
                        b']' => bracket_depth = bracket_depth.saturating_sub(1),
                        b'>' if bracket_depth == 0 => {
                            closed_end = Some(idx + 1);
                            break;
                        }
                        _ => {}
                    }
                }
                idx += 1;
            }
            let Some(end_idx) = closed_end else {
                break;
            };
            s = &s[end_idx..];
        } else {
            break;
        }
    }
    s.trim_start()
}

fn has_svg_root_element(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.contains(&0) {
        return false;
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(valid) => valid,
        Err(err) => {
            // 对截断前缀嗅探（例如 64 KiB 尾部切在 UTF-8 字符中间）容忍尾部半字符
            if err.error_len().is_some() || err.valid_up_to() == 0 {
                return false;
            }
            match std::str::from_utf8(&bytes[..err.valid_up_to()]) {
                Ok(prefix) => prefix,
                Err(_) => return false,
            }
        }
    };
    let after_prolog = skip_xml_prolog(text);
    let rest_bytes = after_prolog.as_bytes();
    if rest_bytes.len() < 4 || !rest_bytes[..4].eq_ignore_ascii_case(b"<svg") {
        return false;
    }
    rest_bytes
        .get(4)
        .is_some_and(|&next| next.is_ascii_whitespace() || next == b'>' || next == b'/')
}

/// 在 XML 起始标签 `<tag ...>` 中定位闭合 `>`（跳过单/双引号内部字符）
fn find_xml_tag_close(tag_slice: &str) -> Option<usize> {
    let bytes = tag_slice.as_bytes();
    let mut idx = 1usize;
    let mut quote: Option<u8> = None;
    while idx < bytes.len() {
        let b = bytes[idx];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

/// 有界解析单个 XML 起始标签内的属性 `(name, raw_value)`（超预算立即中断，防属性炸弹）
fn parse_xml_tag_attributes_bounded(
    attrs_region: &str,
    max_attrs: usize,
) -> Result<Vec<(String, String)>, String> {
    let bytes = attrs_region.as_bytes();
    let mut attrs = Vec::new();
    let mut idx = 0usize;

    while idx < bytes.len() {
        while idx < bytes.len()
            && (bytes[idx].is_ascii_whitespace() || bytes[idx] == b'/' || bytes[idx] == b'>')
        {
            idx += 1;
        }
        if idx >= bytes.len() {
            break;
        }

        if attrs.len() >= max_attrs {
            return Err(
                "SVG preview blocked by security policy: exceeded SVG attribute scan budget"
                    .to_string(),
            );
        }

        let name_start = idx;
        while idx < bytes.len()
            && !bytes[idx].is_ascii_whitespace()
            && !matches!(bytes[idx], b'=' | b'/' | b'>' | b'"' | b'\'')
        {
            idx += 1;
        }
        if idx == name_start {
            idx += 1;
            continue;
        }
        let name = attrs_region[name_start..idx].to_string();

        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] != b'=' {
            attrs.push((name, String::new()));
            continue;
        }
        idx += 1;
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() {
            attrs.push((name, String::new()));
            break;
        }

        let value = if matches!(bytes[idx], b'"' | b'\'') {
            let quote = bytes[idx];
            idx += 1;
            let val_start = idx;
            while idx < bytes.len() && bytes[idx] != quote {
                idx += 1;
            }
            let val = attrs_region[val_start..idx].to_string();
            if idx < bytes.len() {
                idx += 1;
            }
            val
        } else {
            let val_start = idx;
            while idx < bytes.len()
                && !bytes[idx].is_ascii_whitespace()
                && !matches!(bytes[idx], b'/' | b'>')
            {
                idx += 1;
            }
            attrs_region[val_start..idx].to_string()
        };

        attrs.push((name, value));
    }

    Ok(attrs)
}

/// 解析单个 XML 起始标签内的全部属性 `(name, raw_value)`（受全局属性预算保护）
fn parse_xml_tag_attributes(attrs_region: &str) -> Vec<(String, String)> {
    parse_xml_tag_attributes_bounded(attrs_region, MAX_SVG_ATTRIBUTES).unwrap_or_default()
}

fn parse_svg_length_px(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.ends_with('%') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let (num_str, factor) = if let Some(v) = lower.strip_suffix("px") {
        (v, 1.0)
    } else if let Some(v) = lower.strip_suffix("pt") {
        (v, 96.0 / 72.0)
    } else if let Some(v) = lower.strip_suffix("pc") {
        (v, 16.0)
    } else if let Some(v) = lower.strip_suffix("in") {
        (v, 96.0)
    } else if let Some(v) = lower.strip_suffix("cm") {
        (v, 96.0 / 2.54)
    } else if let Some(v) = lower.strip_suffix("mm") {
        (v, 96.0 / 25.4)
    } else {
        (lower.as_str(), 1.0)
    };
    let val = num_str.trim().parse::<f64>().ok()?;
    let px = val * factor;
    if px.is_finite() && px > 0.0 && px <= 16_777_216.0 {
        Some(px)
    } else {
        None
    }
}

fn parse_svg_viewbox(raw: &str) -> Option<(f64, f64)> {
    let nums: Vec<f64> = raw
        .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok())
        .collect::<Option<Vec<f64>>>()?;
    if nums.len() != 4 {
        return None;
    }
    let w = nums[2];
    let h = nums[3];
    let valid_dim = |v: f64| v.is_finite() && v > 0.0 && v <= 16_777_216.0;
    if valid_dim(w) && valid_dim(h) {
        Some((w, h))
    } else {
        None
    }
}

fn f64_px_to_u32(px: f64) -> u32 {
    if !px.is_finite() || px <= 0.0 {
        return 0;
    }
    let clamped = px.round().clamp(1.0, 16_777_216.0);
    clamped as u32
}

/// 线性复杂度解码常见 XML 命名/数字实体（P1-03：单次 `;` 扫描限定 64 字节窗口，彻底消除二次复杂度）
fn decode_xml_entities_for_audit(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        if bytes[idx] == b'&' {
            let search_end = (idx + 1 + MAX_SVG_ENTITY_SCAN_WINDOW).min(bytes.len());
            if let Some(rel_semi) = bytes[idx + 1..search_end]
                .iter()
                .position(|&b| b == b';')
                .filter(|&pos| pos > 0 && pos <= 16)
            {
                let entity = &input[idx + 1..idx + 1 + rel_semi];
                let decoded = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else if entity.eq_ignore_ascii_case("amp") {
                    Some('&')
                } else if entity.eq_ignore_ascii_case("lt") {
                    Some('<')
                } else if entity.eq_ignore_ascii_case("gt") {
                    Some('>')
                } else if entity.eq_ignore_ascii_case("quot") {
                    Some('"')
                } else if entity.eq_ignore_ascii_case("apos") {
                    Some('\'')
                } else {
                    None
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    idx += rel_semi + 2;
                    continue;
                }
            }
        }
        if let Some(ch) = input[idx..].chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

/// 剥除 CSS `/*...*/` 注释并解码反斜杠转义（防止 `u/*x*/rl(...)` 或 `\75rl(...)` 绕过安全审计）
fn normalize_css_for_audit(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut idx = 0usize;

    while idx < bytes.len() {
        // 剥除 CSS 块注释
        if bytes[idx] == b'/' && idx + 1 < bytes.len() && bytes[idx + 1] == b'*' {
            if let Some(rel_end) = input[idx + 2..].find("*/") {
                idx += 2 + rel_end + 2;
                continue;
            }
            break;
        }
        // 解码 CSS 反斜杠转义（1~6 位十六进制 + 可选单个空白，或普通单字符转义）
        if bytes[idx] == b'\\' && idx + 1 < bytes.len() {
            let mut hex_end = idx + 1;
            let max_hex_end = (idx + 7).min(bytes.len());
            while hex_end < max_hex_end && bytes[hex_end].is_ascii_hexdigit() {
                hex_end += 1;
            }
            if hex_end > idx + 1 {
                if let Ok(code) = u32::from_str_radix(&input[idx + 1..hex_end], 16) {
                    if let Some(ch) = char::from_u32(code) {
                        out.push(ch);
                    }
                }
                idx = hex_end;
                if idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                    if bytes[idx] == b'\r' && idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                        idx += 2;
                    } else {
                        idx += 1;
                    }
                }
                continue;
            }
            idx += 1;
            if let Some(ch) = input[idx..].chars().next() {
                out.push(ch);
                idx += ch.len_utf8();
            }
            continue;
        }
        if let Some(ch) = input[idx..].chars().next() {
            out.push(ch);
            idx += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn contains_disallowed_uri_scheme(decoded_value: &str) -> bool {
    let compact: String = decoded_value
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace() && !ch.is_control())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    compact.contains("javascript:")
        || compact.contains("vbscript:")
        || compact.contains("livescript:")
        || compact.contains("file:")
        || compact.contains("data:")
        || compact.contains("blob:")
        || compact.contains("filesystem:")
        || compact.contains("ws:")
        || compact.contains("wss:")
        || compact.contains("about:")
}

/// 检测文本中是否包含指向外部资源（非 `#id` 内部片段）的 CSS `url(...)` 或危险 CSS 构造
fn contains_external_css_url(decoded_text: &str) -> bool {
    let normalized = normalize_css_for_audit(decoded_text);
    let lower = normalized.to_ascii_lowercase();
    if lower.contains("@import")
        || lower.contains("@namespace")
        || lower.contains("expression(")
        || lower.contains("behavior:")
        || lower.contains("-moz-binding")
        || lower.contains("image-set(")
    {
        return true;
    }

    let bytes = lower.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        let Some(rel) = lower[idx..].find("url") else {
            break;
        };
        let pos = idx + rel;
        let boundary_ok = pos == 0
            || (!bytes[pos - 1].is_ascii_alphanumeric()
                && bytes[pos - 1] != b'_'
                && bytes[pos - 1] != b'-');
        idx = pos + 3;
        if !boundary_ok {
            continue;
        }
        let mut scan = idx;
        while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
            scan += 1;
        }
        if scan >= bytes.len() || bytes[scan] != b'(' {
            continue;
        }
        let inner_start = scan + 1;
        let Some(rel_close) = lower[inner_start..].find(')') else {
            return true;
        };
        let target = lower[inner_start..inner_start + rel_close]
            .trim()
            .trim_matches(|ch| matches!(ch, '"' | '\''))
            .trim();
        if !target.is_empty() && !target.starts_with('#') {
            return true;
        }
        idx = inner_start + rel_close + 1;
    }

    false
}

fn contains_external_url_scheme(decoded_value: &str) -> bool {
    let lower = decoded_value.to_ascii_lowercase();
    let trimmed = lower.trim();
    lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("ftp://")
        || trimmed.starts_with("//")
        || lower.contains(" //")
}

fn is_allowed_xml_namespace_uri(value: &str) -> bool {
    let trimmed = value.trim();
    matches!(
        trimmed,
        "http://www.w3.org/2000/svg"
            | "https://www.w3.org/2000/svg"
            | "http://www.w3.org/1999/xlink"
            | "https://www.w3.org/1999/xlink"
            | "http://www.w3.org/XML/1998/namespace"
            | "http://www.w3.org/2000/xmlns/"
            | "http://www.w3.org/2001/xml-events"
            | "http://www.w3.org/1999/xhtml"
            | "http://purl.org/dc/elements/1.1/"
            | "http://creativecommons.org/ns#"
            | "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
            | "http://www.inkscape.org/namespaces/inkscape"
            | "http://sodipodi.sourceforge.net/DTD/sodipodi-0.dtd"
            | "http://www.serif.com/"
            | "http://ns.adobe.com/AdobeIllustrator/10.0/"
            | "http://ns.adobe.com/AdobeSVGViewerExtensions/3.0/"
    )
}

fn is_event_handler_attr(attr_name_lower: &str) -> bool {
    let local = attr_name_lower
        .rsplit(':')
        .next()
        .unwrap_or(attr_name_lower);
    attr_name_lower == "ev:event"
        || (local.len() >= 3
            && local.starts_with("on")
            && local[2..].bytes().all(|b| b.is_ascii_alphabetic()))
}

fn is_reference_attr(attr_name_lower: &str) -> bool {
    let local = attr_name_lower
        .rsplit(':')
        .next()
        .unwrap_or(attr_name_lower);
    matches!(
        local,
        "href"
            | "src"
            | "action"
            | "formaction"
            | "poster"
            | "background"
            | "cite"
            | "data"
            | "ping"
            | "srcset"
    )
}

fn is_disallowed_svg_element(local_tag_name: &str) -> bool {
    matches!(
        local_tag_name,
        "script"
            | "foreignobject"
            | "iframe"
            | "embed"
            | "object"
            | "applet"
            | "handler"
            | "animate"
            | "set"
            | "animatetransform"
            | "animatemotion"
            | "animatecolor"
            | "mpath"
            | "discard"
            | "feimage"
            | "audio"
            | "video"
            | "canvas"
            | "link"
            | "meta"
            | "base"
            | "form"
            | "input"
            | "button"
            | "textarea"
    )
}

/// 严格线性复杂度安全审计 SVG 全文（P1-02 + P1-03）：
/// 拦截任意 `<!DOCTYPE`/`<!ENTITY`/DTD 声明、脚本/动画/动态元素、事件属性、`javascript:`/`data:` 非安全 URI、外链 CSS 与扫描超限
fn audit_svg_security(text: &str) -> Option<String> {
    if text.len() > MAX_SVG_AUDIT_BYTES {
        return Some(
            "SVG preview blocked by security policy: SVG exceeds audit byte budget".to_string(),
        );
    }

    // `to_ascii_lowercase` 严格保持每个 UTF-8 字符的字节长度不变，索引与 `text` 一一对应
    let lower_full = text.to_ascii_lowercase();
    if lower_full.contains("<!doctype") {
        return Some(
            "SVG preview blocked by security policy: disallowed <!DOCTYPE> declaration".to_string(),
        );
    }
    if lower_full.contains("<!entity") {
        return Some(
            "SVG preview blocked by security policy: disallowed <!ENTITY> declaration".to_string(),
        );
    }
    if lower_full.contains("<!element")
        || lower_full.contains("<!attlist")
        || lower_full.contains("<!notation")
    {
        return Some(
            "SVG preview blocked by security policy: disallowed DTD declaration".to_string(),
        );
    }
    if lower_full.contains("<?xml-stylesheet") {
        return Some(
            "SVG preview blocked by security policy: disallowed <?xml-stylesheet?> external stylesheet"
                .to_string(),
        );
    }

    let bytes = text.as_bytes();
    let mut idx = 0usize;
    let mut elements_seen = 0usize;
    let mut attrs_seen = 0usize;
    let mut style_blocks_seen = 0usize;
    let mut style_bytes_seen = 0usize;

    while idx < bytes.len() {
        let Some(rel_lt) = text[idx..].find('<') else {
            break;
        };
        let tag_start = idx + rel_lt;
        let rest = &text[tag_start..];
        let rest_lower = &lower_full[tag_start..];

        // 注释必须正常闭合
        if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                return Some(
                    "SVG preview blocked by security policy: unclosed XML comment".to_string(),
                );
            };
            idx = tag_start + end + 3;
            continue;
        }

        // CDATA 必须正常闭合，且内部同样执行脚本与外链审计
        if rest_lower.starts_with("<![cdata[") {
            let Some(end) = rest.find("]]>") else {
                return Some(
                    "SVG preview blocked by security policy: unclosed CDATA section".to_string(),
                );
            };
            let cdata_body = decode_xml_entities_for_audit(&rest[9..end]);
            let cdata_lower = cdata_body.to_ascii_lowercase();
            if cdata_lower.contains("<script")
                || contains_disallowed_uri_scheme(&cdata_body)
                || contains_external_css_url(&cdata_body)
                || contains_external_url_scheme(&cdata_body)
            {
                return Some(
                    "SVG preview blocked by security policy: disallowed active content inside CDATA"
                        .to_string(),
                );
            }
            idx = tag_start + end + 3;
            continue;
        }

        // 仅允许标准 `<?xml ...?>` 声明，拒绝其他所有处理指令
        if rest.starts_with("<?") {
            let Some(end) = rest.find("?>") else {
                return Some(
                    "SVG preview blocked by security policy: unclosed XML processing instruction"
                        .to_string(),
                );
            };
            let is_xml_decl = rest_lower.starts_with("<?xml")
                && rest
                    .as_bytes()
                    .get(5)
                    .is_some_and(|&b| b.is_ascii_whitespace() || b == b'?');
            if !is_xml_decl {
                return Some(
                    "SVG preview blocked by security policy: disallowed XML processing instruction"
                        .to_string(),
                );
            }
            idx = tag_start + end + 2;
            continue;
        }

        // 拒绝除注释与 CDATA 外的一切 `<!...` 声明（涵盖所有 DTD 变体）
        if rest.starts_with("<!") {
            return Some(
                "SVG preview blocked by security policy: disallowed <!...> declaration".to_string(),
            );
        }

        let Some(close_rel) = find_xml_tag_close(rest) else {
            return Some("SVG preview blocked by security policy: unclosed XML tag".to_string());
        };

        elements_seen += 1;
        if elements_seen > MAX_SVG_ELEMENTS {
            return Some(
                "SVG preview blocked by security policy: exceeded SVG element scan budget"
                    .to_string(),
            );
        }

        let tag_inner = &rest[1..close_rel];
        let trimmed_inner = tag_inner.trim_start();
        let is_closing = trimmed_inner.starts_with('/');
        let name_region = trimmed_inner.trim_start_matches('/').trim_start();
        let name_end = name_region
            .find(|ch: char| ch.is_ascii_whitespace() || ch == '/')
            .unwrap_or(name_region.len());
        let raw_tag_name = &name_region[..name_end];
        let local_tag_name = raw_tag_name
            .rsplit(':')
            .next()
            .unwrap_or(raw_tag_name)
            .to_ascii_lowercase();

        if is_disallowed_svg_element(&local_tag_name) {
            return Some(format!(
                "SVG preview blocked by security policy: disallowed <{local_tag_name}> element"
            ));
        }

        if !is_closing {
            let attrs_region = &name_region[name_end..];
            let remaining_attr_budget = MAX_SVG_ATTRIBUTES.saturating_sub(attrs_seen);
            let parsed_attrs =
                match parse_xml_tag_attributes_bounded(attrs_region, remaining_attr_budget) {
                    Ok(attrs) => attrs,
                    Err(budget_err) => return Some(budget_err),
                };
            attrs_seen = attrs_seen.saturating_add(parsed_attrs.len());

            for (attr_name, raw_val) in parsed_attrs {
                let attr_lower = attr_name.to_ascii_lowercase();
                if is_event_handler_attr(&attr_lower) {
                    return Some(format!(
                        "SVG preview blocked by security policy: disallowed event attribute '{attr_lower}'"
                    ));
                }
                if attr_lower == "xml:base" {
                    return Some(
                        "SVG preview blocked by security policy: disallowed 'xml:base' attribute"
                            .to_string(),
                    );
                }

                let decoded_val = decode_xml_entities_for_audit(&raw_val);
                let normalized_css_val = normalize_css_for_audit(&decoded_val);

                if contains_disallowed_uri_scheme(&decoded_val)
                    || contains_disallowed_uri_scheme(&normalized_css_val)
                {
                    return Some(format!(
                        "SVG preview blocked by security policy: disallowed URI scheme in '{attr_lower}'"
                    ));
                }

                if attr_lower == "xmlns" || attr_lower.starts_with("xmlns:") {
                    let ns_val = decoded_val.trim();
                    if !ns_val.is_empty() && !is_allowed_xml_namespace_uri(ns_val) {
                        return Some(format!(
                            "SVG preview blocked by security policy: untrusted namespace URI in '{attr_lower}'"
                        ));
                    }
                    continue;
                }

                if is_reference_attr(&attr_lower) {
                    let trimmed_val = decoded_val.trim();
                    if !trimmed_val.is_empty() && !trimmed_val.starts_with('#') {
                        return Some(format!(
                            "SVG preview blocked by security policy: external or dynamic reference in '{attr_lower}'"
                        ));
                    }
                }

                if contains_external_css_url(&decoded_val) {
                    return Some(format!(
                        "SVG preview blocked by security policy: external or unsafe CSS in '{attr_lower}'"
                    ));
                }

                if contains_external_url_scheme(&decoded_val)
                    || contains_external_url_scheme(&normalized_css_val)
                {
                    return Some(format!(
                        "SVG preview blocked by security policy: external URL reference in '{attr_lower}'"
                    ));
                }
            }

            // 线性审计 `<style>...</style>` 内联样式块（复用 `lower_full`，绝不对剩余全文重复小写拷贝）
            if local_tag_name == "style" && !tag_inner.trim_end().ends_with('/') {
                style_blocks_seen += 1;
                if style_blocks_seen > MAX_SVG_STYLE_BLOCKS {
                    return Some(
                        "SVG preview blocked by security policy: exceeded SVG style block scan budget"
                            .to_string(),
                    );
                }
                let style_body_start = tag_start + close_rel + 1;
                let Some(body_end) = lower_full[style_body_start..].find("</style") else {
                    return Some(
                        "SVG preview blocked by security policy: unclosed <style> element"
                            .to_string(),
                    );
                };
                style_bytes_seen = style_bytes_seen.saturating_add(body_end);
                if style_bytes_seen > MAX_SVG_STYLE_TOTAL_BYTES {
                    return Some(
                        "SVG preview blocked by security policy: exceeded SVG style byte scan budget"
                            .to_string(),
                    );
                }

                let mut raw_style_body = &text[style_body_start..style_body_start + body_end];
                let trimmed_style = raw_style_body.trim();
                if trimmed_style.len() >= 12
                    && trimmed_style.as_bytes()[..9].eq_ignore_ascii_case(b"<![cdata[")
                    && trimmed_style.ends_with("]]>")
                {
                    raw_style_body = &trimmed_style[9..trimmed_style.len() - 3];
                }
                let style_body = decode_xml_entities_for_audit(raw_style_body);
                let normalized_style = normalize_css_for_audit(&style_body);
                if contains_disallowed_uri_scheme(&style_body)
                    || contains_disallowed_uri_scheme(&normalized_style)
                    || contains_external_css_url(&style_body)
                    || contains_external_url_scheme(&style_body)
                    || contains_external_url_scheme(&normalized_style)
                {
                    return Some(
                        "SVG preview blocked by security policy: disallowed external or script CSS inside <style>"
                            .to_string(),
                    );
                }

                let close_tag_start = style_body_start + body_end;
                let Some(close_tag_rel) = find_xml_tag_close(&text[close_tag_start..]) else {
                    return Some(
                        "SVG preview blocked by security policy: unclosed </style> closing tag"
                            .to_string(),
                    );
                };
                idx = close_tag_start + close_tag_rel + 1;
                continue;
            }
        }

        idx = tag_start + close_rel + 1;
    }

    None
}

/// 解析 SVG 根元素尺寸并执行完整安全审计
fn parse_and_audit_svg(bytes: &[u8], is_prefix_only: bool) -> Result<SvgInspection, String> {
    if bytes.is_empty() || bytes.contains(&0) {
        return Err("invalid binary bytes in SVG".to_string());
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(valid) => valid,
        Err(err) if is_prefix_only && err.error_len().is_none() && err.valid_up_to() > 0 => {
            std::str::from_utf8(&bytes[..err.valid_up_to()])
                .map_err(|_| "invalid UTF-8 in SVG prefix".to_string())?
        }
        Err(_) => return Err("invalid UTF-8 encoding in SVG".to_string()),
    };

    let after_prolog = skip_xml_prolog(text);
    if after_prolog.len() < 4 || !after_prolog.as_bytes()[..4].eq_ignore_ascii_case(b"<svg") {
        return Err("missing <svg> root element".to_string());
    }
    let Some(open_close_idx) = find_xml_tag_close(after_prolog) else {
        return Err("unclosed <svg> opening tag".to_string());
    };

    let open_tag_inner = &after_prolog[4..open_close_idx];
    let is_self_closing = open_tag_inner.trim_end().ends_with('/');
    if !is_prefix_only && !is_self_closing {
        let lower_rest = after_prolog[open_close_idx + 1..].to_ascii_lowercase();
        if !lower_rest.contains("</svg") {
            return Err("missing </svg> closing tag".to_string());
        }
    }

    let attrs = parse_xml_tag_attributes(open_tag_inner);
    let mut width_px: Option<f64> = None;
    let mut height_px: Option<f64> = None;
    let mut viewbox_dims: Option<(f64, f64)> = None;

    for (name, raw_val) in attrs {
        if name.eq_ignore_ascii_case("width") {
            width_px = parse_svg_length_px(&raw_val);
        } else if name.eq_ignore_ascii_case("height") {
            height_px = parse_svg_length_px(&raw_val);
        } else if name.eq_ignore_ascii_case("viewBox") {
            viewbox_dims = parse_svg_viewbox(&raw_val);
        }
    }

    let (width, height) = match (width_px, height_px, viewbox_dims) {
        (Some(w), Some(h), _) => (f64_px_to_u32(w), f64_px_to_u32(h)),
        (Some(w), None, Some((vb_w, vb_h))) => {
            let scaled_h = w * (vb_h / vb_w);
            (f64_px_to_u32(w), f64_px_to_u32(scaled_h))
        }
        (None, Some(h), Some((vb_w, vb_h))) => {
            let scaled_w = h * (vb_w / vb_h);
            (f64_px_to_u32(scaled_w), f64_px_to_u32(h))
        }
        (None, None, Some((vb_w, vb_h))) => (f64_px_to_u32(vb_w), f64_px_to_u32(vb_h)),
        (Some(w), None, None) => (f64_px_to_u32(w), 0),
        (None, Some(h), None) => (0, f64_px_to_u32(h)),
        (None, None, None) => (0, 0),
    };

    let unsafe_reason = if is_prefix_only {
        None
    } else {
        audit_svg_security(text)
    };
    Ok(SvgInspection {
        width,
        height,
        unsafe_reason,
    })
}

/// 纯只读安全读取工作区图片文件（<=10 MiB 全量加载；>10 MiB 恒定内存流式哈希并仅保留 64 KiB 头部；P1-01 打开后与读后身份复核防 TOCTOU）
fn read_worktree_image_source(
    canonical_worktree_root: &Path,
    rel_path: &Path,
) -> Result<Option<(u32, RawImageSource)>, AppError> {
    let Some(mut opened) =
        open_regular_worktree_file_safely(canonical_worktree_root, rel_path, false)?
    else {
        return Ok(None);
    };

    let mode = opened.mode;
    let initial_len = opened.opened_meta.len();
    let canonical_file = opened.canonical_path.clone();

    if initial_len <= MAX_IMAGE_PREVIEW_BYTES {
        let mut bytes = Vec::with_capacity(initial_len.min(64 * 1024) as usize);
        let mut limited = opened.file.take(MAX_IMAGE_PREVIEW_BYTES + 1);
        limited.read_to_end(&mut bytes).map_err(|err| {
            AppError::io_error(format!(
                "Failed to read worktree image file {}: {err}",
                canonical_file.display()
            ))
        })?;
        let mut inner_file = limited.into_inner();
        if (bytes.len() as u64) <= MAX_IMAGE_PREVIEW_BYTES {
            verify_opened_worktree_file_identity(
                &inner_file,
                canonical_worktree_root,
                rel_path,
                &canonical_file,
                &opened.opened_meta,
            )?;
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let fingerprint = format!("sha256:{}", hasher.finalize_hex());
            let byte_size = bytes.len() as u64;
            return Ok(Some((
                mode,
                RawImageSource::InMemory {
                    bytes,
                    byte_size,
                    fingerprint,
                },
            )));
        }
        // 读取瞬间文件增长超过 10 MiB：将已读字节流式计入指纹并继续消费剩余字节，仅保留 64 KiB 头部
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let prefix = bytes[..bytes.len().min(IMAGE_HEADER_SNIFF_BYTES)].to_vec();
        let mut total_read = bytes.len() as u64;
        drop(bytes);
        let mut buf = [0u8; 16 * 1024];
        while total_read < MAX_OVERSIZED_IMAGE_HASH_BYTES {
            match inner_file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    total_read = total_read.saturating_add(n as u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed streaming oversized image {}: {err}",
                        canonical_file.display()
                    )));
                }
            }
        }
        let fingerprint = format!("sha256:{}", hasher.finalize_hex());
        return Ok(Some((
            mode,
            RawImageSource::Oversized {
                prefix,
                byte_size: total_read.max(initial_len),
                fingerprint,
            },
        )));
    }

    // > 10 MiB：恒定 16 KiB 缓冲流式计算精确指纹，并仅保留前 64 KiB 解析魔数与尺寸
    let mut prefix = Vec::with_capacity(IMAGE_HEADER_SNIFF_BYTES);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total_read = 0u64;
    while total_read < MAX_OVERSIZED_IMAGE_HASH_BYTES {
        match opened.file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if prefix.len() < IMAGE_HEADER_SNIFF_BYTES {
                    let take = (IMAGE_HEADER_SNIFF_BYTES - prefix.len()).min(n);
                    prefix.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed streaming oversized worktree image {}: {err}",
                    canonical_file.display()
                )));
            }
        }
    }
    verify_opened_worktree_file_identity(
        &opened.file,
        canonical_worktree_root,
        rel_path,
        &canonical_file,
        &opened.opened_meta,
    )?;
    let byte_size = total_read.max(initial_len);
    if total_read < byte_size {
        hasher.update(b"\0oversized-capped\0");
        hasher.update(&byte_size.to_be_bytes());
    }
    let fingerprint = format!("sha256:{}", hasher.finalize_hex());
    Ok(Some((
        mode,
        RawImageSource::Oversized {
            prefix,
            byte_size,
            fingerprint,
        },
    )))
}

/// 受控超大 `git cat-file blob` 进程树 Drop 守卫（Future 被外部取消丢弃时兜底同步强杀整树）
struct OversizedCatFileTreeGuard {
    tree: Option<platform::ProcessTreeHandle>,
    completed_cleanly: bool,
}

impl Drop for OversizedCatFileTreeGuard {
    fn drop(&mut self) {
        if !self.completed_cleanly {
            if let Some(mut tree) = self.tree.take() {
                tree.drop_kill_sync();
            }
        }
    }
}

/// 纯只读从 Git 对象库严格读取已知存在的图片 blob（P1-06 + P1-11）：
/// - `<= 10 MiB` 全量读取；`> 10 MiB` 通过受超时/取消与进程树回收保护的异步管道流式哈希并仅保留 64 KiB 头部；
/// - 对象大小或正文读取失败一律返回明确结构化错误（`details.reason = "git_object_read_failed"`），绝不静默伪装成缺侧。
async fn read_git_blob_image_source_required(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    blob_oid: &str,
    side_label: &str,
    cancel: Option<&CancellationToken>,
) -> Result<RawImageSource, AppError> {
    let byte_size =
        read_git_object_size_strict(runner, binding, blob_oid, side_label, cancel).await?;

    if byte_size <= MAX_IMAGE_PREVIEW_BYTES {
        let args = [
            OsString::from("cat-file"),
            OsString::from("blob"),
            OsString::from(blob_oid),
        ];
        let output =
            run_readonly_git(runner, binding, &[], &args, cancel, READONLY_GIT_TIMEOUT).await?;
        if output.cancelled {
            return Err(AppError::cancelled(
                None,
                "Git image blob read cancelled",
                None,
                None,
            ));
        }
        if !output.success {
            return Err(AppError::git_error(
                format!(
                    "Failed to read {side_label} Git image blob '{blob_oid}': {}",
                    output.sanitized_stderr()
                ),
                output.status_code,
                Some(output.sanitized_stderr()),
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
                "exitCode": output.status_code,
                "stderr": output.sanitized_stderr(),
            })));
        }
        let mut hasher = Sha256::new();
        hasher.update(&output.stdout);
        let fingerprint = format!("sha256:{}", hasher.finalize_hex());
        let actual_size = output.stdout.len() as u64;
        return Ok(RawImageSource::InMemory {
            bytes: output.stdout,
            byte_size: actual_size,
            fingerprint,
        });
    }

    // > 10 MiB 的 Git blob：受超时/取消与 ProcessTreeHandle 回收保护的恒定内存流式读取（显式绑定 GIT_DIR / GIT_WORK_TREE）
    check_cancelled(cancel, "Git oversized image blob read cancelled")?;
    let cat_args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(blob_oid),
    ];
    let mut std_cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        &[],
        &cat_args,
    );
    let mut tree = platform::ProcessTreeHandle::prepare(&mut std_cmd);
    let pipe_monitor = platform::PipeEofMonitor::new(true, false);
    tree.set_pipe_eof_monitor(pipe_monitor.clone());

    let mut tokio_cmd = tokio::process::Command::from(std_cmd);
    tokio_cmd
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = tokio_cmd.spawn().map_err(|err| {
        AppError::io_error(format!(
            "Failed spawning git cat-file for {side_label} oversized image blob '{blob_oid}': {err}"
        ))
    })?;
    if let Some(pid) = child.id() {
        tree.attach_pid(pid);
    }

    let mut guard = OversizedCatFileTreeGuard {
        tree: Some(tree),
        completed_cleanly: false,
    };

    let Some(mut stdout) = child.stdout.take() else {
        pipe_monitor.mark_stdout_eof();
        let mut status_opt = if let Some(tree_ref) = guard.tree.as_mut() {
            tree_ref.try_wait_tokio_child(&mut child).ok().flatten()
        } else {
            child.try_wait().ok().flatten()
        };
        let root_exited_early = status_opt.is_some();
        if let Some(tree_ref) = guard.tree.as_mut() {
            let _ = tree_ref
                .terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(st)) = child.try_wait() {
                                status_opt = Some(st);
                            }
                        }
                    },
                )
                .await;
        }
        let _ = child.start_kill();
        if status_opt.is_none() {
            let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree_ref) = guard.tree.as_mut() {
                    tree_ref.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await;
        }
        guard.completed_cleanly = true;
        return Err(AppError::git_error(
            format!("Missing stdout pipe for {side_label} Git image blob '{blob_oid}'"),
            None,
            None,
            None,
            None,
            None,
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "git_object_read_failed",
            "side": side_label,
            "blobOid": blob_oid,
        })));
    };

    enum StreamStep {
        Bytes(usize),
        ReadErr(std::io::Error),
        Cancelled,
        TimedOut,
    }

    let deadline = tokio::time::Instant::now() + READONLY_GIT_TIMEOUT;
    let mut prefix = Vec::with_capacity(IMAGE_HEADER_SNIFF_BYTES);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total_read = 0u64;
    let mut hit_cap = false;
    let mut cancelled = false;
    let mut timed_out = false;
    let mut read_err: Option<std::io::Error> = None;

    loop {
        if total_read >= MAX_OVERSIZED_IMAGE_HASH_BYTES {
            hit_cap = true;
            break;
        }
        let step = {
            let mut cancel_fut = std::pin::pin!(async {
                match cancel {
                    Some(token) => token.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            });
            let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
            let stdout_ref = &mut stdout;
            let buf_ref = &mut buf[..];
            std::future::poll_fn(|cx| {
                if cancel_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(StreamStep::Cancelled);
                }
                if timeout_fut.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(StreamStep::TimedOut);
                }
                let mut read_buf = ReadBuf::new(&mut *buf_ref);
                match Pin::new(&mut *stdout_ref).poll_read(cx, &mut read_buf) {
                    Poll::Ready(Ok(())) => Poll::Ready(StreamStep::Bytes(read_buf.filled().len())),
                    Poll::Ready(Err(err)) => Poll::Ready(StreamStep::ReadErr(err)),
                    Poll::Pending => Poll::Pending,
                }
            })
            .await
        };

        match step {
            StreamStep::Bytes(0) => {
                pipe_monitor.mark_stdout_eof();
                break;
            }
            StreamStep::Bytes(n) => {
                if prefix.len() < IMAGE_HEADER_SNIFF_BYTES {
                    let take = (IMAGE_HEADER_SNIFF_BYTES - prefix.len()).min(n);
                    prefix.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            StreamStep::ReadErr(err) if err.kind() == ErrorKind::Interrupted => continue,
            StreamStep::ReadErr(err) => {
                pipe_monitor.mark_stdout_failed();
                read_err = Some(err);
                break;
            }
            StreamStep::Cancelled => {
                cancelled = true;
                break;
            }
            StreamStep::TimedOut => {
                timed_out = true;
                break;
            }
        }
    }

    drop(stdout);

    if hit_cap || cancelled || timed_out || read_err.is_some() {
        if !pipe_monitor.is_stdout_eof() && !pipe_monitor.is_stdout_failed() {
            pipe_monitor.mark_stdout_eof();
        }
        let mut status_opt = if let Some(tree_ref) = guard.tree.as_mut() {
            tree_ref.try_wait_tokio_child(&mut child).ok().flatten()
        } else {
            child.try_wait().ok().flatten()
        };
        let root_exited_early = status_opt.is_some();
        if let Some(tree_ref) = guard.tree.as_mut() {
            let _ = tree_ref
                .terminate_tree_async(
                    root_exited_early,
                    PROCESS_TERM_GRACE,
                    POST_KILL_CONFIRM_TIMEOUT,
                    || {
                        if status_opt.is_none() {
                            if let Ok(Some(st)) = child.try_wait() {
                                status_opt = Some(st);
                            }
                        }
                    },
                )
                .await;
        }
        let _ = child.start_kill();
        if status_opt.is_none() {
            let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                if let Some(tree_ref) = guard.tree.as_mut() {
                    tree_ref.wait_tokio_child(&mut child).await
                } else {
                    child.wait().await
                }
            })
            .await;
        }
        guard.completed_cleanly = true;

        if cancelled {
            return Err(AppError::cancelled(
                None,
                format!("Cancelled reading {side_label} oversized Git image blob '{blob_oid}'"),
                None,
                None,
            ));
        }
        if timed_out {
            return Err(AppError::git_error(
                format!(
                    "Timed out reading {side_label} oversized Git image blob '{blob_oid}' after {}s",
                    READONLY_GIT_TIMEOUT.as_secs()
                ),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
                "timedOut": true,
            })));
        }
        if let Some(err) = read_err {
            return Err(AppError::git_error(
                format!("Failed streaming {side_label} Git image blob '{blob_oid}': {err}"),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
            })));
        }

        // 达到 256 MiB 哈希预算上限后安全终止进程树并返回有界指纹
        hasher.update(b"\0git-blob-capped\0");
        hasher.update(blob_oid.as_bytes());
        hasher.update(&byte_size.to_be_bytes());
        let fingerprint = format!("sha256:{}", hasher.finalize_hex());
        return Ok(RawImageSource::Oversized {
            prefix,
            byte_size: total_read.max(byte_size),
            fingerprint,
        });
    }

    // 正常读到 EOF 后在剩余截止时间与取消令牌约束下回收退出码
    enum WaitStep {
        Exited(std::io::Result<std::process::ExitStatus>),
        Cancelled,
        TimedOut,
    }

    let wait_step = {
        let mut cancel_fut = std::pin::pin!(async {
            match cancel {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        });
        let mut timeout_fut = std::pin::pin!(tokio::time::sleep_until(deadline));
        let mut wait_fut = std::pin::pin!(async {
            if let Some(tree_ref) = guard.tree.as_mut() {
                tree_ref.wait_tokio_child(&mut child).await
            } else {
                child.wait().await
            }
        });
        std::future::poll_fn(|cx| {
            if cancel_fut.as_mut().poll(cx).is_ready() {
                return Poll::Ready(WaitStep::Cancelled);
            }
            if timeout_fut.as_mut().poll(cx).is_ready() {
                return Poll::Ready(WaitStep::TimedOut);
            }
            match wait_fut.as_mut().poll(cx) {
                Poll::Ready(res) => Poll::Ready(WaitStep::Exited(res)),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    };

    match wait_step {
        WaitStep::Exited(Ok(status)) => {
            guard.completed_cleanly = true;
            if !status.success() {
                return Err(AppError::git_error(
                    format!(
                        "git cat-file failed for {side_label} oversized image blob '{blob_oid}' (exit={:?})",
                        status.code()
                    ),
                    status.code(),
                    None,
                    None,
                    None,
                    None,
                )
                .with_sanitized_details(serde_json::json!({
                    "reason": "git_object_read_failed",
                    "side": side_label,
                    "blobOid": blob_oid,
                    "exitCode": status.code(),
                })));
            }
        }
        WaitStep::Exited(Err(err)) => {
            guard.completed_cleanly = true;
            return Err(AppError::git_error(
                format!(
                    "Failed waiting git cat-file for {side_label} oversized image blob '{blob_oid}': {err}"
                ),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
            })));
        }
        WaitStep::Cancelled | WaitStep::TimedOut => {
            let is_cancel = matches!(wait_step, WaitStep::Cancelled);
            let mut status_opt = if let Some(tree_ref) = guard.tree.as_mut() {
                tree_ref.try_wait_tokio_child(&mut child).ok().flatten()
            } else {
                child.try_wait().ok().flatten()
            };
            let root_exited_early = status_opt.is_some();
            if let Some(tree_ref) = guard.tree.as_mut() {
                let _ = tree_ref
                    .terminate_tree_async(
                        root_exited_early,
                        PROCESS_TERM_GRACE,
                        POST_KILL_CONFIRM_TIMEOUT,
                        || {
                            if status_opt.is_none() {
                                if let Ok(Some(st)) = child.try_wait() {
                                    status_opt = Some(st);
                                }
                            }
                        },
                    )
                    .await;
            }
            let _ = child.start_kill();
            if status_opt.is_none() {
                let _ = tokio::time::timeout(POST_KILL_CONFIRM_TIMEOUT, async {
                    if let Some(tree_ref) = guard.tree.as_mut() {
                        tree_ref.wait_tokio_child(&mut child).await
                    } else {
                        child.wait().await
                    }
                })
                .await;
            }
            guard.completed_cleanly = true;
            if is_cancel {
                return Err(AppError::cancelled(
                    None,
                    format!("Cancelled waiting {side_label} oversized Git image blob '{blob_oid}'"),
                    None,
                    None,
                ));
            }
            return Err(AppError::git_error(
                format!("Timed out waiting git cat-file for {side_label} image blob '{blob_oid}'"),
                None,
                None,
                None,
                None,
                None,
            )
            .with_sanitized_details(serde_json::json!({
                "reason": "git_object_read_failed",
                "side": side_label,
                "blobOid": blob_oid,
                "timedOut": true,
            })));
        }
    }

    let fingerprint = format!("sha256:{}", hasher.finalize_hex());
    Ok(RawImageSource::Oversized {
        prefix,
        byte_size: total_read.max(byte_size),
        fingerprint,
    })
}

/// 读取已跟踪图片双侧来源所需的上下文参数（P1-10：携带无损 `--raw -z` 记录，绝不反编码展示字符串）
struct TrackedImageReadCtx<'a> {
    runner: &'a ProcessRunner,
    binding: &'a GitRepoBinding,
    snapshot: &'a RepoSnapshot,
    fixed: &'a FixedIndexSnapshot,
    validated: &'a ValidatedRepoPath,
    canonical_repo_path: &'a str,
    snapshot_entry: Option<&'a FileStatusEntry>,
    raw_entry: Option<&'a TrackedRawDiffEntry>,
    basis: RawDiffBasis,
}

fn is_regular_git_mode_str(mode: Option<&str>) -> bool {
    matches!(mode.map(str::trim), Some("100644" | "100755"))
}

/// 按当前基准（Staged: HEAD→Index；Unstaged: Index→Working Tree）纯只读加载双侧图片数据：
/// - P1-10：全链路使用无损 `canonical_repo_path` 与 `--raw -z` 原始 OID/字节路径；
/// - P1-11：严格区分树条目不存在（`Ok(None)`）与已知对象读取失败（返回明确 `AppError::git_error`）。
async fn read_tracked_image_sides(
    ctx: &TrackedImageReadCtx<'_>,
) -> Result<(Option<RawImageSource>, Option<RawImageSource>), AppError> {
    let index_stage0 = ctx
        .fixed
        .entries
        .iter()
        .find(|entry| entry.stage == 0 && entry.repo_path == ctx.canonical_repo_path);

    match ctx.basis {
        RawDiffBasis::Staged => {
            let old_source = if ctx.snapshot.head_kind == HeadKind::Unborn {
                None
            } else if let Some(raw_entry) = ctx.raw_entry {
                if raw_entry.status_code == b'A' {
                    None
                } else if let Some(old_oid) = raw_entry.old_oid.as_deref() {
                    if is_regular_git_mode_str(raw_entry.old_mode.as_deref()) {
                        Some(
                            read_git_blob_image_source_required(
                                ctx.runner,
                                ctx.binding,
                                old_oid,
                                "old",
                                None,
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else if let Some(head_oid) = ctx.snapshot.head_oid.as_deref() {
                let old_encoded_path = ctx
                    .snapshot_entry
                    .filter(|e| {
                        matches!(
                            e.index_status,
                            FileChangeStatus::Renamed | FileChangeStatus::Copied
                        )
                    })
                    .and_then(|e| e.old_path.as_deref())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| ctx.canonical_repo_path.to_string());

                let old_path_spec = validate_repo_path_syntax(&old_encoded_path)
                    .ok()
                    .map(|(_, rel)| rel.into_os_string())
                    .unwrap_or_else(|| ctx.validated.os_path_spec.clone());

                let tree_entries = read_head_tree_entries(
                    ctx.runner,
                    ctx.binding,
                    head_oid,
                    Some(old_path_spec.as_os_str()),
                    None,
                )
                .await?;
                if let Some(entry) = tree_entries.get(&old_encoded_path) {
                    if matches!(entry.mode, 0o100644 | 0o100755) {
                        Some(
                            read_git_blob_image_source_required(
                                ctx.runner,
                                ctx.binding,
                                &entry.oid,
                                "old",
                                None,
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };

            let new_source = if let Some(raw_entry) = ctx.raw_entry {
                if raw_entry.status_code == b'D' {
                    None
                } else if let Some(new_oid) = raw_entry.new_oid.as_deref() {
                    if is_regular_git_mode_str(raw_entry.new_mode.as_deref()) {
                        Some(
                            read_git_blob_image_source_required(
                                ctx.runner,
                                ctx.binding,
                                new_oid,
                                "new",
                                None,
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                match index_stage0 {
                    Some(entry) if matches!(entry.mode, 0o100644 | 0o100755) => Some(
                        read_git_blob_image_source_required(
                            ctx.runner,
                            ctx.binding,
                            &entry.blob_oid,
                            "new",
                            None,
                        )
                        .await?,
                    ),
                    _ => None,
                }
            };

            Ok((old_source, new_source))
        }
        RawDiffBasis::Unstaged => {
            let old_source = match index_stage0 {
                Some(entry) if matches!(entry.mode, 0o100644 | 0o100755) => Some(
                    read_git_blob_image_source_required(
                        ctx.runner,
                        ctx.binding,
                        &entry.blob_oid,
                        "old",
                        None,
                    )
                    .await?,
                ),
                _ => match ctx.raw_entry {
                    Some(raw_entry)
                        if raw_entry.status_code != b'A'
                            && is_regular_git_mode_str(raw_entry.old_mode.as_deref()) =>
                    {
                        if let Some(old_oid) = raw_entry.old_oid.as_deref() {
                            Some(
                                read_git_blob_image_source_required(
                                    ctx.runner,
                                    ctx.binding,
                                    old_oid,
                                    "old",
                                    None,
                                )
                                .await?,
                            )
                        } else {
                            None
                        }
                    }
                    _ => None,
                },
            };

            let wt_owned = ctx.binding.worktree_root.clone();
            let rel_owned = ctx.validated.rel_path.clone();
            let wt_source = tokio::task::spawn_blocking(move || {
                read_worktree_image_source(&wt_owned, &rel_owned)
            })
            .await
            .map_err(|err| {
                AppError::internal_error(format!("Failed joining worktree image read task: {err}"))
            })??;
            let new_source = wt_source.map(|(_, src)| src);

            Ok((old_source, new_source))
        }
    }
}

// ============================================================================
// 11A.2：只读引用树、稳定游标提交历史、提交详情、Commit Diff 与 Amend 基线
// ============================================================================

/// 强制 `LC_ALL=C` / `LANG=C` 运行绑定仓库规范身份的只读 Git 子进程（保证 `%(upstream:track)` 等格式输出不受宿主语言影响）
async fn run_readonly_git_c_locale(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    extra_global_args: &[OsString],
    subcommand_args: &[OsString],
    cancel: Option<&CancellationToken>,
    timeout: Duration,
) -> Result<CommandOutput, AppError> {
    let mut cmd = build_readonly_git_command(
        runner,
        &binding.worktree_root,
        Some(binding),
        extra_global_args,
        subcommand_args,
    );
    cmd.env("LC_ALL", "C");
    cmd.env("LANG", "C");
    runner.run_command(cmd, cancel, Some(timeout)).await
}

/// 校验请求 `repo_id` 非空、无控制字符且与目标 `RepoHandle` 完全一致
fn validate_handle_repo_id(handle: &RepoHandle, repo_id: &str) -> Result<(), AppError> {
    let trimmed = repo_id.trim();
    if trimmed.is_empty() || repo_id.chars().any(char::is_control) {
        return Err(AppError::invalid_input(
            "repoId must be non-empty and contain no control characters",
        ));
    }
    if repo_id != handle.repo_id() {
        return Err(AppError::invalid_input(format!(
            "Repository id mismatch: requested '{repo_id}', handle has '{}'",
            handle.repo_id()
        )));
    }
    Ok(())
}

/// 校验必填非空且不含控制字符的文本字段
fn validate_non_empty_token(field_name: &str, raw: &str) -> Result<(), AppError> {
    if raw.trim().is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain control characters"
        )));
    }
    Ok(())
}

/// 校验 Git 引用或提交对象参数（非空、无空白或控制字符且不得以 `'-'` 开头，防止选项注入）
fn validate_git_rev_arg(field_name: &str, raw: &str) -> Result<(), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not be empty"
        )));
    }
    if raw.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not contain whitespace or control characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(AppError::invalid_input(format!(
            "{field_name} must not start with '-'"
        )));
    }
    Ok(())
}

/// 异步复核实时仓库规范身份与 `RepoHandle` 一致并返回实时 `RepoGitPaths` 与 `GitRepoBinding`
async fn verify_live_handle_paths_and_binding(
    handle: &RepoHandle,
) -> Result<(state::RepoGitPaths, GitRepoBinding), AppError> {
    let expected_wt = handle.worktree_root().to_path_buf();
    let expected_git = handle.git_dir().to_path_buf();
    let expected_common = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let repo_id_owned = handle.repo_id().to_string();
    let versions = handle.current_versions();

    tokio::task::spawn_blocking(move || {
        let (paths, canon_wt, canon_git, canon_common) = verify_live_repo_paths_match_handle_sync(
            &expected_wt,
            &expected_git,
            &expected_common,
            expected_linked,
            &repo_id_owned,
            versions,
        )?;
        let binding = GitRepoBinding {
            worktree_root: canon_wt,
            git_dir: canon_git,
            common_dir: canon_common,
            is_linked_worktree: paths.is_linked_worktree,
        };
        Ok::<_, AppError>((paths, binding))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining live repository identity verification: {err}"
        ))
    })?
}

/// 纯只读将任意引用名、标签或短/完整 OID 解析为规范小写提交 OID（非提交对象或无效引用返回 `InvalidInput`）
async fn resolve_commit_oid_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    rev: &str,
    label: &str,
) -> Result<String, AppError> {
    let commit_spec = format!("{rev}^{{commit}}");
    let args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from(commit_spec),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            format!("Resolving {label} cancelled"),
            None,
            None,
        ));
    }
    if !output.success {
        return Err(AppError::invalid_input(format!(
            "Unable to resolve {label} '{rev}' to a valid commit"
        )));
    }
    let raw_oid = trim_ascii_bytes(&output.stdout);
    if !is_valid_oid_bytes(raw_oid) {
        return Err(AppError::git_error(
            format!("git rev-parse returned malformed commit OID for {label} '{rev}'"),
            output.status_code,
            Some(output.sanitized_stderr()),
            None,
            None,
            None,
        ));
    }
    Ok(std::str::from_utf8(raw_oid)
        .expect("ASCII hex OID is valid UTF-8")
        .to_ascii_lowercase())
}

/// 纯只读读取指定提交的全部父提交 OID 列表（保持提交对象内原始 parent 顺序）
async fn read_commit_parent_oids_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    commit_oid: &str,
) -> Result<Vec<String>, AppError> {
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--format=%P"),
        OsString::from(commit_oid),
        OsString::from("--"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit parent lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git log parent lookup failed for commit '{commit_oid}'"),
            None,
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let parents: Vec<String> = text
        .split_ascii_whitespace()
        .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
        .map(str::to_ascii_lowercase)
        .collect();
    Ok(parents)
}

/// 为指定提交选择对比基准父节点，返回 `(selected_parent_oid, diff_base_oid)`：
/// - 根提交：`requested_parent_oid` 必须为 `None`，返回 `(None, EMPTY_TREE_OID)`；
/// - 普通/合并提交：`requested_parent_oid` 为 `None` 时默认选第 0 个 parent；指定时校验其确实属于 `parent_oids`。
async fn select_commit_parent_base(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    paths: &state::RepoGitPaths,
    commit_oid: &str,
    parent_oids: &[String],
    requested_parent_oid: Option<&str>,
) -> Result<(Option<String>, String), AppError> {
    if parent_oids.is_empty() {
        if let Some(req_parent) = requested_parent_oid {
            return Err(AppError::invalid_input(format!(
                "Root commit '{commit_oid}' has no parents; parentOid '{req_parent}' is invalid"
            )));
        }
        let empty_tree = select_empty_tree_oid(&paths.git_dir, &paths.common_dir);
        return Ok((None, empty_tree.to_string()));
    }

    let Some(raw_req) = requested_parent_oid else {
        let first = parent_oids[0].clone();
        return Ok((Some(first.clone()), first));
    };

    let req_lower = raw_req.trim().to_ascii_lowercase();
    if let Some(exact) = parent_oids.iter().find(|p| **p == req_lower) {
        return Ok((Some(exact.clone()), exact.clone()));
    }

    if req_lower.len() >= 4 && req_lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        let prefix_matches: Vec<&String> = parent_oids
            .iter()
            .filter(|p| p.starts_with(&req_lower))
            .collect();
        if prefix_matches.len() == 1 {
            let matched = prefix_matches[0].clone();
            return Ok((Some(matched.clone()), matched));
        }
    }

    if let Ok(resolved_parent) =
        resolve_commit_oid_readonly(runner, binding, raw_req, "parentOid").await
    {
        if let Some(matched) = parent_oids.iter().find(|p| **p == resolved_parent) {
            return Ok((Some(matched.clone()), matched.clone()));
        }
    }

    Err(AppError::invalid_input(format!(
        "Requested parentOid '{raw_req}' is not a parent of commit '{commit_oid}'"
    )))
}

/// 纯只读采集仓库内真实存在的远端符号引用全名集合（如 `refs/remotes/origin/HEAD`），
/// 用于在历史/详情引用徽标中仅过滤真实远端符号引用，保留合法本地分支 `refs/heads/staging/HEAD` 与标签 `refs/tags/releases/HEAD`（P2-06）
async fn read_remote_symref_names_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<BTreeSet<String>, AppError> {
    let args = [
        OsString::from("for-each-ref"),
        OsString::from("--format=%(refname)%00%(symref)"),
        OsString::from("refs/remotes"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Remote symref lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!(
                "git for-each-ref refs/remotes failed in {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }

    let mut symrefs = BTreeSet::new();
    for raw_line in output.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut fields = line.splitn(2, |&b| b == 0);
        let (Some(ref_bytes), Some(sym_bytes)) = (fields.next(), fields.next()) else {
            continue;
        };
        if !trim_ascii_bytes(sym_bytes).is_empty() {
            let full_name = String::from_utf8_lossy(ref_bytes).into_owned();
            if !full_name.is_empty() {
                symrefs.insert(full_name);
            }
        }
    }
    Ok(symrefs)
}

/// 解析 `git log --decorate=full` 的 `%D` 引用徽标串（P2-06）：
/// - 仅过滤真实远端符号引用（如 `refs/remotes/<remote>/HEAD` 或 `refs/remotes/<remote>/HEAD -> ...`）；
/// - 完整保留合法本地分支（如 `refs/heads/staging/HEAD` -> `staging/HEAD`）、合法标签（如 `refs/tags/releases/HEAD` -> `tag: releases/HEAD`）、
///   `HEAD` / `HEAD -> <branch>` 与普通远端追踪分支短名。
fn parse_decorate_badges(raw: &str, remote_symrefs: &BTreeSet<String>) -> Vec<String> {
    let mut badges = Vec::new();
    for token in raw.split(", ").map(str::trim).filter(|s| !s.is_empty()) {
        if token == "HEAD" {
            badges.push("HEAD".to_string());
            continue;
        }
        if let Some(target) = token.strip_prefix("HEAD -> ") {
            let short = target.strip_prefix("refs/heads/").unwrap_or(target);
            badges.push(format!("HEAD -> {short}"));
            continue;
        }
        if let Some(tag_ref) = token.strip_prefix("tag: ") {
            let short = tag_ref.strip_prefix("refs/tags/").unwrap_or(tag_ref);
            badges.push(format!("tag: {short}"));
            continue;
        }
        if let Some((lhs, _rhs)) = token.split_once(" -> ") {
            // 任何远端命名空间下的 `->` 符号引用指向（如 `refs/remotes/origin/HEAD -> refs/remotes/origin/main`）一律过滤
            if lhs.starts_with("refs/remotes/") || remote_symrefs.contains(lhs) {
                continue;
            }
            badges.push(token.to_string());
            continue;
        }
        if let Some(branch_short) = token.strip_prefix("refs/heads/") {
            badges.push(branch_short.to_string());
            continue;
        }
        if let Some(remote_short) = token.strip_prefix("refs/remotes/") {
            if remote_symrefs.contains(token) {
                continue;
            }
            badges.push(remote_short.to_string());
            continue;
        }
        if let Some(tag_short) = token.strip_prefix("refs/tags/") {
            badges.push(format!("tag: {tag_short}"));
            continue;
        }
        if remote_symrefs.contains(token) {
            continue;
        }
        badges.push(token.to_string());
    }
    badges
}

/// 将 Git 完整原始提交说明 `%B` 按实际首行（兼容 `\r\n` 与 `\n`）无损拆分为 `(subject, body)`（P1-16）：
/// - 绝不使用 `%s` / `%b`（`%s` 会折叠多行首段，`%b` 会丢弃首段第二行）；
/// - 标准 `标题\n\n正文` 仅剥离标题后的单个空行分隔符，多行首段 `标题\n第二行\n\n正文` 完整保留 `第二行\n\n正文` 于 `body`。
fn split_commit_message_raw(raw: &str) -> (String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed_end = normalized.trim_end_matches(['\r', '\n']);
    match trimmed_end.split_once('\n') {
        Some((first_line, rest)) => {
            let subject = first_line.trim_end_matches('\r').to_string();
            let body = rest.strip_prefix('\n').unwrap_or(rest).to_string();
            (subject, body)
        }
        None => (trimmed_end.to_string(), String::new()),
    }
}

/// 解析 `--format=tformat:<F1>%x00<F2>%x00...%x00<Fk>%x00`（无 `-z`）的无歧义 NUL 分隔日志流（P1-16）：
/// - 每条记录严格包含 `fields_per_record` 个以 `\0` 终止的字段；
/// - `tformat:` 附加的换行仅落在下条记录字段 0（纯十六进制 `%H`）前导及流末尾，绝不污染 `%B` 或其他字段；
/// - 提交说明含 `0x1f`、多行首段或为空串均无损保真。
fn parse_nul_delimited_log_records<'a>(
    stdout: &'a [u8],
    fields_per_record: usize,
    label: &str,
) -> Result<Vec<Vec<&'a [u8]>>, AppError> {
    if trim_ascii_bytes(stdout).is_empty() {
        return Ok(Vec::new());
    }
    let mut parts: Vec<&'a [u8]> = stdout.split(|&b| b == 0).collect();
    let Some(tail) = parts.pop() else {
        return Ok(Vec::new());
    };
    if !trim_ascii_bytes(tail).is_empty() || !parts.len().is_multiple_of(fields_per_record) {
        return Err(AppError::git_error(
            format!("Malformed NUL-delimited {label} record stream"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let mut records = Vec::with_capacity(parts.len() / fields_per_record);
    for chunk in parts.chunks_exact(fields_per_record) {
        records.push(chunk.to_vec());
    }
    Ok(records)
}

/// 纯只读检测 `ancestor_oid` 是否为 `descendant_oid` 的祖先提交（`git merge-base --is-ancestor`）
async fn is_commit_ancestor_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    ancestor_oid: &str,
    descendant_oid: &str,
    cancel_label: &str,
) -> Result<bool, AppError> {
    let args = [
        OsString::from("merge-base"),
        OsString::from("--is-ancestor"),
        OsString::from(ancestor_oid),
        OsString::from(descendant_oid),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(None, cancel_label, None, None));
    }
    if output.success {
        Ok(true)
    } else if output.status_code == Some(1) {
        Ok(false)
    } else {
        Err(output.to_git_error(
            &format!(
                "git merge-base --is-ancestor failed for '{ancestor_oid}' and '{descendant_oid}'"
            ),
            None,
        ))
    }
}

/// 读取 `FETCH_HEAD` 最后修改时间戳（毫秒，兼容 linked worktree 与主 `.git` 目录）
fn read_fetch_head_timestamp_ms(git_dir: &Path, common_dir: &Path) -> Option<u64> {
    let mut best: Option<u64> = None;
    let candidates: Vec<PathBuf> = if common_dir != git_dir {
        vec![git_dir.join("FETCH_HEAD"), common_dir.join("FETCH_HEAD")]
    } else {
        vec![git_dir.join("FETCH_HEAD")]
    };

    for path in candidates {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(ms) = meta
            .modified()
            .ok()
            .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
            .map(|dur| {
                u64::try_from(dur.as_millis())
                    .unwrap_or(u64::MAX)
                    .min(MAX_JS_SAFE_INT)
            })
        else {
            continue;
        };
        best = Some(best.map_or(ms, |cur| cur.max(ms)));
    }
    best
}

/// 纯只读读取当前仓库已配置的全部远端名（按名称长度降序排列以支持含 `/` 远端名的最长前缀匹配）
async fn read_configured_remotes_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
) -> Result<Vec<String>, AppError> {
    let args = [OsString::from("remote")];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Remote list lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git remote failed in {}", binding.worktree_root.display()),
            None,
        ));
    }
    let mut remotes: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect();
    remotes.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    remotes.dedup();
    Ok(remotes)
}

/// 从 `refs/remotes/` 去除前缀后的短名（如 `origin/feature/diverged`）提取所属远端名
fn resolve_remote_name_for_tracking_ref(
    short_name: &str,
    configured_remotes: &[String],
) -> Option<String> {
    for remote in configured_remotes {
        if short_name
            .strip_prefix(remote.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
        {
            return Some(remote.clone());
        }
    }
    short_name
        .split_once('/')
        .map(|(prefix, _)| prefix.to_string())
}

/// `git for-each-ref %(upstream:track)` 在 C locale 下的解析结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpstreamTrackParse {
    Empty,
    Gone,
    Counts { ahead: u32, behind: u32 },
    Unrecognized,
}

/// 解析 C locale 下的 `%(upstream:track)` 文本（如 `[ahead 2, behind 1]`、`[ahead 1]`、`[behind 3]`、`[gone]`）
fn parse_upstream_track_c_locale(raw: &str) -> UpstreamTrackParse {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return UpstreamTrackParse::Empty;
    }
    let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
    else {
        return UpstreamTrackParse::Unrecognized;
    };
    if inner.eq_ignore_ascii_case("gone") {
        return UpstreamTrackParse::Gone;
    }

    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;
    let mut matched_any = false;

    for part in inner.split(',') {
        let seg = part.trim();
        if let Some(num_str) = seg.strip_prefix("ahead ") {
            let Ok(val) = num_str.trim().parse::<u32>() else {
                return UpstreamTrackParse::Unrecognized;
            };
            ahead = val;
            matched_any = true;
        } else if let Some(num_str) = seg.strip_prefix("behind ") {
            let Ok(val) = num_str.trim().parse::<u32>() else {
                return UpstreamTrackParse::Unrecognized;
            };
            behind = val;
            matched_any = true;
        } else {
            return UpstreamTrackParse::Unrecognized;
        }
    }

    if matched_any {
        UpstreamTrackParse::Counts { ahead, behind }
    } else {
        UpstreamTrackParse::Unrecognized
    }
}

/// 回退使用 `git rev-list --left-right --count <local>...<upstream>` 精确计算领先/落后计数
async fn compute_rev_list_ahead_behind(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    local_oid: &str,
    upstream_ref: &str,
) -> Result<Option<RefAheadBehind>, AppError> {
    let range = format!("{local_oid}...{upstream_ref}");
    let args = [
        OsString::from("rev-list"),
        OsString::from("--left-right"),
        OsString::from("--count"),
        OsString::from(range),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Ahead/behind rev-list check cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut nums = text.split_ascii_whitespace();
    let (Some(ahead_str), Some(behind_str), None) = (nums.next(), nums.next(), nums.next()) else {
        return Ok(None);
    };
    let (Ok(ahead), Ok(behind)) = (ahead_str.parse::<u32>(), behind_str.parse::<u32>()) else {
        return Ok(None);
    };
    Ok(Some(RefAheadBehind {
        ahead,
        behind,
        diverged: ahead > 0 && behind > 0,
    }))
}

/// 单条 `git for-each-ref` 原始解析记录
struct RawForEachRefRecord {
    full_name: String,
    object_oid: String,
    peeled_oid: String,
    symref: String,
    upstream: String,
    upstream_track: String,
}

/// 解析 `git for-each-ref` 的 `%00` 分隔字段记录列表
fn parse_for_each_ref_records(stdout: &[u8]) -> Result<Vec<RawForEachRefRecord>, AppError> {
    let mut records = Vec::new();
    for raw_line in stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == 0);
        let (
            Some(f_refname),
            Some(f_oid),
            Some(f_peeled),
            Some(f_symref),
            Some(_f_head),
            Some(f_upstream),
            Some(f_track),
        ) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        )
        else {
            return Err(AppError::git_error(
                "Malformed git for-each-ref record",
                None,
                None,
                None,
                None,
                None,
            ));
        };

        let full_name = String::from_utf8_lossy(f_refname).into_owned();
        let object_oid = String::from_utf8_lossy(trim_ascii_bytes(f_oid)).to_ascii_lowercase();
        let peeled_oid = String::from_utf8_lossy(trim_ascii_bytes(f_peeled)).to_ascii_lowercase();
        let symref = String::from_utf8_lossy(f_symref).into_owned();
        let upstream = String::from_utf8_lossy(f_upstream).into_owned();
        let upstream_track = String::from_utf8_lossy(f_track).into_owned();

        records.push(RawForEachRefRecord {
            full_name,
            object_oid,
            peeled_oid,
            symref,
            upstream,
            upstream_track,
        });
    }
    Ok(records)
}

/// 列出指定仓库的完整引用树快照（本地分支及相对上游 ahead/behind/diverged、远端分支、标签、HEAD、`FETCH_HEAD` 时间与工作区脏态）
pub async fn list_refs(
    handle: &RepoHandle,
    request: ListRefsRequest,
) -> Result<RefTreeSnapshot, AppError> {
    list_refs_with_env(handle, request, EnvFixState::shared()).await
}

/// 测试钩子类型：允许在 11A.2 读操作读取完成与后置一致性复核之间按重试轮次注入确定性外部漂移
type MidReadAttemptHook = Arc<dyn Fn(usize) + Send + Sync>;

/// 使用指定 `EnvFixState` 纯只读列出指定仓库的完整引用树快照（P1-12：读取前后复核版本与实时 HEAD/脏态一致，杜绝旧版本配新 HEAD）
pub async fn list_refs_with_env(
    handle: &RepoHandle,
    request: ListRefsRequest,
    env_state: &EnvFixState,
) -> Result<RefTreeSnapshot, AppError> {
    list_refs_with_env_internal(handle, request, env_state, None).await
}

async fn list_refs_with_env_internal(
    handle: &RepoHandle,
    request: ListRefsRequest,
    env_state: &EnvFixState,
    mid_read_hook: Option<MidReadAttemptHook>,
) -> Result<RefTreeSnapshot, AppError> {
    validate_handle_repo_id(handle, &request.repo_id)?;
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "list_refs")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, &session_token, "list_refs")?;

        // 0. 读取前同步权威快照，避免将旧 state_version 与外部已推进的新 HEAD/脏态混装
        let snapshot = handle.refresh_snapshot(None).await?;
        let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;

        // 1. 探测实时 HEAD 与句柄版本号并核对与当前权威快照一致（兼容 Normal / Unborn / Detached）
        let before_head = probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
        let before_versions = handle.current_versions();
        if before_versions != (snapshot.state_version, snapshot.index_version)
            || before_head.0 != snapshot.head_kind
            || before_head.1 != snapshot.head_branch
            || before_head.2 != snapshot.head_oid
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD or version drifted before listing refs for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let (head_kind, head_branch, head_oid) = before_head.clone();
        let head_ref = head_branch.as_deref().map(|b| format!("refs/heads/{b}"));

        // 2. 纯只读检测实时工作区/暂存区脏态（含 Filter 故障精准降级兜底，严禁修改 Index）
        let status_args = [
            OsString::from("status"),
            OsString::from("--porcelain=v1"),
            OsString::from("-z"),
            OsString::from("-uall"),
        ];
        let status_recovered = run_readonly_git_with_filter_recovery(
            &runner,
            &live_paths,
            &binding,
            &status_args,
            &[],
            None,
            RawDiffBasis::Unstaged,
            None,
            READONLY_GIT_TIMEOUT,
            "git status",
        )
        .await?;
        let dirty = !parse_porcelain_v1_z_entries(&status_recovered.output.stdout)?
            .files
            .is_empty();
        if dirty != !snapshot.files.is_empty() {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Worktree dirty state drifted while listing refs for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        // 3. 读取 `FETCH_HEAD` 修改时间作为 `last_fetch_timestamp_ms`
        let git_dir_for_fetch = binding.git_dir.clone();
        let common_dir_for_fetch = binding.common_dir.clone();
        let last_fetch_timestamp_ms = tokio::task::spawn_blocking(move || {
            read_fetch_head_timestamp_ms(&git_dir_for_fetch, &common_dir_for_fetch)
        })
        .await
        .map_err(|err| {
            AppError::internal_error(format!("Failed joining FETCH_HEAD mtime read: {err}"))
        })?;

        // 4. 读取已配置远端名并执行 `git for-each-ref`（C locale）枚举全部本地分支、远端分支与标签
        let configured_remotes = read_configured_remotes_readonly(&runner, &binding).await?;
        let ref_args = [
            OsString::from("for-each-ref"),
            OsString::from("--sort=refname"),
            OsString::from(
                "--format=%(refname)%00%(objectname)%00%(*objectname)%00%(symref)%00%(HEAD)%00%(upstream)%00%(upstream:track)",
            ),
            OsString::from("refs/heads"),
            OsString::from("refs/remotes"),
            OsString::from("refs/tags"),
        ];
        let ref_output = run_readonly_git_c_locale(
            &runner,
            &binding,
            &[],
            &ref_args,
            None,
            READONLY_GIT_TIMEOUT,
        )
        .await?;
        if ref_output.cancelled {
            return Err(AppError::cancelled(
                None,
                "Ref listing cancelled",
                None,
                None,
            ));
        }
        if !ref_output.success {
            return Err(ref_output.to_git_error(
                &format!(
                    "git for-each-ref failed in {}",
                    binding.worktree_root.display()
                ),
                None,
            ));
        }

        let raw_records = parse_for_each_ref_records(&ref_output.stdout)?;
        let existing_refs: BTreeSet<String> = raw_records
            .iter()
            .filter(|rec| rec.symref.is_empty())
            .map(|rec| rec.full_name.clone())
            .collect();

        let mut local_branches = Vec::new();
        let mut remote_branches = Vec::new();
        let mut tags = Vec::new();
        let mut head_branch_ref_matched = head_kind != HeadKind::Normal;

        for rec in raw_records {
            // 对附注标签使用解引用后的目标提交 OID（`%(*objectname)`），确保与提交历史 OID 一致
            let target_oid =
                if !rec.peeled_oid.is_empty() && is_valid_oid_bytes(rec.peeled_oid.as_bytes()) {
                    rec.peeled_oid.clone()
                } else {
                    rec.object_oid.clone()
                };

            if let Some(short) = rec.full_name.strip_prefix("refs/heads/") {
                // C-R2-P0-01：过滤 `refs/heads/*` 下的本地符号引用别名，禁止其冒充普通本地分支进入普通删除与切换操作
                if !rec.symref.is_empty() {
                    continue;
                }
                let short_name = short.to_string();
                let is_head = head_kind == HeadKind::Normal
                    && head_ref.as_deref() == Some(rec.full_name.as_str());
                if is_head {
                    head_branch_ref_matched = head_oid.as_deref() == Some(target_oid.as_str());
                }
                let upstream_full_name = (!rec.upstream.is_empty()).then(|| rec.upstream.clone());
                let ahead_behind = match upstream_full_name.as_deref() {
                    Some(upstream) => match parse_upstream_track_c_locale(&rec.upstream_track) {
                        UpstreamTrackParse::Gone => None,
                        UpstreamTrackParse::Counts { ahead, behind } => Some(RefAheadBehind {
                            ahead,
                            behind,
                            diverged: ahead > 0 && behind > 0,
                        }),
                        UpstreamTrackParse::Empty => {
                            if existing_refs.contains(upstream) {
                                Some(RefAheadBehind {
                                    ahead: 0,
                                    behind: 0,
                                    diverged: false,
                                })
                            } else {
                                compute_rev_list_ahead_behind(
                                    &runner,
                                    &binding,
                                    &target_oid,
                                    upstream,
                                )
                                .await?
                            }
                        }
                        UpstreamTrackParse::Unrecognized => {
                            compute_rev_list_ahead_behind(&runner, &binding, &target_oid, upstream)
                                .await?
                        }
                    },
                    None => None,
                };

                local_branches.push(RefEntry {
                    full_name: rec.full_name,
                    short_name,
                    kind: RefKind::LocalBranch,
                    target_oid,
                    is_head,
                    upstream_full_name,
                    ahead_behind,
                    remote_name: None,
                });
            } else if let Some(short) = rec.full_name.strip_prefix("refs/remotes/") {
                // 跳过远端符号引用（例如 `refs/remotes/origin/HEAD`）
                if !rec.symref.is_empty() {
                    continue;
                }
                let short_name = short.to_string();
                let remote_name =
                    resolve_remote_name_for_tracking_ref(&short_name, &configured_remotes);
                remote_branches.push(RefEntry {
                    full_name: rec.full_name,
                    short_name,
                    kind: RefKind::RemoteBranch,
                    target_oid,
                    is_head: false,
                    upstream_full_name: None,
                    ahead_behind: None,
                    remote_name,
                });
            } else if let Some(short) = rec.full_name.strip_prefix("refs/tags/") {
                let short_name = short.to_string();
                tags.push(RefEntry {
                    full_name: rec.full_name,
                    short_name,
                    kind: RefKind::Tag,
                    target_oid,
                    is_head: false,
                    upstream_full_name: None,
                    ahead_behind: None,
                    remote_name: None,
                });
            }
        }

        if let Some(hook) = mid_read_hook.as_ref() {
            let hook_clone = Arc::clone(hook);
            tokio::task::spawn_blocking(move || hook_clone(attempt))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining list_refs mid-read test hook: {err}"
                    ))
                })?;
        }

        // 5. 返回前复核会话存活、实时路径身份、HEAD 指向、分支目标 OID 与版本号全程一致，漂移时安全重读或返回 StaleState
        verify_active_repo_session(handle, &session_token, "list_refs")?;
        let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let after_head =
            probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
        let after_versions = handle.current_versions();

        if !head_branch_ref_matched
            || after_binding != binding
            || after_head != before_head
            || after_versions != (snapshot.state_version, snapshot.index_version)
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD or refs changed concurrently while listing refs for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        return Ok(RefTreeSnapshot {
            repo_id: handle.repo_id().to_string(),
            state_version: snapshot.state_version,
            head_ref,
            head_oid,
            dirty,
            last_fetch_timestamp_ms,
            local_branches,
            remote_branches,
            tags,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "Repository state remained unstable while listing refs for '{}'",
            handle.repo_id()
        ),
    ))
}

/// 历史分页服务端游标提交图锚点缓存上限（防止无界增长）
const MAX_HISTORY_CURSOR_ANCHORS: usize = 512;

/// 历史分页服务端游标提交图锚点键（不修改冻结 `CommitHistoryCursor` DTO，按仓库、会话代次、目标引用与游标唯一索引）
#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryCursorAnchorKey {
    repo_id: String,
    session_generation: u64,
    ref_name: Option<String>,
    cursor: CommitHistoryCursor,
}

// 冻结的 CommitHistoryCursor DTO 未派生 Hash，这里为内部锚点键手写 Hash（不改动 ipc_m11.rs）
impl std::hash::Hash for HistoryCursorAnchorKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.repo_id.hash(state);
        self.session_generation.hash(state);
        self.ref_name.hash(state);
        self.cursor.last_oid.hash(state);
        self.cursor.last_committer_timestamp_sec.hash(state);
        self.cursor.offset.hash(state);
    }
}

/// 历史分页服务端游标提交图锚点值（固定首次查询解析出的提交图顶点 OID 与初始 HEAD 绑定状态）
#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryCursorAnchor {
    pinned_tip_oid: String,
    initial_head_kind: HeadKind,
    initial_head_branch: Option<String>,
    access_seq: u64,
}

static HISTORY_CURSOR_ANCHOR_CACHE: OnceLock<
    StdMutex<HashMap<HistoryCursorAnchorKey, HistoryCursorAnchor>>,
> = OnceLock::new();

fn record_history_cursor_anchor(
    key: HistoryCursorAnchorKey,
    pinned_tip_oid: String,
    initial_head_kind: HeadKind,
    initial_head_branch: Option<String>,
) {
    let cache = HISTORY_CURSOR_ANCHOR_CACHE.get_or_init(|| StdMutex::new(HashMap::new()));
    let mut map = lock_std_mutex(cache);
    if !map.contains_key(&key) && map.len() >= MAX_HISTORY_CURSOR_ANCHORS {
        if let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, val)| val.access_seq)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest_key);
        }
    }
    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    map.insert(
        key,
        HistoryCursorAnchor {
            pinned_tip_oid,
            initial_head_kind,
            initial_head_branch,
            access_seq,
        },
    );
}

fn lookup_history_cursor_anchor(key: &HistoryCursorAnchorKey) -> Option<HistoryCursorAnchor> {
    let cache = HISTORY_CURSOR_ANCHOR_CACHE.get()?;
    let mut map = lock_std_mutex(cache);
    if let Some(anchor) = map.get_mut(key) {
        anchor.access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
        return Some(anchor.clone());
    }
    None
}

fn evict_history_cursor_anchors_for_repo(repo_id: &str) {
    let Some(cache) = HISTORY_CURSOR_ANCHOR_CACHE.get() else {
        return;
    };
    let mut map = lock_std_mutex(cache);
    map.retain(|k, _| k.repo_id != repo_id);
}

/// 解析 `git log --decorate=full --format=tformat:...%x00` 输出的提交摘要列表（P1-16 + P2-06）
fn parse_history_log_nul(
    stdout: &[u8],
    head_oid: Option<&str>,
    remote_symrefs: &BTreeSet<String>,
) -> Result<Vec<CommitSummaryEntry>, AppError> {
    let records = parse_nul_delimited_log_records(stdout, 8, "git log history")?;
    let mut entries = Vec::with_capacity(records.len());

    for fields in records {
        let oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
        if !is_valid_oid_bytes(oid.as_bytes()) {
            return Err(AppError::git_error(
                format!("Malformed commit OID in git log output: '{oid}'"),
                None,
                None,
                None,
                None,
                None,
            ));
        }

        let raw_parents = String::from_utf8_lossy(fields[1]);
        let parent_oids: Vec<String> = raw_parents
            .split_ascii_whitespace()
            .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
            .map(str::to_ascii_lowercase)
            .collect();
        let author_name = String::from_utf8_lossy(fields[2]).into_owned();
        let author_email = String::from_utf8_lossy(fields[3]).into_owned();
        let author_ts_str = String::from_utf8_lossy(fields[4]);
        let committer_ts_str = String::from_utf8_lossy(fields[5]);
        let raw_decorate = String::from_utf8_lossy(fields[6]);
        let raw_message = String::from_utf8_lossy(fields[7]);

        let author_timestamp_sec = author_ts_str.trim().parse::<i64>().map_err(|_| {
            AppError::git_error(
                format!("Invalid author timestamp in git log output: '{author_ts_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let committer_timestamp_sec = committer_ts_str.trim().parse::<i64>().map_err(|_| {
            AppError::git_error(
                format!("Invalid committer timestamp in git log output: '{committer_ts_str}'"),
                None,
                None,
                None,
                None,
                None,
            )
        })?;
        let ref_badges = parse_decorate_badges(&raw_decorate, remote_symrefs);
        let (subject, _body) = split_commit_message_raw(&raw_message);
        let is_head = head_oid.is_some_and(|h| h.eq_ignore_ascii_case(&oid));
        let is_merge = parent_oids.len() >= 2;
        let is_root = parent_oids.is_empty();

        let short_oid_str = short_oid(&oid).to_string();
        entries.push(CommitSummaryEntry {
            oid,
            short_oid: short_oid_str,
            subject,
            author_name,
            author_email,
            author_timestamp_sec,
            committer_timestamp_sec,
            parent_oids,
            ref_badges,
            is_head,
            is_merge,
            is_root,
        });
    }
    Ok(entries)
}

/// 纯只读按 `(skip, max_count)` 拉取指定提交起点的有序历史窗口（使用 `%B` 与无歧义 NUL 分隔）
async fn fetch_history_log_slice(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tip_oid: &str,
    skip: u64,
    max_count: u32,
    head_oid: Option<&str>,
    remote_symrefs: &BTreeSet<String>,
) -> Result<Vec<CommitSummaryEntry>, AppError> {
    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("--decorate=full"),
        OsString::from(format!("--skip={skip}")),
        OsString::from("-n"),
        OsString::from(max_count.to_string()),
        OsString::from("--format=tformat:%H%x00%P%x00%an%x00%ae%x00%at%x00%ct%x00%D%x00%B%x00"),
        OsString::from(tip_oid),
        OsString::from("--"),
    ];
    let output = run_readonly_git(
        runner,
        binding,
        &extra_global,
        &args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit history log read cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(&format!("git log failed for revision '{tip_oid}'"), None));
    }
    parse_history_log_nul(&output.stdout, head_oid, remote_symrefs)
}

/// 当游标偏移需要重定位时，在固定提交图 `git rev-list` 序中定位 `target_oid` 的精确下标
async fn find_commit_index_in_rev_list(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    tip_oid: &str,
    target_oid: &str,
) -> Result<Option<u64>, AppError> {
    let args = [
        OsString::from("rev-list"),
        OsString::from(tip_oid),
        OsString::from("--"),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit history cursor lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git rev-list failed for revision '{tip_oid}'"),
            None,
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for (idx, line) in text.lines().enumerate() {
        if line.trim().eq_ignore_ascii_case(target_oid) {
            return Ok(Some(idx as u64));
        }
    }
    Ok(None)
}

/// 分页列出指定仓库或指定引用的提交历史（支持稳定游标绑定提交图无重复无遗漏翻页、同时间戳提交、根提交、合并提交与 Unborn HEAD 安全空页）
pub async fn list_history(
    handle: &RepoHandle,
    request: CommitHistoryRequest,
) -> Result<CommitHistoryPage, AppError> {
    list_history_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读分页列出提交历史（P1-11 游标绑定首次提交图 + P1-12 版本与 HEAD 一致性）
pub async fn list_history_with_env(
    handle: &RepoHandle,
    request: CommitHistoryRequest,
    env_state: &EnvFixState,
) -> Result<CommitHistoryPage, AppError> {
    validate_history_request(&request)?;
    validate_handle_repo_id(handle, &request.repo_id)?;
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "list_history")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());
    let session_gen = session_token.session_generation();

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, &session_token, "list_history")?;

        let snapshot = handle.refresh_snapshot(None).await?;
        let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;

        let before_head = probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
        let before_versions = handle.current_versions();
        if before_versions != (snapshot.state_version, snapshot.index_version)
            || before_head.0 != snapshot.head_kind
            || before_head.1 != snapshot.head_branch
            || before_head.2 != snapshot.head_oid
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD or version drifted before listing history for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let (head_kind, head_branch, head_oid) = before_head.clone();

        // Unborn 空仓库浏览 HEAD 或当前未出生分支时返回空页而不崩溃
        let target_is_unborn = match request.ref_name.as_deref() {
            None => head_kind == HeadKind::Unborn || head_oid.is_none(),
            Some(ref_name) if head_kind == HeadKind::Unborn => {
                ref_name == "HEAD"
                    || head_branch.as_deref() == Some(ref_name)
                    || head_branch
                        .as_deref()
                        .is_some_and(|branch| ref_name == format!("refs/heads/{branch}"))
            }
            Some(_) => false,
        };

        if target_is_unborn {
            if request.cursor.is_some() {
                return Err(make_stale_state_error(
                    handle,
                    "History cursor is no longer valid on an unborn HEAD",
                ));
            }
            verify_active_repo_session(handle, &session_token, "list_history")?;
            verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;
            return Ok(CommitHistoryPage {
                repo_id: handle.repo_id().to_string(),
                ref_name: request.ref_name,
                request_id: request.request_id,
                state_version: snapshot.state_version,
                entries: Vec::new(),
                next_cursor: None,
                has_more: false,
            });
        }

        let current_tip_oid = match request.ref_name.as_deref() {
            Some(ref_name) => {
                resolve_commit_oid_readonly(&runner, &binding, ref_name, "refName").await?
            }
            None => head_oid.clone().ok_or_else(|| {
                AppError::invalid_input("HEAD does not point to any commit in this repository")
            })?,
        };

        let remote_symrefs = read_remote_symref_names_readonly(&runner, &binding).await?;
        let limit = request.limit as usize;

        // P1-11：通过服务端锚点将游标严格绑定到首次查询的提交图顶点 `pinned_tip_oid`；
        // 翻页期间若切分支、非快进改写或无法证明游标与当前提交图的连续性，必须返回 `StaleState`
        let (pinned_tip_oid, anchor_head_kind, anchor_head_branch, remaining, start_offset) =
            if let Some(cursor) = request.cursor.as_ref() {
                let lookup_key = HistoryCursorAnchorKey {
                    repo_id: handle.repo_id().to_string(),
                    session_generation: session_gen,
                    ref_name: request.ref_name.clone(),
                    cursor: cursor.clone(),
                };
                let Some(anchor) = lookup_history_cursor_anchor(&lookup_key) else {
                    return Err(make_stale_state_error(
                        handle,
                        format!(
                            "History cursor '{}' is expired or not bound to an active commit graph traversal; restart pagination",
                            cursor.last_oid
                        ),
                    ));
                };

                // 当按 HEAD（`refName` 为 `None` 或 `HEAD`/`@`）分页时，若期间发生切分支或切换分离头，直接判定提交图漂移
                let targets_head = request.ref_name.is_none()
                    || matches!(request.ref_name.as_deref(), Some("HEAD" | "@"));
                if targets_head
                    && (head_kind != anchor.initial_head_kind
                        || head_branch != anchor.initial_head_branch)
                {
                    return Err(make_stale_state_error(
                        handle,
                        format!(
                            "HEAD branch drifted during history pagination (initial={:?}/{:?}, current={:?}/{:?}); restart pagination",
                            anchor.initial_head_kind,
                            anchor.initial_head_branch,
                            head_kind,
                            head_branch,
                        ),
                    ));
                }

                // 核验首次固定的提交图顶点 `pinned_tip_oid` 仍与当前引用保持快进祖先连续性；
                // 若发生回退、切到仅含游标提交的侧枝、rebase 或替换合并父提交，则无法证明连续，直接返回 `StaleState`
                if current_tip_oid != anchor.pinned_tip_oid {
                    let is_continuous = is_commit_ancestor_readonly(
                        &runner,
                        &binding,
                        &anchor.pinned_tip_oid,
                        &current_tip_oid,
                        "History pagination continuity check cancelled",
                    )
                    .await
                    .unwrap_or(false);
                    if !is_continuous {
                        return Err(make_stale_state_error(
                            handle,
                            format!(
                                "Target ref tip drifted non-continuously during history pagination: pinned tip '{}' is not an ancestor of current tip '{}'",
                                anchor.pinned_tip_oid, current_tip_oid
                            ),
                        ));
                    }
                }

                let cursor_oid = if cursor.last_oid.len() < 40 {
                    resolve_commit_oid_readonly(
                        &runner,
                        &binding,
                        &cursor.last_oid,
                        "cursor.lastOid",
                    )
                    .await?
                } else {
                    cursor.last_oid.trim().to_ascii_lowercase()
                };

                // 始终沿首次查询固定的不可变提交图 `anchor.pinned_tip_oid` 续读，杜绝合并侧枝静默丢失或同时间戳乱序
                let fast_match = if cursor.offset > 0 {
                    let anchor_skip = cursor.offset - 1;
                    let batch = fetch_history_log_slice(
                        &runner,
                        &binding,
                        &anchor.pinned_tip_oid,
                        anchor_skip,
                        request.limit.saturating_add(2),
                        head_oid.as_deref(),
                        &remote_symrefs,
                    )
                    .await?;
                    if batch
                        .first()
                        .is_some_and(|entry| entry.oid.eq_ignore_ascii_case(&cursor_oid))
                    {
                        let rest: Vec<CommitSummaryEntry> = batch.into_iter().skip(1).collect();
                        Some((rest, cursor.offset))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let (rest, next_start_offset) = match fast_match {
                    Some(hit) => hit,
                    None => {
                        let Some(found_idx) = find_commit_index_in_rev_list(
                            &runner,
                            &binding,
                            &anchor.pinned_tip_oid,
                            &cursor_oid,
                        )
                        .await?
                        else {
                            return Err(make_stale_state_error(
                                handle,
                                format!(
                                    "History cursor commit '{cursor_oid}' is no longer reachable from pinned commit graph '{}'",
                                    anchor.pinned_tip_oid
                                ),
                            ));
                        };
                        let next_skip = found_idx.saturating_add(1);
                        let rest = fetch_history_log_slice(
                            &runner,
                            &binding,
                            &anchor.pinned_tip_oid,
                            next_skip,
                            request.limit.saturating_add(1),
                            head_oid.as_deref(),
                            &remote_symrefs,
                        )
                        .await?;
                        (rest, next_skip)
                    }
                };

                (
                    anchor.pinned_tip_oid,
                    anchor.initial_head_kind,
                    anchor.initial_head_branch,
                    rest,
                    next_start_offset,
                )
            } else {
                let rest = fetch_history_log_slice(
                    &runner,
                    &binding,
                    &current_tip_oid,
                    0,
                    request.limit.saturating_add(1),
                    head_oid.as_deref(),
                    &remote_symrefs,
                )
                .await?;
                (
                    current_tip_oid.clone(),
                    head_kind,
                    head_branch.clone(),
                    rest,
                    0u64,
                )
            };

        let has_more = remaining.len() > limit;
        let mut entries = remaining;
        entries.truncate(limit);

        let next_cursor = if has_more {
            entries.last().map(|last| CommitHistoryCursor {
                last_oid: last.oid.clone(),
                last_committer_timestamp_sec: last.committer_timestamp_sec,
                offset: start_offset.saturating_add(entries.len() as u64),
            })
        } else {
            None
        };

        // 读后复核会话存活、路径身份、HEAD 与版本号一致（若按显式 refName 查询，一并复核该引用未漂移）
        verify_active_repo_session(handle, &session_token, "list_history")?;
        let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let after_head =
            probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
        let after_versions = handle.current_versions();
        let after_tip_matches = match request.ref_name.as_deref() {
            Some(ref_name) => {
                resolve_commit_oid_readonly(&runner, &after_binding, ref_name, "refName")
                    .await
                    .ok()
                    .as_deref()
                    == Some(current_tip_oid.as_str())
            }
            None => after_head.2.as_deref() == Some(current_tip_oid.as_str()),
        };

        if after_binding != binding
            || after_head != before_head
            || !after_tip_matches
            || after_versions != (snapshot.state_version, snapshot.index_version)
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository state changed concurrently while reading commit history for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        // 所有一致性校验通过后，将下一页游标继续绑定到同一 `pinned_tip_oid` 与初始 HEAD 语义
        if let Some(ref next_cur) = next_cursor {
            record_history_cursor_anchor(
                HistoryCursorAnchorKey {
                    repo_id: handle.repo_id().to_string(),
                    session_generation: session_gen,
                    ref_name: request.ref_name.clone(),
                    cursor: next_cur.clone(),
                },
                pinned_tip_oid,
                anchor_head_kind,
                anchor_head_branch,
            );
        }

        return Ok(CommitHistoryPage {
            repo_id: handle.repo_id().to_string(),
            ref_name: request.ref_name,
            request_id: request.request_id,
            state_version: snapshot.state_version,
            entries,
            next_cursor,
            has_more,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "Repository state remained unstable while listing history for '{}'",
            handle.repo_id()
        ),
    ))
}

/// 单个提交的完整头信息与提交说明解析结果
struct ParsedCommitDetailMeta {
    oid: String,
    parent_oids: Vec<String>,
    author_name: String,
    author_email: String,
    author_timestamp_sec: i64,
    committer_name: String,
    committer_email: String,
    committer_timestamp_sec: i64,
    ref_badges: Vec<String>,
    subject: String,
    body: String,
}

/// 纯只读读取单个提交的完整元数据（含作者、提交者、全部父节点 OID、引用徽标与基于完整原始 `%B` 拆分的 `subject` + `body`）
async fn read_commit_detail_meta_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    commit_oid: &str,
    remote_symrefs: &BTreeSet<String>,
) -> Result<ParsedCommitDetailMeta, AppError> {
    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let args = [
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("-n"),
        OsString::from("1"),
        OsString::from("--decorate=full"),
        OsString::from(
            "--format=tformat:%H%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%D%x00%B%x00",
        ),
        OsString::from(commit_oid),
        OsString::from("--"),
    ];
    let output = run_readonly_git(
        runner,
        binding,
        &extra_global,
        &args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit metadata lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git log metadata lookup failed for commit '{commit_oid}'"),
            None,
        ));
    }

    let mut records =
        parse_nul_delimited_log_records(&output.stdout, 10, "git log commit metadata")?;
    let Some(fields) = records.pop() else {
        return Err(AppError::git_error(
            format!("Empty commit metadata output for commit '{commit_oid}'"),
            None,
            None,
            None,
            None,
            None,
        ));
    };

    let oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
    if !is_valid_oid_bytes(oid.as_bytes()) {
        return Err(AppError::git_error(
            format!("Malformed commit OID '{oid}' in metadata output"),
            None,
            None,
            None,
            None,
            None,
        ));
    }
    let raw_parents = String::from_utf8_lossy(fields[1]);
    let parent_oids: Vec<String> = raw_parents
        .split_ascii_whitespace()
        .filter(|tok| is_valid_oid_bytes(tok.as_bytes()))
        .map(str::to_ascii_lowercase)
        .collect();
    let author_name = String::from_utf8_lossy(fields[2]).into_owned();
    let author_email = String::from_utf8_lossy(fields[3]).into_owned();
    let author_ts_str = String::from_utf8_lossy(fields[4]);
    let committer_name = String::from_utf8_lossy(fields[5]).into_owned();
    let committer_email = String::from_utf8_lossy(fields[6]).into_owned();
    let committer_ts_str = String::from_utf8_lossy(fields[7]);
    let raw_decorate = String::from_utf8_lossy(fields[8]);
    let raw_message = String::from_utf8_lossy(fields[9]);

    let author_timestamp_sec = author_ts_str.trim().parse::<i64>().map_err(|_| {
        AppError::git_error(
            format!("Invalid author timestamp '{author_ts_str}' for commit '{oid}'"),
            None,
            None,
            None,
            None,
            None,
        )
    })?;
    let committer_timestamp_sec = committer_ts_str.trim().parse::<i64>().map_err(|_| {
        AppError::git_error(
            format!("Invalid committer timestamp '{committer_ts_str}' for commit '{oid}'"),
            None,
            None,
            None,
            None,
            None,
        )
    })?;

    let (subject, body) = split_commit_message_raw(&raw_message);

    Ok(ParsedCommitDetailMeta {
        oid,
        parent_oids,
        author_name,
        author_email,
        author_timestamp_sec,
        committer_name,
        committer_email,
        committer_timestamp_sec,
        ref_badges: parse_decorate_badges(&raw_decorate, remote_symrefs),
        subject,
        body,
    })
}

/// 纯只读批量读取所有父提交的 `(oid, short_oid, subject)` 摘要（严格保持原 `parent_oids` 顺序，基于 `%B` 与 NUL 分隔）
async fn read_commit_parent_summaries_readonly(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    parent_oids: &[String],
) -> Result<Vec<CommitParentSummary>, AppError> {
    if parent_oids.is_empty() {
        return Ok(Vec::new());
    }
    let extra_global = [
        OsString::from("-c"),
        OsString::from("i18n.logOutputEncoding=utf-8"),
    ];
    let mut args = vec![
        OsString::from("log"),
        OsString::from("--no-show-signature"),
        OsString::from("--no-walk"),
        OsString::from("--format=tformat:%H%x00%B%x00"),
    ];
    for p_oid in parent_oids {
        args.push(OsString::from(p_oid));
    }
    args.push(OsString::from("--"));

    let output = run_readonly_git(
        runner,
        binding,
        &extra_global,
        &args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit parent summaries lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error("git log --no-walk failed for parent summaries", None));
    }

    let records = parse_nul_delimited_log_records(&output.stdout, 2, "git log parent summaries")?;
    let mut subject_by_oid: HashMap<String, String> = HashMap::with_capacity(records.len());
    for fields in records {
        let oid = String::from_utf8_lossy(trim_ascii_bytes(fields[0])).to_ascii_lowercase();
        let raw_message = String::from_utf8_lossy(fields[1]);
        let (subject, _body) = split_commit_message_raw(&raw_message);
        subject_by_oid.insert(oid, subject);
    }

    Ok(parent_oids
        .iter()
        .map(|p_oid| CommitParentSummary {
            oid: p_oid.clone(),
            short_oid: short_oid(p_oid).to_string(),
            subject: subject_by_oid.get(p_oid).cloned().unwrap_or_default(),
        })
        .collect())
}

/// 纯只读执行 `git diff-tree -r -M -z --no-commit-id --raw --no-abbrev <base_oid> <commit_oid>`
async fn fetch_commit_tree_raw_entries(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_oid: &str,
    commit_oid: &str,
) -> Result<Vec<TrackedRawDiffEntry>, AppError> {
    let args = [
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("-M"),
        OsString::from("-z"),
        OsString::from("--no-commit-id"),
        OsString::from("--raw"),
        OsString::from("--no-abbrev"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(base_oid),
        OsString::from(commit_oid),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit tree diff raw lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git diff-tree --raw failed for '{base_oid}'..'{commit_oid}'"),
            None,
        ));
    }
    Ok(parse_git_diff_raw_z(&output.stdout))
}

/// 纯只读执行 `git diff-tree -r -M -z --no-commit-id --numstat <base_oid> <commit_oid>` 采集每文件增删行统计
async fn fetch_commit_tree_numstat(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    base_oid: &str,
    commit_oid: &str,
) -> Result<HashMap<String, (Option<u32>, Option<u32>)>, AppError> {
    let args = [
        OsString::from("diff-tree"),
        OsString::from("-r"),
        OsString::from("-M"),
        OsString::from("-z"),
        OsString::from("--no-commit-id"),
        OsString::from("--numstat"),
        OsString::from("--no-color"),
        OsString::from("--no-ext-diff"),
        OsString::from("--no-textconv"),
        OsString::from(base_oid),
        OsString::from(commit_oid),
    ];
    let output = run_readonly_git(runner, binding, &[], &args, None, READONLY_GIT_TIMEOUT).await?;
    if output.cancelled {
        return Err(AppError::cancelled(
            None,
            "Commit tree diff numstat lookup cancelled",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(output.to_git_error(
            &format!("git diff-tree --numstat failed for '{base_oid}'..'{commit_oid}'"),
            None,
        ));
    }

    let mut stats: HashMap<String, (Option<u32>, Option<u32>)> = HashMap::new();
    let parts: Vec<&[u8]> = output.stdout.split(|&b| b == 0).collect();
    let mut idx = 0usize;
    while idx < parts.len() {
        let rec = parts[idx];
        idx += 1;
        if rec.is_empty() {
            continue;
        }
        let mut tabs = rec.splitn(3, |&b| b == b'\t');
        let (Some(adds_raw), Some(dels_raw), Some(path_part)) =
            (tabs.next(), tabs.next(), tabs.next())
        else {
            continue;
        };
        let encoded_path = if path_part.is_empty() {
            if idx + 1 >= parts.len() {
                break;
            }
            let new_p = parts[idx + 1];
            idx += 2;
            encode_repo_path_bytes(new_p)
        } else {
            encode_repo_path_bytes(path_part)
        };

        let parsed_pair = if adds_raw == b"-" || dels_raw == b"-" {
            (None, None)
        } else {
            let adds = std::str::from_utf8(adds_raw)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|v| u32::try_from(v).unwrap_or(u32::MAX));
            let dels = std::str::from_utf8(dels_raw)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|v| u32::try_from(v).unwrap_or(u32::MAX));
            (adds, dels)
        };

        stats
            .entry(encoded_path)
            .and_modify(|existing| match (*existing, parsed_pair) {
                ((Some(a1), Some(d1)), (Some(a2), Some(d2))) => {
                    *existing = (Some(a1.saturating_add(a2)), Some(d1.saturating_add(d2)));
                }
                _ => {
                    *existing = (None, None);
                }
            })
            .or_insert(parsed_pair);
    }

    Ok(stats)
}

/// 将 `git diff-tree --raw` 状态码映射为 `FileChangeStatus`
fn map_raw_diff_status_code(code: u8) -> FileChangeStatus {
    match code {
        b'A' => FileChangeStatus::Added,
        b'M' => FileChangeStatus::Modified,
        b'D' => FileChangeStatus::Deleted,
        b'R' => FileChangeStatus::Renamed,
        b'C' => FileChangeStatus::Copied,
        b'T' => FileChangeStatus::TypeChanged,
        b'U' => FileChangeStatus::Conflicted,
        _ => FileChangeStatus::Modified,
    }
}

/// 获取指定提交的完整元数据、全部 Parent 摘要与按所选 Parent（根提交对比空树）计算的变更文件列表及行统计
pub async fn get_commit_detail(
    handle: &RepoHandle,
    request: CommitDetailRequest,
) -> Result<CommitDetailResponse, AppError> {
    get_commit_detail_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读获取提交详情与变更文件清单
pub async fn get_commit_detail_with_env(
    handle: &RepoHandle,
    request: CommitDetailRequest,
    env_state: &EnvFixState,
) -> Result<CommitDetailResponse, AppError> {
    validate_handle_repo_id(handle, &request.repo_id)?;
    validate_non_empty_token("requestId", &request.request_id)?;
    validate_git_rev_arg("commitOid", &request.commit_oid)?;
    if let Some(parent_oid) = request.parent_oid.as_deref() {
        validate_git_rev_arg("parentOid", parent_oid)?;
    }

    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "get_commit_detail")?;

    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    let resolved_commit_oid =
        resolve_commit_oid_readonly(&runner, &binding, &request.commit_oid, "commitOid").await?;
    let remote_symrefs = read_remote_symref_names_readonly(&runner, &binding).await?;
    let meta =
        read_commit_detail_meta_readonly(&runner, &binding, &resolved_commit_oid, &remote_symrefs)
            .await?;
    let (selected_parent_oid, base_oid) = select_commit_parent_base(
        &runner,
        &binding,
        &live_paths,
        &meta.oid,
        &meta.parent_oids,
        request.parent_oid.as_deref(),
    )
    .await?;

    let parents =
        read_commit_parent_summaries_readonly(&runner, &binding, &meta.parent_oids).await?;
    let raw_entries =
        fetch_commit_tree_raw_entries(&runner, &binding, &base_oid, &meta.oid).await?;
    let numstat_map = fetch_commit_tree_numstat(&runner, &binding, &base_oid, &meta.oid).await?;

    let mut files = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let (repo_path, display_path) = format_repo_and_display_path(&entry.new_path_bytes);
        let old_path = if matches!(entry.status_code, b'R' | b'C') {
            Some(entry.old_encoded_path)
        } else {
            None
        };
        let status = map_raw_diff_status_code(entry.status_code);
        let (additions, deletions) = numstat_map.get(&repo_path).copied().unwrap_or((None, None));
        files.push(CommitFileEntry {
            repo_path,
            display_path,
            old_path,
            status,
            additions,
            deletions,
        });
    }

    verify_active_repo_session(handle, &session_token, "get_commit_detail")?;
    verify_live_repo_paths_match_handle_async(handle, handle.repo_id()).await?;

    Ok(CommitDetailResponse {
        repo_id: handle.repo_id().to_string(),
        request_id: request.request_id,
        commit_oid: meta.oid,
        selected_parent_oid,
        parent_oids: meta.parent_oids,
        parents,
        subject: meta.subject,
        body: meta.body,
        author_name: meta.author_name,
        author_email: meta.author_email,
        author_timestamp_sec: meta.author_timestamp_sec,
        committer_name: meta.committer_name,
        committer_email: meta.committer_email,
        committer_timestamp_sec: meta.committer_timestamp_sec,
        ref_badges: meta.ref_badges,
        files,
    })
}

/// 纯只读读取指定历史提交与所选父提交（根提交对比空树）之间的单文件结构化 Diff（支持文本、图片、ModeOnly、RenameOnly、Binary、忽略空白与分块切片）
/// - P1-13：复用统一版本校验并在读前/读后复核实时 HEAD、Index 指纹、符号引用解析结果与句柄版本未漂移；
/// - P1-15：保留 `120000` 符号链接单条原始记录用于新旧双路径与 `RenameOnly` 判定，仅在图片与纯权限分支限制普通文件模式；
/// - P1-07：绑定并校验同一活跃未关闭会话令牌，关闭后绝不签发图片预览租约。
#[allow(clippy::too_many_arguments)]
async fn read_commit_file_diff_with_env_internal(
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    snapshot: &RepoSnapshot,
    fixed: &FixedIndexSnapshot,
    request: DiffRequest,
    raw_syntax_bytes: Vec<u8>,
    rel_path: PathBuf,
    env_state: &EnvFixState,
    mut after_last_async_read_hook: Option<PostReadHook>,
) -> Result<DiffResponse, AppError> {
    verify_active_repo_session(handle, session_token, "commit diff read")?;

    let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    // P1-13：读前复核实时 `.git/index` 指纹与实时 HEAD 与当前版本快照一致，
    // 防止外部推进 HEAD 后旧版本请求以 `commitOid=HEAD` 读到另一提交内容
    let git_dir_before = binding.git_dir.clone();
    let before_index_fp =
        tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_before))
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining commit diff pre-read index fingerprint check: {err}"
                ))
            })??;
    if !before_index_fp.content_equals(&fixed.index_fingerprint) {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Git index changed externally before reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let (before_head_kind, before_head_branch, before_head_oid) =
        probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
    if before_head_kind != snapshot.head_kind
        || before_head_branch != snapshot.head_branch
        || before_head_oid != snapshot.head_oid
    {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository HEAD changed externally before reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let raw_commit_oid = request
        .commit_oid
        .as_deref()
        .ok_or_else(|| AppError::invalid_input("Commit basis DiffRequest requires commitOid"))?;
    let is_symbolic_commit_ref = !is_valid_oid_bytes(raw_commit_oid.as_bytes());

    // 若请求使用 `HEAD` / `@` 符号引用，严格按已核验的版本一致快照解析出具体提交 OID
    let resolved_commit_oid = if matches!(raw_commit_oid, "HEAD" | "@") {
        if snapshot.head_kind == HeadKind::Unborn {
            return Err(AppError::invalid_input(format!(
                "Unable to resolve commitOid '{raw_commit_oid}' on an unborn HEAD"
            )));
        }
        snapshot.head_oid.clone().ok_or_else(|| {
            AppError::invalid_input(format!(
                "Unable to resolve commitOid '{raw_commit_oid}' to a valid commit"
            ))
        })?
    } else {
        resolve_commit_oid_readonly(&runner, &binding, raw_commit_oid, "commitOid").await?
    };

    let parent_oids =
        read_commit_parent_oids_readonly(&runner, &binding, &resolved_commit_oid).await?;
    let (selected_parent_oid, base_oid) = select_commit_parent_base(
        &runner,
        &binding,
        &live_paths,
        &resolved_commit_oid,
        &parent_oids,
        request.parent_oid.as_deref(),
    )
    .await?;

    let (canonical_repo_path, display_path) = format_repo_and_display_path(&raw_syntax_bytes);
    let target_git_path = format_git_diff_path(&raw_syntax_bytes);

    let mut normalized_request = request.clone();
    normalized_request.commit_oid = Some(resolved_commit_oid.clone());
    normalized_request.parent_oid = selected_parent_oid.clone();

    let commit_anchor = LiveDiffSourceAnchor {
        canonical_worktree_root: binding.worktree_root.clone(),
        canonical_git_dir: binding.git_dir.clone(),
        canonical_common_dir: binding.common_dir.clone(),
        is_linked_worktree: binding.is_linked_worktree,
        head_kind: snapshot.head_kind,
        head_branch: snapshot.head_branch.clone(),
        head_oid: snapshot.head_oid.clone(),
        index_exists: fixed.index_fingerprint.exists,
        index_byte_len: fixed.index_fingerprint.byte_len,
        index_content_hash: fixed.index_fingerprint.content_hash.clone(),
        target: LiveDiffTargetAnchor::Staged(Vec::new()),
    };

    let raw_entries =
        fetch_commit_tree_raw_entries(&runner, &binding, &base_oid, &resolved_commit_oid).await?;
    let mut matching_raw_entries: Vec<&TrackedRawDiffEntry> = raw_entries
        .iter()
        .filter(|entry| entry.new_encoded_path == canonical_repo_path)
        .collect();
    if matching_raw_entries.is_empty() {
        matching_raw_entries = raw_entries
            .iter()
            .filter(|entry| entry.old_encoded_path == canonical_repo_path)
            .collect();
    }

    let built_cached = if matching_raw_entries.is_empty() {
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
            &normalized_request,
            canonical_repo_path.clone(),
            display_path,
            commit_anchor,
            empty_parsed,
            None,
            DiffFingerprintPayload::RawDiffBytes(Vec::new()),
        )
    } else {
        // P1-15：保留 `120000` 符号链接（及非 TypeChange 单条目）用于选择新旧双路径与判定 RenameOnly，
        // 仅在图片与纯权限 ModeOnly 分支限制普通文件模式
        let single_raw_entry = if matching_raw_entries.len() == 1 {
            let entry = matching_raw_entries[0];
            if entry.status_code != b'T' {
                Some(entry)
            } else {
                None
            }
        } else {
            None
        };

        let mut pre_resolved_cached: Option<CachedFileDiff> = None;
        let mut entry_content_changed = true;

        if let Some(raw_entry) = single_raw_entry {
            let is_non_regular = is_non_regular_mode_pair(
                raw_entry.old_mode.as_deref(),
                raw_entry.new_mode.as_deref(),
            );
            let mode_changed = raw_entry.old_mode.is_some()
                && raw_entry.new_mode.is_some()
                && raw_entry.old_mode != raw_entry.new_mode;
            let path_changed = raw_entry.status_code == b'R'
                && raw_entry.old_path_bytes != raw_entry.new_path_bytes;
            let content_changed = matches!(raw_entry.status_code, b'A' | b'D')
                || raw_entry.old_oid != raw_entry.new_oid;
            entry_content_changed = content_changed;

            let candidate_img_fmt = if !is_non_regular {
                detect_image_format_by_extension_bytes(&raw_entry.new_path_bytes)
                    .or_else(|| detect_image_format_by_extension_bytes(&raw_entry.old_path_bytes))
            } else {
                None
            };

            if !content_changed && path_changed {
                let rename_or_compound = ParsedUnifiedDiff {
                    kind: DiffKind::RenameOnly,
                    old_mode: raw_entry.old_mode.clone(),
                    new_mode: raw_entry.new_mode.clone(),
                    old_path: Some(format_git_diff_path(&raw_entry.old_path_bytes)),
                    new_path: Some(format_git_diff_path(&raw_entry.new_path_bytes)),
                    hunks: Vec::new(),
                    binary_notice: None,
                };
                pre_resolved_cached = Some(build_cached_from_parsed(
                    snapshot,
                    &normalized_request,
                    canonical_repo_path.clone(),
                    display_path.clone(),
                    commit_anchor.clone(),
                    rename_or_compound,
                    None,
                    DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                ));
            } else if !content_changed && mode_changed && !is_non_regular {
                let meta_path = Some(format_git_diff_path(&raw_entry.new_path_bytes));
                let mode_only = ParsedUnifiedDiff {
                    kind: DiffKind::ModeOnly,
                    old_mode: raw_entry.old_mode.clone(),
                    new_mode: raw_entry.new_mode.clone(),
                    old_path: meta_path.clone(),
                    new_path: meta_path,
                    hunks: Vec::new(),
                    binary_notice: None,
                };
                pre_resolved_cached = Some(build_cached_from_parsed(
                    snapshot,
                    &normalized_request,
                    canonical_repo_path.clone(),
                    display_path.clone(),
                    commit_anchor.clone(),
                    mode_only,
                    None,
                    DiffFingerprintPayload::RawDiffBytes(raw_entry.fingerprint_seed()),
                ));
            } else if content_changed && !is_non_regular {
                if let Some(expected_fmt) = candidate_img_fmt {
                    let old_source = if raw_entry.status_code != b'A'
                        && is_regular_git_mode_str(raw_entry.old_mode.as_deref())
                    {
                        if let Some(old_oid) = raw_entry.old_oid.as_deref() {
                            Some(
                                read_git_blob_image_source_required(
                                    &runner, &binding, old_oid, "old", None,
                                )
                                .await?,
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let new_source = if raw_entry.status_code != b'D'
                        && is_regular_git_mode_str(raw_entry.new_mode.as_deref())
                    {
                        if let Some(new_oid) = raw_entry.new_oid.as_deref() {
                            Some(
                                read_git_blob_image_source_required(
                                    &runner, &binding, new_oid, "new", None,
                                )
                                .await?,
                            )
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let old_path_meta = if raw_entry.status_code == b'A' {
                        None
                    } else {
                        Some(format_git_diff_path(&raw_entry.old_path_bytes))
                    };
                    let new_path_meta = if raw_entry.status_code == b'D' {
                        None
                    } else {
                        Some(format_git_diff_path(&raw_entry.new_path_bytes))
                    };

                    let snapshot_cloned = snapshot.clone();
                    let request_cloned = normalized_request.clone();
                    let canonical_repo_path_cloned = canonical_repo_path.clone();
                    let display_path_cloned = display_path.clone();
                    let anchor_cloned = commit_anchor.clone();
                    let old_mode_cloned = raw_entry.old_mode.clone();
                    let new_mode_cloned = raw_entry.new_mode.clone();

                    pre_resolved_cached = tokio::task::spawn_blocking(move || {
                        try_build_cached_image_diff(ImageDiffBuildInput {
                            snapshot: &snapshot_cloned,
                            request: &request_cloned,
                            canonical_repo_path: canonical_repo_path_cloned,
                            display_path: display_path_cloned,
                            source_anchor: anchor_cloned,
                            expected_format: expected_fmt,
                            old_source,
                            new_source,
                            old_mode: old_mode_cloned,
                            new_mode: new_mode_cloned,
                            old_path: old_path_meta,
                            new_path: new_path_meta,
                        })
                    })
                    .await
                    .map_err(|err| {
                        AppError::internal_error(format!(
                            "Failed joining commit image diff audit task: {err}"
                        ))
                    })?;
                }
            }
        }

        if let Some(resolved) = pre_resolved_cached {
            resolved
        } else {
            let mut path_specs: Vec<OsString> = Vec::with_capacity(2);
            let mut detect_copies = false;
            if let Some(raw_entry) = single_raw_entry {
                if matches!(raw_entry.status_code, b'R' | b'C') {
                    detect_copies = raw_entry.status_code == b'C';
                    if let Ok(old_p) = platform::path_buf_from_raw_bytes(&raw_entry.old_path_bytes)
                    {
                        path_specs.push(old_p.into_os_string());
                    }
                }
                if let Ok(new_p) = platform::path_buf_from_raw_bytes(&raw_entry.new_path_bytes) {
                    path_specs.push(new_p.into_os_string());
                }
            }
            if path_specs.is_empty() {
                path_specs.push(rel_path.into_os_string());
            }

            let mut diff_args = vec![
                OsString::from("diff"),
                OsString::from("--no-color"),
                OsString::from("--no-ext-diff"),
                OsString::from("--no-textconv"),
                OsString::from("--src-prefix=a/"),
                OsString::from("--dst-prefix=b/"),
                OsString::from(if detect_copies { "-C" } else { "-M" }),
            ];
            if normalized_request.ignore_whitespace {
                diff_args.push(OsString::from("-w"));
            }
            diff_args.push(OsString::from(&base_oid));
            diff_args.push(OsString::from(&resolved_commit_oid));
            diff_args.push(OsString::from("--"));
            diff_args.extend(path_specs);

            let diff_out = run_readonly_git(
                &runner,
                &binding,
                &[],
                &diff_args,
                None,
                READONLY_GIT_TIMEOUT,
            )
            .await?;
            if diff_out.cancelled {
                return Err(AppError::cancelled(
                    None,
                    "Commit file diff cancelled",
                    None,
                    None,
                ));
            }
            if !diff_out.success {
                return Err(diff_out.to_git_error(
                    &format!("git diff failed for commit '{resolved_commit_oid}' vs '{base_oid}'"),
                    None,
                ));
            }

            let mut parsed =
                parse_single_file_unified_diff(&diff_out.stdout, &target_git_path, false);

            if normalized_request.ignore_whitespace
                && matches!(parsed.kind, DiffKind::ModeOnly | DiffKind::RenameOnly)
                && entry_content_changed
            {
                parsed.kind = DiffKind::Text;
            }

            if parsed.kind == DiffKind::RenameOnly
                && parsed.old_mode.is_none()
                && parsed.new_mode.is_none()
            {
                if let Some(raw_entry) = single_raw_entry {
                    parsed.old_mode = raw_entry.old_mode.clone();
                    parsed.new_mode = raw_entry.new_mode.clone();
                }
            }

            let known_binary_bytes = if parsed.kind == DiffKind::Binary {
                let probe_oid = single_raw_entry.and_then(|e| {
                    if is_non_regular_mode_pair(e.old_mode.as_deref(), e.new_mode.as_deref()) {
                        None
                    } else {
                        e.new_oid.as_deref().or(e.old_oid.as_deref())
                    }
                });
                match probe_oid {
                    Some(oid) => read_git_object_size(&runner, &binding, oid, None)
                        .await
                        .ok()
                        .flatten()
                        .map(|sz| usize::try_from(sz).unwrap_or(usize::MAX)),
                    None => None,
                }
            } else {
                None
            };

            build_cached_from_parsed(
                snapshot,
                &normalized_request,
                canonical_repo_path,
                display_path,
                commit_anchor,
                parsed,
                known_binary_bytes,
                DiffFingerprintPayload::RawDiffBytes(diff_out.stdout),
            )
        }
    };

    let cached_arc = Arc::new(built_cached);
    let mut response =
        build_response_from_cached(&cached_arc, snapshot, &normalized_request, handle).await?;
    response.commit_oid = Some(resolved_commit_oid.clone());
    response.parent_oid = selected_parent_oid;

    if let Some(hook) = after_last_async_read_hook.take() {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!(
                "Failed joining commit diff post-read test hook: {err}"
            ))
        })?;
    }

    // P1-07 / P1-13：返回前复核会话仍活跃、路径身份未漂移、HEAD/Index 未漂移、符号引用未漂移且版本号未推进
    verify_active_repo_session(handle, session_token, "commit diff read")?;
    let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
    if after_binding != binding {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository identity drifted while reading commit diff for '{}'",
                request.repo_path
            ),
        ));
    }

    let git_dir_after = after_binding.git_dir.clone();
    let after_index_fp =
        tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_after))
            .await
            .map_err(|err| {
                AppError::internal_error(format!(
                    "Failed joining commit diff post-read index fingerprint check: {err}"
                ))
            })??;
    if !after_index_fp.content_equals(&fixed.index_fingerprint) {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Git index changed while reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    let (after_head_kind, after_head_branch, after_head_oid) =
        probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
    if after_head_kind != snapshot.head_kind
        || after_head_branch != snapshot.head_branch
        || after_head_oid != snapshot.head_oid
    {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository HEAD changed while reading commit diff for '{}'; refresh repository snapshot before retrying",
                request.repo_path
            ),
        ));
    }

    if is_symbolic_commit_ref && !matches!(raw_commit_oid, "HEAD" | "@") {
        let re_resolved =
            resolve_commit_oid_readonly(&runner, &after_binding, raw_commit_oid, "commitOid")
                .await
                .ok();
        if re_resolved.as_deref() != Some(resolved_commit_oid.as_str()) {
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Symbolic commitOid '{raw_commit_oid}' drifted while reading commit diff for '{}'",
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
                "Repository state changed while reading commit diff for '{}': requested (state={}, index={}), current (state={}, index={})",
                request.repo_path,
                request.state_version,
                request.index_version,
                after_state,
                after_index,
            ),
        ));
    }
    verify_active_repo_session(handle, session_token, "commit diff read")?;

    attach_fresh_image_preview_leases(&cached_arc, handle, session_token, snapshot, &mut response);
    verify_active_repo_session(handle, session_token, "commit diff read")?;

    Ok(response)
}

/// 禁止执行 `git commit --amend` 的仓库状态阻塞原因（P1-17：供 `reader.rs` 与 `cli_writer.rs` 共用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AmendBlockReason {
    /// 空仓 Unborn HEAD（尚无提交可修订）
    UnbornHead,
    /// 正在进行合并操作（`MERGE_HEAD`）
    MergeInProgress,
    /// 正在进行 Cherry-pick 操作（`CHERRY_PICK_HEAD` 或 `sequencer/todo`）
    CherryPickInProgress,
    /// 正在进行 Revert 操作（`REVERT_HEAD` 或 `sequencer/todo`）
    RevertInProgress,
    /// 正在进行 Rebase 或 `git am` 操作（`rebase-merge/`、`rebase-apply/`）
    RebaseInProgress,
    /// 正在进行 Bisect 二分排查（`BISECT_LOG` / `BISECT_START`）
    BisectInProgress,
    /// 工作区/Index 存在未解决的合并冲突
    UnresolvedConflicts,
}

impl AmendBlockReason {
    /// 将阻塞原因转换为统一的结构化 `AppError`（未解决冲突返回 `RepoConflict`，其余状态返回 `InvalidInput`）
    pub(crate) fn into_app_error(self) -> AppError {
        match self {
            Self::UnbornHead => AppError::invalid_input(
                "Cannot amend commit on an unborn HEAD with no existing commits",
            ),
            Self::MergeInProgress => {
                AppError::invalid_input("Cannot amend commit while a merge is in progress")
            }
            Self::CherryPickInProgress => {
                AppError::invalid_input("Cannot amend commit while a cherry-pick is in progress")
            }
            Self::RevertInProgress => {
                AppError::invalid_input("Cannot amend commit while a revert is in progress")
            }
            Self::RebaseInProgress => {
                AppError::invalid_input("Cannot amend commit while a rebase or am is in progress")
            }
            Self::BisectInProgress => {
                AppError::invalid_input("Cannot amend commit while a git bisect is in progress")
            }
            Self::UnresolvedConflicts => AppError::repo_conflict(
                "Cannot commit while unresolved conflicts exist in the working copy",
                None,
                None,
                None,
            ),
        }
    }
}

/// 统一判定当前仓库状态是否允许执行 `git commit --amend`（P1-17：供 `reader.rs` 与 `cli_writer.rs` 共用）：
/// - 覆盖 Unborn HEAD、未解决冲突及所有实际禁止 Amend 的进行中操作标记
///   （`MERGE_HEAD`、`CHERRY_PICK_HEAD`、`REVERT_HEAD`、`rebase-merge/`、`rebase-apply/`、`BISECT_LOG`、`BISECT_START`、`sequencer/todo`）；
/// - 特别覆盖 cherry-pick 冲突已解决并暂存（`has_unmerged_conflicts == false`）但 `CHERRY_PICK_HEAD` 仍存在的场景，一律拒绝。
pub(crate) fn check_amend_allowed(
    git_dir: &Path,
    head_kind: HeadKind,
    head_oid: Option<&str>,
    operation_kind: RepoOperationKind,
    has_unmerged_conflicts: bool,
) -> Result<(), AmendBlockReason> {
    if head_kind == HeadKind::Unborn || head_oid.is_none() {
        return Err(AmendBlockReason::UnbornHead);
    }

    if git_dir.join("MERGE_HEAD").is_file() || operation_kind == RepoOperationKind::Merging {
        return Err(AmendBlockReason::MergeInProgress);
    }

    if git_dir.join("CHERRY_PICK_HEAD").is_file()
        || operation_kind == RepoOperationKind::CherryPicking
    {
        return Err(AmendBlockReason::CherryPickInProgress);
    }

    if git_dir.join("REVERT_HEAD").is_file() || operation_kind == RepoOperationKind::Reverting {
        return Err(AmendBlockReason::RevertInProgress);
    }

    if git_dir.join("rebase-merge").is_dir()
        || git_dir.join("rebase-apply").is_dir()
        || operation_kind == RepoOperationKind::Rebasing
    {
        return Err(AmendBlockReason::RebaseInProgress);
    }

    if git_dir.join("BISECT_LOG").is_file() || git_dir.join("BISECT_START").is_file() {
        return Err(AmendBlockReason::BisectInProgress);
    }

    if let Some(seq_op) = probe_sequencer_todo_operation(git_dir) {
        return Err(match seq_op {
            RepoOperationKind::CherryPicking => AmendBlockReason::CherryPickInProgress,
            RepoOperationKind::Reverting => AmendBlockReason::RevertInProgress,
            RepoOperationKind::Merging => AmendBlockReason::MergeInProgress,
            RepoOperationKind::Rebasing => AmendBlockReason::RebaseInProgress,
            RepoOperationKind::None => unreachable!(),
        });
    }

    if has_unmerged_conflicts {
        return Err(AmendBlockReason::UnresolvedConflicts);
    }

    Ok(())
}

/// 统一判定当前仓库是否允许执行仅改提交说明的 Amend（P1-17：直接复用 `check_amend_allowed`）
pub(crate) fn can_amend_message_only(
    git_dir: &Path,
    head_kind: HeadKind,
    head_oid: Option<&str>,
    operation_kind: RepoOperationKind,
    has_unmerged_conflicts: bool,
) -> bool {
    check_amend_allowed(
        git_dir,
        head_kind,
        head_oid,
        operation_kind,
        has_unmerged_conflicts,
    )
    .is_ok()
}

/// 实时探测指定本地分支真实远端上游的结果（P2-05 + P1-12）
#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteUpstreamProbe {
    /// 对应本地分支指向已偏离预期 `expected_head_oid`（探测期间发生外部提交或重置）
    BranchDrifted,
    /// 未配置上游，或仅配置了本地分支跟踪关系（`branch.<name>.remote = .` / 非 `refs/remotes/...`）
    NoRemoteUpstream,
    /// 已绑定真实远端跟踪分支并解析出远端跟踪提交 OID
    RemoteUpstream {
        upstream_ref: String,
        upstream_oid: String,
    },
}

/// 纯只读探测指定本地分支的真实远端上游引用与提交 OID（P2-05：严格排除 `remote=.` 本地跟踪分支，仅认真实 `refs/remotes/...` 上游）
async fn probe_remote_upstream_for_branch(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    branch_name: &str,
    expected_head_oid: &str,
) -> Result<RemoteUpstreamProbe, AppError> {
    // 1. 先检查 `branch.<name>.remote` 配置，明确排除 `remote = .` 本地跟踪关系
    let remote_key = format!("branch.{branch_name}.remote");
    let cfg_args = [
        OsString::from("config"),
        OsString::from("--get"),
        OsString::from(remote_key),
    ];
    let cfg_out =
        run_readonly_git(runner, binding, &[], &cfg_args, None, READONLY_GIT_TIMEOUT).await?;
    if cfg_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline remote config lookup cancelled",
            None,
            None,
        ));
    }
    if !cfg_out.success {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }
    let remote_val = String::from_utf8_lossy(trim_ascii_bytes(&cfg_out.stdout)).into_owned();
    if remote_val.is_empty() || remote_val == "." {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }

    // 2. 按精确分支全名 `refs/heads/<branch>` 查询其当前提交 OID 与 `%(upstream)`，避免裸 `@{upstream}` 在切分支竞态下串枝
    let full_branch_ref = format!("refs/heads/{branch_name}");
    let ref_args = [
        OsString::from("for-each-ref"),
        OsString::from("--format=%(refname)%00%(objectname)%00%(upstream)"),
        OsString::from(&full_branch_ref),
    ];
    let ref_out =
        run_readonly_git_c_locale(runner, binding, &[], &ref_args, None, READONLY_GIT_TIMEOUT)
            .await?;
    if ref_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline upstream ref lookup cancelled",
            None,
            None,
        ));
    }
    if !ref_out.success {
        return Err(ref_out.to_git_error(
            &format!("git for-each-ref failed for '{full_branch_ref}'"),
            None,
        ));
    }

    let mut matched_branch: Option<(String, String)> = None;
    for raw_line in ref_out.stdout.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|&b| b == 0);
        let (Some(ref_b), Some(oid_b), Some(up_b)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let ref_str = String::from_utf8_lossy(ref_b);
        if ref_str == full_branch_ref {
            let oid_str = String::from_utf8_lossy(trim_ascii_bytes(oid_b)).to_ascii_lowercase();
            let up_str = String::from_utf8_lossy(trim_ascii_bytes(up_b)).into_owned();
            matched_branch = Some((oid_str, up_str));
            break;
        }
    }

    let Some((branch_oid, upstream_ref)) = matched_branch else {
        return Ok(RemoteUpstreamProbe::BranchDrifted);
    };
    if !branch_oid.eq_ignore_ascii_case(expected_head_oid) {
        return Ok(RemoteUpstreamProbe::BranchDrifted);
    }

    // 仅承认 `refs/remotes/...` 下的真实远端跟踪引用（双重拦截本地跟踪分支）
    if upstream_ref.is_empty() || !upstream_ref.starts_with("refs/remotes/") {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }

    // 3. 解析该远端跟踪引用对应的具体提交 OID（若上游分支已被删除 `[gone]` 则返回 NoRemoteUpstream）
    let verify_spec = format!("{upstream_ref}^{{commit}}");
    let up_oid_args = [
        OsString::from("rev-parse"),
        OsString::from("--verify"),
        OsString::from("-q"),
        OsString::from(verify_spec),
    ];
    let up_oid_out = run_readonly_git(
        runner,
        binding,
        &[],
        &up_oid_args,
        None,
        READONLY_GIT_TIMEOUT,
    )
    .await?;
    if up_oid_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline upstream OID lookup cancelled",
            None,
            None,
        ));
    }
    if !up_oid_out.success {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }
    let raw_up_oid = trim_ascii_bytes(&up_oid_out.stdout);
    if !is_valid_oid_bytes(raw_up_oid) {
        return Ok(RemoteUpstreamProbe::NoRemoteUpstream);
    }
    let upstream_oid = std::str::from_utf8(raw_up_oid)
        .expect("ASCII hex OID is valid UTF-8")
        .to_ascii_lowercase();

    Ok(RemoteUpstreamProbe::RemoteUpstream {
        upstream_ref,
        upstream_oid,
    })
}

/// 纯只读探测当前仓库是否允许仅修改提交说明的 Amend（结合实时操作状态、未解决冲突与统一 `can_amend_message_only` 判定）
async fn probe_can_amend_message_only_live(
    runner: &ProcessRunner,
    binding: &GitRepoBinding,
    head_kind: HeadKind,
    head_oid: Option<&str>,
) -> Result<bool, AppError> {
    let git_dir_for_op = binding.git_dir.clone();
    let live_op_kind = tokio::task::spawn_blocking(move || {
        match probe_operation_state_readonly(&git_dir_for_op) {
            Ok((op, _, _)) => Ok(op),
            Err(_) if git_dir_for_op.join("rebase-apply").is_dir() => {
                Ok(RepoOperationKind::Rebasing)
            }
            Err(err) => Err(err),
        }
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining operation state probe for amend baseline: {err}"
        ))
    })??;

    let ls_u_args = [
        OsString::from("ls-files"),
        OsString::from("-u"),
        OsString::from("-z"),
    ];
    let ls_u_out =
        run_readonly_git(runner, binding, &[], &ls_u_args, None, READONLY_GIT_TIMEOUT).await?;
    if ls_u_out.cancelled {
        return Err(AppError::cancelled(
            None,
            "Amend baseline conflict check cancelled",
            None,
            None,
        ));
    }
    if !ls_u_out.success {
        return Err(ls_u_out.to_git_error(
            &format!(
                "git ls-files -u failed in {}",
                binding.worktree_root.display()
            ),
            None,
        ));
    }
    let has_unmerged_conflicts = !ls_u_out.stdout.is_empty();

    let git_dir_for_check = binding.git_dir.clone();
    let head_oid_owned = head_oid.map(ToString::to_string);
    tokio::task::spawn_blocking(move || {
        can_amend_message_only(
            &git_dir_for_check,
            head_kind,
            head_oid_owned.as_deref(),
            live_op_kind,
            has_unmerged_conflicts,
        )
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!("Failed joining amend eligibility check: {err}"))
    })
}

/// 读取 Amend 提交基线元数据（HEAD OID、父节点、提交说明、根/合并标记、上游已推送判定与是否允许仅改说明；Unborn HEAD 返回明确错误）
pub async fn get_amend_baseline(
    handle: &RepoHandle,
    request: AmendBaselineRequest,
) -> Result<AmendBaselineResponse, AppError> {
    get_amend_baseline_with_env(handle, request, EnvFixState::shared()).await
}

/// 使用指定 `EnvFixState` 纯只读获取 Amend 提交基线元数据（P1-12 + P1-16 + P1-17 + P2-05）
pub async fn get_amend_baseline_with_env(
    handle: &RepoHandle,
    request: AmendBaselineRequest,
    env_state: &EnvFixState,
) -> Result<AmendBaselineResponse, AppError> {
    get_amend_baseline_with_env_internal(handle, request, env_state, None).await
}

async fn get_amend_baseline_with_env_internal(
    handle: &RepoHandle,
    request: AmendBaselineRequest,
    env_state: &EnvFixState,
    mid_read_hook: Option<MidReadAttemptHook>,
) -> Result<AmendBaselineResponse, AppError> {
    validate_handle_repo_id(handle, &request.repo_id)?;
    let session_token = handle.session_token();
    verify_active_repo_session(handle, &session_token, "get_amend_baseline")?;

    let runner = ProcessRunner::new(env_state.clone()).with_extra_envs(handle.git_env_overrides());

    for attempt in 0..=MAX_SCAN_CONSISTENCY_RETRIES {
        verify_active_repo_session(handle, &session_token, "get_amend_baseline")?;

        // 0. 同步句柄权威快照，保证返回的 (state_version, index_version) 与实时 HEAD/Index 一致
        let (snapshot, fixed, rebase_apply_non_rebasing) = match handle.refresh_snapshot(None).await
        {
            Ok(snap) => (snap, handle.latest_fixed_index_snapshot(), false),
            Err(err) => {
                // `git am` 或不完整 `rebase-apply/` 时 `probe_operation_state_readonly` 会拒扫，
                // 在 Amend 基线查询中安全降级为基于现有快照返回 `can_amend_message_only = false`
                let git_dir_probe = handle.git_dir().to_path_buf();
                let is_non_rebasing_apply = tokio::task::spawn_blocking(move || {
                    let dir = git_dir_probe.join("rebase-apply");
                    dir.is_dir() && !dir.join("rebasing").is_file()
                })
                .await
                .unwrap_or(false);
                if is_non_rebasing_apply {
                    (
                        handle.latest_snapshot(),
                        handle.latest_fixed_index_snapshot(),
                        true,
                    )
                } else {
                    return Err(err);
                }
            }
        };

        let (live_paths, binding) = verify_live_handle_paths_and_binding(handle).await?;
        let git_dir_before = binding.git_dir.clone();
        let before_index_fp =
            tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_before))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining amend baseline pre-read index fingerprint: {err}"
                    ))
                })??;
        let before_head = probe_head_state_readonly(&runner, &live_paths, &binding, None).await?;
        let before_versions = handle.current_versions();

        if before_versions != (snapshot.state_version, snapshot.index_version)
            || before_head.0 != snapshot.head_kind
            || before_head.1 != snapshot.head_branch
            || before_head.2 != snapshot.head_oid
            || (!rebase_apply_non_rebasing
                && !before_index_fp.content_equals(&fixed.index_fingerprint))
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD, index, or version drifted before reading amend baseline for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let (head_kind, head_branch, head_oid_opt) = before_head.clone();
        if head_kind == HeadKind::Unborn || head_oid_opt.is_none() {
            return Err(AppError::invalid_input(
                "Cannot get amend baseline on an unborn HEAD with no commits",
            ));
        }
        let head_oid = head_oid_opt.expect("checked non-none above");

        let empty_symrefs = BTreeSet::new();
        let meta =
            read_commit_detail_meta_readonly(&runner, &binding, &head_oid, &empty_symrefs).await?;

        // P1-17：复用与 `cli_writer.rs` 一致的 Amend 允许判定（覆盖 CHERRY_PICK_HEAD / REVERT_HEAD / MERGE_HEAD / BISECT_LOG / rebase-* 等）
        let can_amend =
            probe_can_amend_message_only_live(&runner, &binding, head_kind, Some(&head_oid))
                .await?;

        // P2-05：按已绑定的当前分支名探测真实远端上游（排除 remote=. 本地跟踪关系），并检测期间是否漂移
        let before_upstream = if head_kind == HeadKind::Normal {
            match head_branch.as_deref() {
                Some(branch_name) => {
                    probe_remote_upstream_for_branch(&runner, &binding, branch_name, &meta.oid)
                        .await?
                }
                None => RemoteUpstreamProbe::NoRemoteUpstream,
            }
        } else {
            RemoteUpstreamProbe::NoRemoteUpstream
        };

        let (upstream_ref, is_pushed_to_upstream) = match &before_upstream {
            RemoteUpstreamProbe::BranchDrifted => {
                if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    continue;
                }
                return Err(make_stale_state_error(
                    handle,
                    format!(
                        "Branch ref drifted while reading amend baseline for '{}'",
                        handle.repo_id()
                    ),
                ));
            }
            RemoteUpstreamProbe::NoRemoteUpstream => (None, false),
            RemoteUpstreamProbe::RemoteUpstream {
                upstream_ref,
                upstream_oid,
            } => {
                let is_pushed = is_commit_ancestor_readonly(
                    &runner,
                    &binding,
                    &meta.oid,
                    upstream_oid,
                    "Amend baseline ancestor check cancelled",
                )
                .await?;
                (Some(upstream_ref.clone()), is_pushed)
            }
        };

        if let Some(hook) = mid_read_hook.as_ref() {
            let hook_clone = Arc::clone(hook);
            tokio::task::spawn_blocking(move || hook_clone(attempt))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining amend baseline mid-read test hook: {err}"
                    ))
                })?;
        }

        // P1-12：返回前复核会话、路径身份、HEAD、Index 指纹、Amend 允许态、上游状态与句柄版本均未漂移，
        // 严禁返回旧 HEAD 配新上游或旧版本配新 HEAD
        verify_active_repo_session(handle, &session_token, "get_amend_baseline")?;
        let (after_paths, after_binding) = verify_live_handle_paths_and_binding(handle).await?;
        let git_dir_after = after_binding.git_dir.clone();
        let after_index_fp =
            tokio::task::spawn_blocking(move || compute_index_fingerprint(&git_dir_after))
                .await
                .map_err(|err| {
                    AppError::internal_error(format!(
                        "Failed joining amend baseline post-read index fingerprint: {err}"
                    ))
                })??;
        let after_head =
            probe_head_state_readonly(&runner, &after_paths, &after_binding, None).await?;
        let after_versions = handle.current_versions();
        let after_can_amend = probe_can_amend_message_only_live(
            &runner,
            &after_binding,
            after_head.0,
            after_head.2.as_deref(),
        )
        .await?;
        let after_upstream = if after_head.0 == HeadKind::Normal {
            match (after_head.1.as_deref(), after_head.2.as_deref()) {
                (Some(branch_name), Some(oid_str)) => {
                    probe_remote_upstream_for_branch(&runner, &after_binding, branch_name, oid_str)
                        .await?
                }
                _ => RemoteUpstreamProbe::NoRemoteUpstream,
            }
        } else {
            RemoteUpstreamProbe::NoRemoteUpstream
        };

        if after_binding != binding
            || after_head != before_head
            || !after_index_fp.content_equals(&before_index_fp)
            || after_versions != (snapshot.state_version, snapshot.index_version)
            || after_can_amend != can_amend
            || after_upstream != before_upstream
        {
            if attempt < MAX_SCAN_CONSISTENCY_RETRIES {
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            return Err(make_stale_state_error(
                handle,
                format!(
                    "Repository HEAD, upstream, or state drifted concurrently while reading amend baseline for '{}'",
                    handle.repo_id()
                ),
            ));
        }

        let is_root_commit = meta.parent_oids.is_empty();
        let is_merge_commit = meta.parent_oids.len() >= 2;

        return Ok(AmendBaselineResponse {
            repo_id: handle.repo_id().to_string(),
            state_version: snapshot.state_version,
            index_version: snapshot.index_version,
            head_oid: meta.oid,
            parent_oids: meta.parent_oids,
            subject: meta.subject,
            body: meta.body,
            is_root_commit,
            is_merge_commit,
            is_pushed_to_upstream,
            upstream_ref,
            can_amend_message_only: can_amend,
        });
    }

    Err(make_stale_state_error(
        handle,
        format!(
            "Repository state remained unstable while reading amend baseline for '{}'",
            handle.repo_id()
        ),
    ))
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
            commit_oid: None,
            parent_oid: None,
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

        // Commit 基准已于 11A.2 实装：缺少 commit_oid 时必须返回 InvalidInput
        let commit_err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap1, "doc.txt", DiffBasis::Commit, false),
            &env_state,
        ))
        .expect_err("Commit basis without commit_oid must return InvalidInput");
        assert_eq!(commit_err.code, AppErrorCode::InvalidInput);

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

    #[test]
    fn file_diff_p1_07_compound_rename_and_chmod_same_blob_for_text_and_binary() {
        use crate::repo_manager::RepoManager;

        let repo = init_fixture_repo("turret-reader-p107-compound-meta");
        let root = repo.path();

        // 1. 准备文本脚本、二进制文件、以及对照组文件
        write_file_rel(root, "scripts/old_run.sh", b"#!/bin/sh\necho turret\n");
        let bin_blob: &[u8] = &[0x00, 0x01, 0x02, 0xFE, 0xFF, 0x00, b'B', b'I', b'N'];
        write_file_rel(root, "assets/old_data.bin", bin_blob);
        write_file_rel(
            root,
            "scripts/ws_old.sh",
            b"#!/bin/sh\nline1=alpha\nline2=beta\nline3=gamma\nline4=delta\necho hi\n",
        );
        assert_git_ok(
            root,
            &[
                "add",
                "scripts/old_run.sh",
                "assets/old_data.bin",
                "scripts/ws_old.sh",
            ],
        );
        assert_git_ok(root, &["commit", "-m", "seed compound metadata fixtures"]);

        // 2. 同 blob 同时改名 + chmod (100644 -> 100755)：文本脚本与二进制文件
        assert_git_ok(root, &["mv", "scripts/old_run.sh", "scripts/new_run.sh"]);
        assert_git_ok(root, &["update-index", "--chmod=+x", "scripts/new_run.sh"]);

        assert_git_ok(root, &["mv", "assets/old_data.bin", "assets/new_data.bin"]);
        assert_git_ok(root, &["update-index", "--chmod=+x", "assets/new_data.bin"]);

        // 3. 对照组：改名 + chmod + 修改缩进空白（真实 blob 不同且保留高相似度触发 -M，即使 ignore_whitespace=true 也不应误判纯元数据）
        assert_git_ok(root, &["mv", "scripts/ws_old.sh", "scripts/ws_new.sh"]);
        write_file_rel(
            root,
            "scripts/ws_new.sh",
            b"#!/bin/sh\nline1=alpha\nline2=beta\nline3=gamma\nline4=delta\n    echo hi\n",
        );
        assert_git_ok(root, &["add", "scripts/ws_new.sh"]);
        assert_git_ok(root, &["update-index", "--chmod=+x", "scripts/ws_new.sh"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p107 compound meta repo");

        // 校验文本脚本复合纯元数据：RenameOnly + 双侧路径 + 双侧 Mode + 零伪文本 patch
        let text_meta = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "scripts/new_run.sh", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("compound text rename+chmod diff");
        assert_eq!(text_meta.kind, DiffKind::RenameOnly);
        assert_eq!(text_meta.old_path.as_deref(), Some("scripts/old_run.sh"));
        assert_eq!(text_meta.new_path.as_deref(), Some("scripts/new_run.sh"));
        assert_eq!(text_meta.old_mode.as_deref(), Some("100644"));
        assert_eq!(text_meta.new_mode.as_deref(), Some("100755"));
        assert!(text_meta.lines.is_empty());
        assert_eq!(text_meta.hunk_count, 0);
        assert!(text_meta.content_text.is_none());
        assert!(text_meta.image_diff.is_none());

        // 校验二进制文件复合纯元数据：同样是 RenameOnly，绝不误入 DiffKind::Binary
        let bin_meta = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "assets/new_data.bin", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("compound binary rename+chmod diff");
        assert_eq!(bin_meta.kind, DiffKind::RenameOnly);
        assert_eq!(bin_meta.old_path.as_deref(), Some("assets/old_data.bin"));
        assert_eq!(bin_meta.new_path.as_deref(), Some("assets/new_data.bin"));
        assert_eq!(bin_meta.old_mode.as_deref(), Some("100644"));
        assert_eq!(bin_meta.new_mode.as_deref(), Some("100755"));
        assert!(bin_meta.lines.is_empty());
        assert_eq!(bin_meta.hunk_count, 0);
        assert!(bin_meta.content_text.is_none());
        assert!(bin_meta.image_diff.is_none());

        // 校验对照组：内容有空白差异 + 改名 + chmod，在 ignore_whitespace=true 下仍保持 DiffKind::Text
        let ws_mixed = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "scripts/ws_new.sh", DiffBasis::Staged, true),
            &env_state,
        ))
        .expect("mixed rename+chmod+whitespace diff");
        assert_eq!(ws_mixed.kind, DiffKind::Text);
        assert_eq!(ws_mixed.old_path.as_deref(), Some("scripts/ws_old.sh"));
        assert_eq!(ws_mixed.new_path.as_deref(), Some("scripts/ws_new.sh"));
        assert_eq!(ws_mixed.old_mode.as_deref(), Some("100644"));
        assert_eq!(ws_mixed.new_mode.as_deref(), Some("100755"));

        // 校验 unified diff 解析器直接解析含 old mode / new mode + rename from / rename to 的纯元数据补丁
        let raw_compound_patch = concat!(
            "diff --git a/a.sh b/b.sh\n",
            "old mode 100644\n",
            "new mode 100755\n",
            "similarity index 100%\n",
            "rename from a.sh\n",
            "rename to b.sh\n",
        );
        let parsed = parse_single_file_unified_diff(raw_compound_patch.as_bytes(), "b.sh", false);
        assert_eq!(parsed.kind, DiffKind::RenameOnly);
        assert_eq!(parsed.old_path.as_deref(), Some("a.sh"));
        assert_eq!(parsed.new_path.as_deref(), Some("b.sh"));
        assert_eq!(parsed.old_mode.as_deref(), Some("100644"));
        assert_eq!(parsed.new_mode.as_deref(), Some("100755"));
        assert!(parsed.hunks.is_empty());
    }

    #[test]
    fn resolve_image_preview_handle_strict_checks_basis_side_fingerprint_and_version() {
        use crate::repo_manager::RepoManager;

        const MINIMAL_1X1_PNG: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB4, 0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
        ];

        let repo = init_fixture_repo("turret-reader-strict-preview");
        let root = repo.path();
        write_file_rel(root, "img.png", MINIMAL_1X1_PNG);
        assert_git_ok(root, &["add", "img.png"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open strict preview repo");

        let diff = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "img.png", DiffBasis::Staged, false),
            &env_state,
        ))
        .expect("staged image diff");
        let new_side = diff
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("new side");
        let h_str = new_side.preview_handle.as_deref().expect("preview handle");

        let payload = resolve_image_preview_handle_strict(
            h_str,
            &snap.repo_id,
            DiffBasis::Staged,
            snap.state_version,
            snap.index_version,
            "new",
            &new_side.fingerprint,
        )
        .expect("strict resolve must succeed for matching tuple");
        assert_eq!(payload.bytes, MINIMAL_1X1_PNG);
        assert_eq!(payload.mime_type, "image/png");

        let reason_of = |err: AppError| -> Option<String> {
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string)
        };

        assert_eq!(
            reason_of(
                resolve_image_preview_handle_strict(
                    h_str,
                    &snap.repo_id,
                    DiffBasis::Unstaged,
                    snap.state_version,
                    snap.index_version,
                    "new",
                    &new_side.fingerprint,
                )
                .expect_err("wrong basis must fail")
            )
            .as_deref(),
            Some("preview_forbidden_mismatch")
        );
        assert_eq!(
            reason_of(
                resolve_image_preview_handle_strict(
                    h_str,
                    &snap.repo_id,
                    DiffBasis::Staged,
                    snap.state_version,
                    snap.index_version,
                    "old",
                    &new_side.fingerprint,
                )
                .expect_err("wrong side must fail")
            )
            .as_deref(),
            Some("preview_forbidden_mismatch")
        );
        assert_eq!(
            reason_of(
                resolve_image_preview_handle_strict(
                    h_str,
                    &snap.repo_id,
                    DiffBasis::Staged,
                    snap.state_version,
                    snap.index_version,
                    "new",
                    "sha256:bad",
                )
                .expect_err("wrong fingerprint must fail")
            )
            .as_deref(),
            Some("preview_forbidden_mismatch")
        );
        assert_eq!(
            reason_of(
                resolve_image_preview_handle_strict(
                    h_str,
                    &snap.repo_id,
                    DiffBasis::Staged,
                    snap.state_version + 1,
                    snap.index_version,
                    "new",
                    &new_side.fingerprint,
                )
                .expect_err("wrong state_version must fail")
            )
            .as_deref(),
            Some("preview_version_mismatch")
        );
        assert_eq!(
            reason_of(
                resolve_image_preview_handle_strict(
                    "invalid-handle",
                    &snap.repo_id,
                    DiffBasis::Staged,
                    snap.state_version,
                    snap.index_version,
                    "new",
                    &new_side.fingerprint,
                )
                .expect_err("malformed handle must fail")
            )
            .as_deref(),
            Some("invalid_preview_params")
        );

        let _ = release_image_previews_for_repo(&snap.repo_id);
    }

    #[test]
    fn readonly_git_command_explicitly_binds_repo_identity_and_strips_interfering_git_env() {
        let env_state = EnvFixState::new();
        let runner = ProcessRunner::new(env_state);

        let wt = PathBuf::from("/tmp/turret-binding-wt");
        let git_dir = PathBuf::from("/tmp/turret-binding-wt/.git");
        let normal_binding = GitRepoBinding {
            worktree_root: wt.clone(),
            git_dir: git_dir.clone(),
            common_dir: git_dir.clone(),
            is_linked_worktree: false,
        };
        let cmd_normal = build_readonly_git_command(
            &runner,
            &wt,
            Some(&normal_binding),
            &[],
            &[OsString::from("status")],
        );
        let envs_normal: HashMap<OsString, Option<OsString>> = cmd_normal
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            envs_normal.get(OsStr::new("GIT_DIR")),
            Some(&Some(path_for_git_env(&git_dir)))
        );
        assert_eq!(
            envs_normal.get(OsStr::new("GIT_WORK_TREE")),
            Some(&Some(path_for_git_env(&wt)))
        );
        assert_eq!(
            envs_normal.get(OsStr::new("GIT_OPTIONAL_LOCKS")),
            Some(&Some(OsString::from("0")))
        );
        assert_eq!(envs_normal.get(OsStr::new("GIT_COMMON_DIR")), Some(&None));
        assert_eq!(envs_normal.get(OsStr::new("GIT_INDEX_FILE")), Some(&None));
        assert_eq!(
            envs_normal.get(OsStr::new("GIT_OBJECT_DIRECTORY")),
            Some(&None)
        );

        // 关联工作树（common_dir != git_dir）必须显式绑定 GIT_COMMON_DIR
        let common_dir = PathBuf::from("/tmp/turret-binding-main/.git");
        let linked_git_dir = PathBuf::from("/tmp/turret-binding-main/.git/worktrees/wt1");
        let linked_binding = GitRepoBinding {
            worktree_root: wt.clone(),
            git_dir: linked_git_dir.clone(),
            common_dir: common_dir.clone(),
            is_linked_worktree: true,
        };
        let cmd_linked = build_readonly_git_command(
            &runner,
            &wt,
            Some(&linked_binding),
            &[],
            &[OsString::from("status")],
        );
        let envs_linked: HashMap<OsString, Option<OsString>> = cmd_linked
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            envs_linked.get(OsStr::new("GIT_DIR")),
            Some(&Some(path_for_git_env(&linked_git_dir)))
        );
        assert_eq!(
            envs_linked.get(OsStr::new("GIT_WORK_TREE")),
            Some(&Some(path_for_git_env(&wt)))
        );
        assert_eq!(
            envs_linked.get(OsStr::new("GIT_COMMON_DIR")),
            Some(&Some(path_for_git_env(&common_dir)))
        );
    }

    #[test]
    fn fixed_snapshot_read_rejects_mid_read_git_pointer_drift_with_stale_state() {
        use crate::repo_manager::RepoManager;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-10b-p002-fixed-drift");
        let root_a = sandbox.path().join("repo-a");
        let root_b = sandbox.path().join("repo-b");
        let git_store = sandbox.path().join("git-store");
        fs::create_dir_all(&root_a).expect("create repo-a");
        fs::create_dir_all(&root_b).expect("create repo-b");
        fs::create_dir_all(&git_store).expect("create git-store");

        // 初始化仓 A 并将其 .git 目录迁移至独立 gitdir，用 `.git` 指针文件指向仓 A
        assert_git_ok(&root_a, &["init"]);
        assert_git_ok(&root_a, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &root_a,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&root_a, &["config", "--local", "core.autocrlf", "false"]);
        write_file_rel(&root_a, "app.txt", b"base\n");
        assert_git_ok(&root_a, &["add", "app.txt"]);
        assert_git_ok(&root_a, &["commit", "-m", "init repo-a"]);

        let real_git_a = git_store.join("repo-a.git");
        fs::rename(root_a.join(".git"), &real_git_a).expect("move repo-a .git");
        let pointer_a = format!("gitdir: {}\n", real_git_a.display());
        fs::write(root_a.join(".git"), &pointer_a).expect("write repo-a .git pointer");

        // 制造同时包含 Staged 与 Unstaged 的变更
        write_file_rel(&root_a, "app.txt", b"base\nstaged-change\n");
        assert_git_ok(&root_a, &["add", "app.txt"]);
        write_file_rel(
            &root_a,
            "app.txt",
            b"base\nstaged-change\nunstaged-change\n",
        );

        // 初始化独立仓 B 作为漂移目标
        assert_git_ok(&root_b, &["init"]);
        assert_git_ok(&root_b, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &root_b,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        write_file_rel(&root_b, "other.txt", b"repo-b\n");
        assert_git_ok(&root_b, &["add", "other.txt"]);
        assert_git_ok(&root_b, &["commit", "-m", "init repo-b"]);
        let real_git_b = root_b.join(".git");
        let pointer_b = format!("gitdir: {}\n", real_git_b.display());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, _snap) =
            block_on(manager.open_repo_handle(&root_a, None)).expect("open repo-a handle");
        let fixed = handle.latest_fixed_index_snapshot();

        // 1. Staged 固定快照路径：最后一次异步读取完成后、返回前 `.git` 指针被切向仓 B -> 立即拒绝并返回 StaleState
        let dot_git_for_staged = root_a.join(".git");
        let pointer_b_for_staged = pointer_b.clone();
        let staged_err = block_on(read_raw_diff_for_fixed_snapshot_internal(
            &fixed,
            RawDiffBasis::Staged,
            Some("app.txt"),
            &env_state,
            None,
            None,
            Some(Box::new(move || {
                fs::write(&dot_git_for_staged, &pointer_b_for_staged)
                    .expect("tamper .git pointer during staged fixed read");
            })),
        ))
        .expect_err("mid-read .git drift during staged fixed snapshot read must fail");
        assert_eq!(staged_err.code, AppErrorCode::StaleState);
        assert_eq!(staged_err.latest_index_version, Some(fixed.index_version));

        // 恢复仓 A `.git` 指针后再测 Unstaged 路径
        fs::write(root_a.join(".git"), &pointer_a).expect("restore repo-a .git pointer");
        let dot_git_for_unstaged = root_a.join(".git");
        let pointer_b_for_unstaged = pointer_b.clone();
        let unstaged_err = block_on(read_raw_diff_for_fixed_snapshot_internal(
            &fixed,
            RawDiffBasis::Unstaged,
            Some("app.txt"),
            &env_state,
            None,
            None,
            Some(Box::new(move || {
                fs::write(&dot_git_for_unstaged, &pointer_b_for_unstaged)
                    .expect("tamper .git pointer during unstaged fixed read");
            })),
        ))
        .expect_err("mid-read .git drift during unstaged fixed snapshot read must fail");
        assert_eq!(unstaged_err.code, AppErrorCode::StaleState);
        assert_eq!(unstaged_err.latest_index_version, Some(fixed.index_version));
    }

    #[test]
    fn read_file_diff_cache_hit_rejects_git_pointer_drift_with_stale_state() {
        use crate::repo_manager::RepoManager;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-10b-p002-diff-cache-drift");
        let root_a = sandbox.path().join("repo-a");
        let root_b = sandbox.path().join("repo-b");
        let git_store = sandbox.path().join("git-store");
        fs::create_dir_all(&root_a).expect("create repo-a");
        fs::create_dir_all(&root_b).expect("create repo-b");
        fs::create_dir_all(&git_store).expect("create git-store");

        assert_git_ok(&root_a, &["init"]);
        assert_git_ok(&root_a, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &root_a,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&root_a, &["config", "--local", "core.autocrlf", "false"]);
        write_file_rel(&root_a, "notes.txt", b"v1\n");
        assert_git_ok(&root_a, &["add", "notes.txt"]);
        assert_git_ok(&root_a, &["commit", "-m", "init repo-a"]);

        let real_git_a = git_store.join("repo-a.git");
        fs::rename(root_a.join(".git"), &real_git_a).expect("move repo-a .git");
        fs::write(
            root_a.join(".git"),
            format!("gitdir: {}\n", real_git_a.display()),
        )
        .expect("write repo-a .git pointer");
        write_file_rel(&root_a, "notes.txt", b"v1\nv2\n");

        assert_git_ok(&root_b, &["init"]);
        assert_git_ok(&root_b, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &root_b,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        write_file_rel(&root_b, "notes.txt", b"other\n");
        assert_git_ok(&root_b, &["add", "notes.txt"]);
        assert_git_ok(&root_b, &["commit", "-m", "init repo-b"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(&root_a, None)).expect("open repo-a");

        // 首次读取写入 Diff 会话缓存
        let first = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "notes.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("initial diff read must succeed");
        assert_eq!(first.kind, DiffKind::Text);

        // 将工作区 `.git` 指针漂移到仓 B 后再次读取，绝不得复用旧缓存返回数据
        fs::write(
            root_a.join(".git"),
            format!("gitdir: {}\n", root_b.join(".git").display()),
        )
        .expect("drift .git pointer to repo-b");

        let drifted_err = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "notes.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect_err("cached diff read after .git drift must return StaleState");
        assert_eq!(drifted_err.code, AppErrorCode::StaleState);
        assert_eq!(drifted_err.latest_state_version, Some(snap.state_version));
        assert_eq!(drifted_err.latest_index_version, Some(snap.index_version));
    }

    fn build_png_with_chunks(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        for (chunk_type, payload) in chunks {
            let len = u32::try_from(payload.len()).expect("png chunk len fits u32");
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(*chunk_type);
            out.extend_from_slice(payload);
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        }
        out
    }

    fn make_ihdr_payload(width: u32, height: u32) -> [u8; 13] {
        let mut payload = [0u8; 13];
        payload[0..4].copy_from_slice(&width.to_be_bytes());
        payload[4..8].copy_from_slice(&height.to_be_bytes());
        payload[8] = 8; // bit depth
        payload[9] = 6; // RGBA
        payload[10] = 0; // compression
        payload[11] = 0; // filter
        payload[12] = 0; // interlace
        payload
    }

    fn create_test_dir_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
        if platform::current_platform() == PlatformTarget::Windows {
            let status = Command::new("cmd")
                .args(["/C", "mklink", "/D"])
                .arg(link_path)
                .arg(target)
                .status()
                .map_err(|err| format!("spawn cmd mklink failed: {err}"))?;
            if !status.success() {
                return Err(format!("mklink /D failed with status: {status}"));
            }
        } else {
            let status = Command::new("ln")
                .args(["-s"])
                .arg(target)
                .arg(link_path)
                .status()
                .map_err(|err| format!("spawn ln -s failed: {err}"))?;
            if !status.success() {
                return Err(format!("ln -s failed with status: {status}"));
            }
        }
        Ok(())
    }

    #[test]
    fn parse_png_dimensions_requires_first_ihdr_and_non_empty_idat_before_iend() {
        use crate::repo_manager::RepoManager;

        let ihdr_buf = make_ihdr_payload(4, 3);
        let ihdr: &[u8] = &ihdr_buf;
        let empty: &[u8] = &[];
        let idat_bytes: &[u8] = &[0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01];
        let idat_tail: &[u8] = &[0x01, 0x00];
        let text_bytes: &[u8] = b"k\0v";

        // 1. 合法 PNG（首块 IHDR + 非空 IDAT + IEND）以及连续多块 IDAT（含 0 字节 + 非空）应通过
        let valid_single =
            build_png_with_chunks(&[(b"IHDR", ihdr), (b"IDAT", idat_bytes), (b"IEND", empty)]);
        assert_eq!(parse_png_dimensions(&valid_single, false), Ok((4, 3)));

        let valid_multi_idat = build_png_with_chunks(&[
            (b"IHDR", ihdr),
            (b"IDAT", empty),
            (b"IDAT", idat_bytes),
            (b"IDAT", idat_tail),
            (b"IEND", empty),
        ]);
        assert_eq!(parse_png_dimensions(&valid_multi_idat, false), Ok((4, 3)));

        // 前缀探测模式（>10 MiB 截断前 64 KiB）只需完整签名与 IHDR 元信息
        assert_eq!(parse_png_dimensions(&valid_single[..29], true), Ok((4, 3)));

        // 2. 缺失 IDAT 的空壳 PNG（仅 IHDR + IEND）必须拒绝
        let shell_no_idat = build_png_with_chunks(&[(b"IHDR", ihdr), (b"IEND", empty)]);
        let no_idat_err = parse_png_dimensions(&shell_no_idat, false)
            .expect_err("PNG missing IDAT must be rejected");
        assert!(
            no_idat_err.contains("missing IDAT"),
            "unexpected error: {no_idat_err}"
        );

        // 3. 仅含 0 长度 IDAT 的空壳 PNG 必须拒绝
        let shell_zero_idat =
            build_png_with_chunks(&[(b"IHDR", ihdr), (b"IDAT", empty), (b"IEND", empty)]);
        let zero_idat_err = parse_png_dimensions(&shell_zero_idat, false)
            .expect_err("PNG with only zero-length IDAT must be rejected");
        assert!(
            zero_idat_err.contains("empty zero-length IDAT"),
            "unexpected error: {zero_idat_err}"
        );

        let shell_two_zero_idat = build_png_with_chunks(&[
            (b"IHDR", ihdr),
            (b"IDAT", empty),
            (b"IDAT", empty),
            (b"IEND", empty),
        ]);
        assert!(parse_png_dimensions(&shell_two_zero_idat, false).is_err());

        // 4. IDAT 位于 IEND 之后必须拒绝
        let idat_after_iend =
            build_png_with_chunks(&[(b"IHDR", ihdr), (b"IEND", empty), (b"IDAT", idat_bytes)]);
        assert!(parse_png_dimensions(&idat_after_iend, false).is_err());

        // 5. 非 IHDR 位于首个 chunk（例如 tEXt 在前）必须拒绝
        let text_before_ihdr = build_png_with_chunks(&[
            (b"tEXt", text_bytes),
            (b"IHDR", ihdr),
            (b"IDAT", idat_bytes),
            (b"IEND", empty),
        ]);
        assert!(parse_png_dimensions(&text_before_ihdr, false).is_err());

        // 6. 重复 IHDR 必须拒绝
        let dup_ihdr = build_png_with_chunks(&[
            (b"IHDR", ihdr),
            (b"IHDR", ihdr),
            (b"IDAT", idat_bytes),
            (b"IEND", empty),
        ]);
        let dup_err = parse_png_dimensions(&dup_ihdr, false)
            .expect_err("duplicate IHDR chunk must be rejected");
        assert!(
            dup_err.contains("duplicate PNG IHDR"),
            "unexpected error: {dup_err}"
        );

        // 7. 非连续 IDAT（中间夹杂其他 chunk）必须拒绝
        let split_idat = build_png_with_chunks(&[
            (b"IHDR", ihdr),
            (b"IDAT", idat_bytes),
            (b"tEXt", text_bytes),
            (b"IDAT", idat_bytes),
            (b"IEND", empty),
        ]);
        let split_err = parse_png_dimensions(&split_idat, false)
            .expect_err("non-consecutive IDAT chunks must be rejected");
        assert!(
            split_err.contains("non-consecutive"),
            "unexpected error: {split_err}"
        );

        // 8. 端到端通过 read_file_diff_with_env 验证空壳 PNG 绝不签发预览句柄且返回 Corrupted 诊断
        let repo = init_fixture_repo("turret-reader-p013-shell-png");
        let root = repo.path();
        write_file_rel(root, "shell_no_idat.png", &shell_no_idat);
        write_file_rel(root, "shell_zero_idat.png", &shell_zero_idat);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open shell png repo");

        for fname in ["shell_no_idat.png", "shell_zero_idat.png"] {
            let diff = block_on(read_file_diff_with_env(
                &handle,
                make_diff_request(&snap, fname, DiffBasis::Unstaged, false),
                &env_state,
            ))
            .expect("shell PNG must return controlled corrupted diff response");
            assert_eq!(diff.kind, DiffKind::Image);
            let side = diff
                .image_diff
                .as_ref()
                .and_then(|m| m.new_side.as_ref())
                .expect("shell PNG new_side metadata");
            assert!(
                side.preview_handle.is_none(),
                "shell PNG '{fname}' must never be issued a preview handle"
            );
            assert_eq!(side.width, 0);
            assert_eq!(side.height, 0);
            assert!(
                diff.content_text
                    .as_deref()
                    .unwrap_or("")
                    .contains("Corrupted 'png'"),
                "shell PNG '{fname}' must report Corrupted png diagnostic, got: {:?}",
                diff.content_text
            );
        }
    }

    #[test]
    fn fixed_snapshot_and_diff_reject_double_drift_and_common_dir_drift_using_frozen_identity() {
        use crate::repo_manager::RepoManager;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p101-double-drift");
        let slot_path = sandbox.path().join("slot");
        let moved_a = sandbox.path().join("repo-a-moved");
        let repo_b = sandbox.path().join("repo-b");
        fs::create_dir_all(&slot_path).expect("create slot repo-a");
        fs::create_dir_all(&repo_b).expect("create repo-b");

        // 初始化仓 A（在 slot 路径下）并制造 Staged 与 Unstaged 变更
        assert_git_ok(&slot_path, &["init"]);
        assert_git_ok(
            &slot_path,
            &["config", "--local", "user.name", "Turret Test"],
        );
        assert_git_ok(
            &slot_path,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&slot_path, &["config", "--local", "core.autocrlf", "false"]);
        write_file_rel(&slot_path, "item.txt", b"a-base\n");
        assert_git_ok(&slot_path, &["add", "item.txt"]);
        assert_git_ok(&slot_path, &["commit", "-m", "init a"]);
        write_file_rel(&slot_path, "item.txt", b"a-base\na-staged\n");
        assert_git_ok(&slot_path, &["add", "item.txt"]);
        write_file_rel(&slot_path, "item.txt", b"a-base\na-staged\na-unstaged\n");

        // 初始化独立仓 B
        assert_git_ok(&repo_b, &["init"]);
        assert_git_ok(&repo_b, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &repo_b,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        write_file_rel(&repo_b, "item.txt", b"b-base\n");
        assert_git_ok(&repo_b, &["add", "item.txt"]);
        assert_git_ok(&repo_b, &["commit", "-m", "init b"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle_a, snap_a) =
            block_on(manager.open_repo_handle(&slot_path, None)).expect("open repo-a at slot");
        let fixed_a = handle_a.latest_fixed_index_snapshot();
        assert_eq!(
            fixed_a.frozen_canonical_identity(),
            (
                handle_a.worktree_root(),
                handle_a.git_dir(),
                handle_a.common_dir(),
                handle_a.is_linked_worktree(),
            )
        );

        // 1. 双漂移测试：将原工作区目录移走并在原路径建立指向 repo-b 的目录符号链接；
        //    若预期路径被重新 canonicalize 会造成双漂移漏检，冻结预期身份必须精准返回 StaleState
        fs::rename(&slot_path, &moved_a).expect("move slot repo-a away");
        let swapped = create_test_dir_symlink(&repo_b, &slot_path).is_ok();
        if platform::current_platform() != PlatformTarget::Windows {
            assert!(swapped, "POSIX directory symlink swap must succeed");
        }
        if swapped {
            let fixed_staged_err = block_on(read_raw_diff_for_fixed_snapshot(
                &fixed_a,
                RawDiffBasis::Staged,
                Some("item.txt"),
                &env_state,
                None,
            ))
            .expect_err("double-drift symlink swap must be rejected on staged fixed diff");
            assert_eq!(fixed_staged_err.code, AppErrorCode::StaleState);

            let fixed_unstaged_err = block_on(read_raw_diff_for_fixed_snapshot(
                &fixed_a,
                RawDiffBasis::Unstaged,
                Some("item.txt"),
                &env_state,
                None,
            ))
            .expect_err("double-drift symlink swap must be rejected on unstaged fixed diff");
            assert_eq!(fixed_unstaged_err.code, AppErrorCode::StaleState);

            let handle_fixed_err = block_on(read_raw_diff_for_handle_fixed_snapshot(
                &handle_a,
                &fixed_a,
                RawDiffBasis::Staged,
                Some("item.txt"),
                &env_state,
                None,
            ))
            .expect_err("double-drift symlink swap must be rejected on handle fixed diff");
            assert_eq!(handle_fixed_err.code, AppErrorCode::StaleState);

            let file_diff_err = block_on(read_file_diff_with_env(
                &handle_a,
                make_diff_request(&snap_a, "item.txt", DiffBasis::Unstaged, false),
                &env_state,
            ))
            .expect_err("double-drift symlink swap must be rejected on read_file_diff");
            assert_eq!(file_diff_err.code, AppErrorCode::StaleState);
        }

        // 2. 关联工作树 common_dir 漂移测试（全平台无符号链接特权依赖）：
        //    保持 worktree_root 与 git_dir 路径不变，仅篡改 linked worktree 的 commondir 指向仓 B 的 `.git`
        let linked_wt = sandbox.path().join("linked-wt");
        let linked_wt_str = linked_wt.to_string_lossy().into_owned();
        assert_git_ok(
            &moved_a,
            &["worktree", "add", "-b", "wt-drift", &linked_wt_str, "HEAD"],
        );
        write_file_rel(&linked_wt, "item.txt", b"a-base\nlinked-change\n");

        let (wt_handle, wt_snap) =
            block_on(manager.open_repo_handle(&linked_wt, None)).expect("open linked worktree");
        let wt_fixed = wt_handle.latest_fixed_index_snapshot();
        assert!(wt_handle.is_linked_worktree());
        assert!(wt_fixed.is_linked_worktree);
        assert_ne!(wt_fixed.common_dir_path, wt_fixed.git_dir_path);

        // 篡改 linked worktree 对应 git_dir 中的 commondir 文件指向 repo_b/.git
        let commondir_file = wt_handle.git_dir().join("commondir");
        fs::write(
            &commondir_file,
            format!("{}\n", repo_b.join(".git").display()),
        )
        .expect("tamper linked worktree commondir");

        let wt_fixed_err = block_on(read_raw_diff_for_fixed_snapshot(
            &wt_fixed,
            RawDiffBasis::Unstaged,
            Some("item.txt"),
            &env_state,
            None,
        ))
        .expect_err("common_dir drift must be rejected on fixed snapshot read");
        assert_eq!(wt_fixed_err.code, AppErrorCode::StaleState);

        let wt_diff_err = block_on(read_file_diff_with_env(
            &wt_handle,
            make_diff_request(&wt_snap, "item.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect_err("common_dir drift must be rejected on read_file_diff");
        assert_eq!(wt_diff_err.code, AppErrorCode::StaleState);
    }

    #[test]
    fn read_file_diff_verifies_live_identity_after_last_async_read() {
        use crate::repo_manager::RepoManager;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p101-post-async-check");
        let root_a = sandbox.path().join("repo-a");
        let root_b = sandbox.path().join("repo-b");
        let git_store = sandbox.path().join("git-store");
        fs::create_dir_all(&root_a).expect("create repo-a");
        fs::create_dir_all(&root_b).expect("create repo-b");
        fs::create_dir_all(&git_store).expect("create git-store");

        assert_git_ok(&root_a, &["init"]);
        assert_git_ok(&root_a, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &root_a,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&root_a, &["config", "--local", "core.autocrlf", "false"]);
        write_file_rel(&root_a, "doc.txt", b"v1\n");
        assert_git_ok(&root_a, &["add", "doc.txt"]);
        assert_git_ok(&root_a, &["commit", "-m", "init a"]);

        let real_git_a = git_store.join("repo-a.git");
        fs::rename(root_a.join(".git"), &real_git_a).expect("move repo-a .git");
        let pointer_a = format!("gitdir: {}\n", real_git_a.display());
        fs::write(root_a.join(".git"), &pointer_a).expect("write repo-a pointer");

        write_file_rel(&root_a, "doc.txt", b"v1\nv2-staged\n");
        assert_git_ok(&root_a, &["add", "doc.txt"]);
        write_file_rel(&root_a, "doc.txt", b"v1\nv2-staged\nv3-unstaged\n");

        assert_git_ok(&root_b, &["init"]);
        assert_git_ok(&root_b, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &root_b,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        write_file_rel(&root_b, "doc.txt", b"b\n");
        assert_git_ok(&root_b, &["add", "doc.txt"]);
        assert_git_ok(&root_b, &["commit", "-m", "init b"]);
        let pointer_b = format!("gitdir: {}\n", root_b.join(".git").display());

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(&root_a, None)).expect("open repo-a");

        // 1. Staged 缓存未命中路径：在最后一次异步探针（probe_head_state_readonly + probe_live_staged_index_entries）
        //    完成后、返回前触发 `.git` 漂移 -> 必须被最终实时复核拦截并返回 StaleState
        let dot_git_staged = root_a.join(".git");
        let pointer_b_staged = pointer_b.clone();
        let staged_err = block_on(read_file_diff_with_env_internal(
            &handle,
            make_diff_request(&snap, "doc.txt", DiffBasis::Staged, false),
            &env_state,
            Some(Box::new(move || {
                fs::write(&dot_git_staged, &pointer_b_staged)
                    .expect("drift .git pointer after last async read in staged diff");
            })),
        ))
        .expect_err("drift after final async read in staged read_file_diff must fail");
        assert_eq!(staged_err.code, AppErrorCode::StaleState);
        assert_eq!(staged_err.latest_state_version, Some(snap.state_version));
        assert_eq!(staged_err.latest_index_version, Some(snap.index_version));

        // 2. Unstaged 缓存未命中路径：同上，在最后一次异步读取完成后漂移必须返回 StaleState
        fs::write(root_a.join(".git"), &pointer_a).expect("restore repo-a pointer");
        let dot_git_unstaged = root_a.join(".git");
        let pointer_b_unstaged = pointer_b.clone();
        let unstaged_err = block_on(read_file_diff_with_env_internal(
            &handle,
            make_diff_request(&snap, "doc.txt", DiffBasis::Unstaged, false),
            &env_state,
            Some(Box::new(move || {
                fs::write(&dot_git_unstaged, &pointer_b_unstaged)
                    .expect("drift .git pointer after last async read in unstaged diff");
            })),
        ))
        .expect_err("drift after final async read in unstaged read_file_diff must fail");
        assert_eq!(unstaged_err.code, AppErrorCode::StaleState);

        // 3. 恢复后首次正常读取写缓存，随后在缓存命中路径返回前漂移 -> 同样必须返回 StaleState
        fs::write(root_a.join(".git"), &pointer_a).expect("restore repo-a pointer");
        let cached_ok = block_on(read_file_diff_with_env(
            &handle,
            make_diff_request(&snap, "doc.txt", DiffBasis::Unstaged, false),
            &env_state,
        ))
        .expect("populate diff cache");
        assert_eq!(cached_ok.kind, DiffKind::Text);

        let dot_git_cached = root_a.join(".git");
        let cached_err = block_on(read_file_diff_with_env_internal(
            &handle,
            make_diff_request(&snap, "doc.txt", DiffBasis::Unstaged, false),
            &env_state,
            Some(Box::new(move || {
                fs::write(&dot_git_cached, &pointer_b)
                    .expect("drift .git pointer right before cached return check");
            })),
        ))
        .expect_err("drift before cached return check must fail with StaleState");
        assert_eq!(cached_err.code, AppErrorCode::StaleState);
    }

    /// 辅助：将测试仓库初始化为显式 `refs/heads/main` 默认分支，避免受宿主 `init.defaultBranch` 影响
    fn init_main_branch_fixture_repo(prefix: &str) -> ExclusiveTempDir {
        let dir = init_fixture_repo(prefix);
        assert_git_ok(dir.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        dir
    }

    #[test]
    fn list_refs_reads_hierarchy_ahead_behind_diverged_fetch_head_unborn_and_detached() {
        use crate::repo_manager::RepoManager;

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());

        // 1. Unborn 空仓库：返回 unborn head_ref、head_oid=None、空分支/标签表、无 FETCH_HEAD，并准确反映工作区脏态
        let unborn_repo = init_main_branch_fixture_repo("turret-reader-11a2-refs-unborn");
        let (unborn_handle, _) =
            block_on(manager.open_repo_handle(unborn_repo.path(), None)).expect("open unborn repo");
        let unborn_refs = block_on(list_refs_with_env(
            &unborn_handle,
            ListRefsRequest {
                repo_id: unborn_handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("list_refs on unborn repo");
        assert_eq!(unborn_refs.head_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(unborn_refs.head_oid, None);
        assert!(!unborn_refs.dirty);
        assert_eq!(unborn_refs.last_fetch_timestamp_ms, None);
        assert!(unborn_refs.local_branches.is_empty());
        assert!(unborn_refs.remote_branches.is_empty());
        assert!(unborn_refs.tags.is_empty());

        write_file_rel(unborn_repo.path(), "draft.txt", b"dirty worktree\n");
        let unborn_dirty_refs = block_on(list_refs_with_env(
            &unborn_handle,
            ListRefsRequest {
                repo_id: unborn_handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("list_refs on dirty unborn repo");
        assert!(unborn_dirty_refs.dirty);

        // 2. 带裸远端的多层级分支（synced / ahead / diverged / 无上游）、轻量与附注标签、FETCH_HEAD 时间与 Detached HEAD
        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-11a2-refs-full");
        let bare_dir = sandbox.path().join("remote.git");
        let local_a = sandbox.path().join("local-a");
        let local_b = sandbox.path().join("local-b");
        fs::create_dir_all(&bare_dir).expect("create bare remote dir");
        fs::create_dir_all(&local_a).expect("create local-a dir");
        fs::create_dir_all(&local_b).expect("create local-b dir");

        assert_git_ok(&bare_dir, &["init", "--bare"]);
        assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let bare_str = bare_dir.to_string_lossy().into_owned();

        assert_git_ok(&local_a, &["init"]);
        assert_git_ok(&local_a, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_git_ok(&local_a, &["config", "--local", "user.name", "Turret Test"]);
        assert_git_ok(
            &local_a,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&local_a, &["config", "--local", "core.autocrlf", "false"]);
        assert_git_ok(&local_a, &["remote", "add", "origin", &bare_str]);

        write_file_rel(&local_a, "README.md", b"# Turret Refs\n");
        assert_git_ok(&local_a, &["add", "README.md"]);
        assert_git_ok(&local_a, &["commit", "-m", "root commit"]);
        let root_oid = assert_git_ok(&local_a, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        assert_git_ok(&local_a, &["push", "-u", "origin", "main"]);

        // 轻量标签与附注标签均指向 root_oid
        assert_git_ok(&local_a, &["tag", "v1.0.0"]);
        assert_git_ok(
            &local_a,
            &["tag", "-a", "v1.1.0", "-m", "annotated release tag"],
        );

        // 领先分支 `feat/ui/ahead`（领先上游 2 个提交）
        assert_git_ok(&local_a, &["checkout", "-b", "feat/ui/ahead"]);
        assert_git_ok(&local_a, &["push", "-u", "origin", "feat/ui/ahead"]);
        write_file_rel(&local_a, "ahead1.txt", b"ahead 1\n");
        assert_git_ok(&local_a, &["add", "ahead1.txt"]);
        assert_git_ok(&local_a, &["commit", "-m", "ahead commit 1"]);
        write_file_rel(&local_a, "ahead2.txt", b"ahead 2\n");
        assert_git_ok(&local_a, &["add", "ahead2.txt"]);
        assert_git_ok(&local_a, &["commit", "-m", "ahead commit 2"]);

        // 分叉分支 `feat/sync/diverged`（本地领先 2、远端领先 1 -> diverged=true）
        assert_git_ok(&local_a, &["checkout", "-b", "feat/sync/diverged", "main"]);
        assert_git_ok(&local_a, &["push", "-u", "origin", "feat/sync/diverged"]);

        // 另一本地副本向远端推送 1 个提交制造 behind=1
        assert_git_ok(&local_b, &["init"]);
        assert_git_ok(&local_b, &["config", "--local", "user.name", "Remote Peer"]);
        assert_git_ok(
            &local_b,
            &["config", "--local", "user.email", "peer@turret.local"],
        );
        assert_git_ok(&local_b, &["remote", "add", "origin", &bare_str]);
        assert_git_ok(&local_b, &["fetch", "origin"]);
        assert_git_ok(
            &local_b,
            &[
                "checkout",
                "-b",
                "feat/sync/diverged",
                "origin/feat/sync/diverged",
            ],
        );
        write_file_rel(&local_b, "peer.txt", b"remote peer commit\n");
        assert_git_ok(&local_b, &["add", "peer.txt"]);
        assert_git_ok(&local_b, &["commit", "-m", "remote peer commit"]);
        assert_git_ok(&local_b, &["push", "origin", "feat/sync/diverged"]);

        // local_a 在 `feat/sync/diverged` 本地推进 2 个提交，再执行 fetch 生成 FETCH_HEAD
        write_file_rel(&local_a, "div1.txt", b"div 1\n");
        assert_git_ok(&local_a, &["add", "div1.txt"]);
        assert_git_ok(&local_a, &["commit", "-m", "diverged local 1"]);
        write_file_rel(&local_a, "div2.txt", b"div 2\n");
        assert_git_ok(&local_a, &["add", "div2.txt"]);
        assert_git_ok(&local_a, &["commit", "-m", "diverged local 2"]);

        // 无上游本地分支 `local/no-upstream`
        assert_git_ok(&local_a, &["checkout", "-b", "local/no-upstream", "main"]);
        assert_git_ok(&local_a, &["checkout", "main"]);
        assert_git_ok(&local_a, &["fetch", "origin"]);

        let (handle_a, _) =
            block_on(manager.open_repo_handle(&local_a, None)).expect("open local-a");
        let refs = block_on(list_refs_with_env(
            &handle_a,
            ListRefsRequest {
                repo_id: handle_a.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("list_refs on full repo");

        assert_eq!(refs.head_ref.as_deref(), Some("refs/heads/main"));
        assert_eq!(refs.head_oid.as_deref(), Some(root_oid.as_str()));
        assert!(!refs.dirty);
        assert!(
            refs.last_fetch_timestamp_ms.is_some_and(|ms| ms > 0),
            "FETCH_HEAD timestamp must be populated after fetch"
        );

        let find_local = |short: &str| {
            refs.local_branches
                .iter()
                .find(|b| b.short_name == short)
                .unwrap_or_else(|| panic!("missing local branch '{short}'"))
        };

        let main_ref = find_local("main");
        assert_eq!(main_ref.full_name, "refs/heads/main");
        assert_eq!(main_ref.kind, RefKind::LocalBranch);
        assert!(main_ref.is_head);
        assert_eq!(
            main_ref.upstream_full_name.as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert_eq!(
            main_ref.ahead_behind,
            Some(RefAheadBehind {
                ahead: 0,
                behind: 0,
                diverged: false,
            })
        );

        let ahead_ref = find_local("feat/ui/ahead");
        assert!(!ahead_ref.is_head);
        assert_eq!(
            ahead_ref.ahead_behind,
            Some(RefAheadBehind {
                ahead: 2,
                behind: 0,
                diverged: false,
            })
        );

        let diverged_ref = find_local("feat/sync/diverged");
        assert!(!diverged_ref.is_head);
        assert_eq!(
            diverged_ref.ahead_behind,
            Some(RefAheadBehind {
                ahead: 2,
                behind: 1,
                diverged: true,
            })
        );

        let no_up_ref = find_local("local/no-upstream");
        assert_eq!(no_up_ref.upstream_full_name, None);
        assert_eq!(no_up_ref.ahead_behind, None);

        // 远端分支校验（层级路径与 remote_name，且不含 origin/HEAD）
        assert!(
            !refs
                .remote_branches
                .iter()
                .any(|r| r.short_name.ends_with("/HEAD")),
            "remote symbolic HEAD ref must be excluded"
        );
        let remote_div = refs
            .remote_branches
            .iter()
            .find(|r| r.short_name == "origin/feat/sync/diverged")
            .expect("origin/feat/sync/diverged must exist");
        assert_eq!(remote_div.kind, RefKind::RemoteBranch);
        assert_eq!(remote_div.remote_name.as_deref(), Some("origin"));

        // 轻量与附注标签的 target_oid 均解析为对应 commit OID
        let light_tag = refs
            .tags
            .iter()
            .find(|t| t.short_name == "v1.0.0")
            .expect("lightweight tag v1.0.0");
        assert_eq!(light_tag.kind, RefKind::Tag);
        assert_eq!(light_tag.target_oid, root_oid);
        let annotated_tag = refs
            .tags
            .iter()
            .find(|t| t.short_name == "v1.1.0")
            .expect("annotated tag v1.1.0");
        assert_eq!(annotated_tag.target_oid, root_oid);

        // 3. Detached HEAD：head_ref 为 None，head_oid 非空，所有本地分支 is_head == false
        assert_git_ok(&local_a, &["checkout", "--detach", &root_oid]);
        let detached_refs = block_on(list_refs_with_env(
            &handle_a,
            ListRefsRequest {
                repo_id: handle_a.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("list_refs on detached HEAD");
        assert_eq!(detached_refs.head_ref, None);
        assert_eq!(detached_refs.head_oid.as_deref(), Some(root_oid.as_str()));
        assert!(detached_refs.local_branches.iter().all(|b| !b.is_head));
    }

    #[test]
    fn list_history_paginates_continuously_with_equal_timestamps_refs_merges_root_and_unborn() {
        use crate::ipc::MAX_HISTORY_PAGE_LIMIT;
        use crate::repo_manager::RepoManager;

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());

        // 1. Unborn 空仓库返回空页而非崩坏
        let unborn_repo = init_main_branch_fixture_repo("turret-reader-11a2-hist-unborn");
        let (unborn_handle, _) =
            block_on(manager.open_repo_handle(unborn_repo.path(), None)).expect("open unborn repo");
        for ref_name in [
            None,
            Some("HEAD".to_string()),
            Some("refs/heads/main".to_string()),
        ] {
            let page = block_on(list_history_with_env(
                &unborn_handle,
                CommitHistoryRequest {
                    repo_id: unborn_handle.repo_id().to_string(),
                    ref_name: ref_name.clone(),
                    cursor: None,
                    limit: 20,
                    request_id: "hist-unborn".to_string(),
                },
                &env_state,
            ))
            .expect("unborn history must return empty page");
            assert!(page.entries.is_empty());
            assert_eq!(page.next_cursor, None);
            assert!(!page.has_more);
            assert_eq!(page.ref_name, ref_name);
        }

        // 2. 构造含同时间戳、根提交、侧枝提交与合并提交的历史图
        let repo = init_main_branch_fixture_repo("turret-reader-11a2-hist-pages");
        let root = repo.path();

        write_file_rel(root, "base.txt", b"root\n");
        assert_git_ok(root, &["add", "base.txt"]);
        assert_git_ok(root, &["commit", "-m", "c0: root commit"]);
        assert_git_ok(root, &["tag", "v0.1.0"]);

        write_file_rel(root, "main1.txt", b"m1\n");
        assert_git_ok(root, &["add", "main1.txt"]);
        assert_git_ok(root, &["commit", "-m", "c1: main commit 1"]);

        assert_git_ok(root, &["checkout", "-b", "feat/m11"]);
        write_file_rel(root, "feat1.txt", b"f1\n");
        assert_git_ok(root, &["add", "feat1.txt"]);
        assert_git_ok(root, &["commit", "-m", "c2: feat commit 1"]);
        write_file_rel(root, "feat2.txt", b"f2\n");
        assert_git_ok(root, &["add", "feat2.txt"]);
        assert_git_ok(root, &["commit", "-m", "c3: feat commit 2"]);

        assert_git_ok(root, &["checkout", "main"]);
        write_file_rel(root, "main2.txt", b"m2\n");
        assert_git_ok(root, &["add", "main2.txt"]);
        assert_git_ok(root, &["commit", "-m", "c4: main commit 2"]);
        assert_git_ok(
            root,
            &["merge", "--no-ff", "feat/m11", "-m", "c5: merge feat/m11"],
        );
        write_file_rel(root, "main3.txt", b"m3\n");
        assert_git_ok(root, &["add", "main3.txt"]);
        assert_git_ok(root, &["commit", "-m", "c6: tip commit"]);

        let expected_oids: Vec<String> = assert_git_ok(root, &["rev-list", "HEAD"])
            .lines()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(expected_oids.len(), 7);

        let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open hist repo");

        // 边界参数校验
        for bad_limit in [0, MAX_HISTORY_PAGE_LIMIT + 1] {
            let err = block_on(list_history_with_env(
                &handle,
                CommitHistoryRequest {
                    repo_id: handle.repo_id().to_string(),
                    ref_name: None,
                    cursor: None,
                    limit: bad_limit,
                    request_id: "hist-bad-limit".to_string(),
                },
                &env_state,
            ))
            .expect_err("out-of-range limit must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }

        let bad_ref_err = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/nonexistent-branch".to_string()),
                cursor: None,
                limit: 10,
                request_id: "hist-bad-ref".to_string(),
            },
            &env_state,
        ))
        .expect_err("unknown refName must fail with InvalidInput");
        assert_eq!(bad_ref_err.code, AppErrorCode::InvalidInput);

        // 3. 以 limit=2 跨页连续遍历全部 7 条同时间戳提交（无重复、无遗漏、顺序精确一致）
        let mut collected: Vec<CommitSummaryEntry> = Vec::new();
        let mut cursor: Option<CommitHistoryCursor> = None;
        let mut page_count = 0usize;
        loop {
            page_count += 1;
            let page = block_on(list_history_with_env(
                &handle,
                CommitHistoryRequest {
                    repo_id: handle.repo_id().to_string(),
                    ref_name: None,
                    cursor: cursor.clone(),
                    limit: 2,
                    request_id: format!("hist-p-{page_count}"),
                },
                &env_state,
            ))
            .expect("paginated history request must succeed");
            assert!(page.entries.len() <= 2);
            collected.extend(page.entries);
            if page.has_more {
                assert!(page.next_cursor.is_some());
                cursor = page.next_cursor;
            } else {
                assert_eq!(page.next_cursor, None);
                break;
            }
        }
        assert_eq!(page_count, 4);
        let collected_oids: Vec<String> = collected.iter().map(|e| e.oid.clone()).collect();
        assert_eq!(collected_oids, expected_oids);

        // 验证首条 HEAD 徽标、合并提交标记与根提交标记/标签徽标
        assert!(collected[0].is_head);
        assert!(!collected[0].is_root);
        assert!(!collected[0].is_merge);
        assert!(collected[0].ref_badges.iter().any(|b| b == "HEAD -> main"));

        let merge_entry = collected
            .iter()
            .find(|e| e.subject == "c5: merge feat/m11")
            .expect("merge commit must exist");
        assert!(merge_entry.is_merge);
        assert!(!merge_entry.is_root);
        assert_eq!(merge_entry.parent_oids.len(), 2);

        let root_entry = collected.last().expect("root entry must be last");
        assert!(root_entry.is_root);
        assert!(!root_entry.is_merge);
        assert!(root_entry.parent_oids.is_empty());
        assert!(root_entry.ref_badges.iter().any(|b| b == "tag: v0.1.0"));

        // 4. 按非 HEAD 引用 `refs/heads/feat/m11` 浏览历史（不改变 HEAD）
        let feat_page = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/feat/m11".to_string()),
                cursor: None,
                limit: 20,
                request_id: "hist-feat".to_string(),
            },
            &env_state,
        ))
        .expect("feat/m11 history must succeed");
        assert_eq!(feat_page.entries.len(), 4);
        assert!(!feat_page.has_more);
        assert!(feat_page.entries.iter().all(|e| !e.is_head));

        // 5. 翻页期间顶部新增 1 条提交：游标重定位仍保持无重复无遗漏续接后续提交
        let p1 = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/main".to_string()),
                cursor: None,
                limit: 2,
                request_id: "hist-shift-1".to_string(),
            },
            &env_state,
        ))
        .expect("shift page 1");
        assert!(p1.has_more);
        let p1_cursor = p1.next_cursor.expect("shift page 1 cursor");

        write_file_rel(root, "new_top.txt", b"new tip\n");
        assert_git_ok(root, &["add", "new_top.txt"]);
        assert_git_ok(root, &["commit", "-m", "c7: concurrent new tip"]);

        let p2 = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/main".to_string()),
                cursor: Some(p1_cursor),
                limit: 10,
                request_id: "hist-shift-2".to_string(),
            },
            &env_state,
        ))
        .expect("shift page 2 must relocate cursor cleanly");
        assert!(!p2.has_more);
        assert_eq!(p2.entries.len(), 5);
        let resumed_oids: Vec<String> = p2.entries.iter().map(|e| e.oid.clone()).collect();
        assert_eq!(resumed_oids.as_slice(), &expected_oids[2..]);
    }

    #[test]
    fn commit_detail_and_commit_diff_handle_root_normal_and_merge_parent_switching() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-11a2-commit-detail-diff");
        let root = repo.path();

        // 1. 根提交：含文本、有效 PNG 图片、二进制文件与待重命名文件
        let ihdr_buf = make_ihdr_payload(2, 2);
        let ihdr_slice: &[u8] = &ihdr_buf;
        let idat_slice: &[u8] = &[0x08, 0xD7, 0x63, 0xF8, 0x0F, 0x00, 0x01, 0x01];
        let empty_slice: &[u8] = &[];
        let png_bytes = build_png_with_chunks(&[
            (b"IHDR", ihdr_slice),
            (b"IDAT", idat_slice),
            (b"IEND", empty_slice),
        ]);
        write_file_rel(root, "README.md", b"# Turret\nInitial line\n");
        write_file_rel(root, "shared.txt", b"base shared\n");
        write_file_rel(root, "old_name.txt", b"rename payload\n");
        write_file_rel(root, "icon.png", &png_bytes);
        write_file_rel(root, "blob.bin", &[0x00, 0x01, 0x02, 0x03, 0x00, 0xff]);
        assert_git_ok(root, &["add", "."]);
        assert_git_ok(
            root,
            &["commit", "-m", "root: init repo", "-m", "Root commit body."],
        );
        let root_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        // 2. main 侧提交 C_p1：修改 README.md / shared.txt，并执行纯重命名 old_name.txt -> new_name.txt
        write_file_rel(root, "README.md", b"# Turret\nMain branch update\n");
        write_file_rel(root, "shared.txt", b"main version\n");
        assert_git_ok(root, &["mv", "old_name.txt", "new_name.txt"]);
        assert_git_ok(root, &["add", "."]);
        assert_git_ok(root, &["commit", "-m", "main: update docs and rename"]);
        let p1_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        // 3. 侧枝 feat/side 提交 C_p2：新增 side_only.txt 并修改 shared.txt
        assert_git_ok(root, &["checkout", "-b", "feat/side", &root_oid]);
        write_file_rel(root, "side_only.txt", b"only on side branch\n");
        write_file_rel(root, "shared.txt", b"side version\n");
        assert_git_ok(root, &["add", "."]);
        assert_git_ok(root, &["commit", "-m", "side: add feature file"]);
        let p2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        // 4. 合并提交 C_merge（手动解决 shared.txt 冲突为第三版本，确保相对 p1 与 p2 均有清晰不同 diff）
        assert_git_ok(root, &["checkout", "main"]);
        let merge_out = run_git_fixture(root, &["merge", "--no-ff", "--no-commit", "feat/side"]);
        assert!(
            !merge_out.status.success(),
            "conflicting shared.txt should pause for manual resolution"
        );
        write_file_rel(root, "shared.txt", b"merged main+side resolution\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert_git_ok(
            root,
            &[
                "commit",
                "-m",
                "merge: integrate feat/side",
                "-m",
                "Line 1 of merge body.\nLine 2 of merge body.",
            ],
        );
        let merge_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) = block_on(manager.open_repo_handle(root, None)).expect("open repo");

        // A. 根提交详情（对比 EMPTY_TREE）
        let root_detail = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: root_oid.clone(),
                parent_oid: None,
                request_id: "detail-root".to_string(),
            },
            &env_state,
        ))
        .expect("root commit detail");
        assert_eq!(root_detail.commit_oid, root_oid);
        assert_eq!(root_detail.selected_parent_oid, None);
        assert!(root_detail.parent_oids.is_empty());
        assert!(root_detail.parents.is_empty());
        assert_eq!(root_detail.subject, "root: init repo");
        assert_eq!(root_detail.body, "Root commit body.");
        assert_eq!(root_detail.author_name, "Turret Test");
        assert_eq!(root_detail.committer_name, "Turret Test");
        let readme_entry = root_detail
            .files
            .iter()
            .find(|f| f.repo_path == "README.md")
            .expect("README.md in root commit");
        assert_eq!(readme_entry.status, FileChangeStatus::Added);
        assert_eq!(readme_entry.additions, Some(2));
        assert_eq!(readme_entry.deletions, Some(0));
        let bin_entry = root_detail
            .files
            .iter()
            .find(|f| f.repo_path == "blob.bin")
            .expect("blob.bin in root commit");
        assert_eq!(bin_entry.status, FileChangeStatus::Added);
        assert_eq!(bin_entry.additions, None);
        assert_eq!(bin_entry.deletions, None);

        // 根提交显式传 parent_oid 必须拒绝
        let root_bad_parent = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: root_oid.clone(),
                parent_oid: Some(p1_oid.clone()),
                request_id: "detail-root-bad".to_string(),
            },
            &env_state,
        ))
        .expect_err("root commit must reject parent_oid");
        assert_eq!(root_bad_parent.code, AppErrorCode::InvalidInput);

        // B. 合并提交默认详情（对比 Parent 0 = p1_oid）
        let merge_detail_p1 = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: merge_oid.clone(),
                parent_oid: None,
                request_id: "detail-merge-p1".to_string(),
            },
            &env_state,
        ))
        .expect("merge commit detail default p1");
        assert_eq!(
            merge_detail_p1.selected_parent_oid.as_deref(),
            Some(p1_oid.as_str())
        );
        assert_eq!(
            merge_detail_p1.parent_oids,
            vec![p1_oid.clone(), p2_oid.clone()]
        );
        assert_eq!(merge_detail_p1.parents.len(), 2);
        assert_eq!(merge_detail_p1.parents[0].oid, p1_oid);
        assert_eq!(
            merge_detail_p1.parents[0].subject,
            "main: update docs and rename"
        );
        assert_eq!(merge_detail_p1.parents[1].oid, p2_oid);
        assert_eq!(merge_detail_p1.parents[1].subject, "side: add feature file");
        assert_eq!(
            merge_detail_p1.body,
            "Line 1 of merge body.\nLine 2 of merge body."
        );
        assert!(merge_detail_p1
            .files
            .iter()
            .any(|f| f.repo_path == "side_only.txt" && f.status == FileChangeStatus::Added));

        // C. 合并提交切换基准为 Parent 1 = p2_oid
        let merge_detail_p2 = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: merge_oid.clone(),
                parent_oid: Some(p2_oid.clone()),
                request_id: "detail-merge-p2".to_string(),
            },
            &env_state,
        ))
        .expect("merge commit detail p2");
        assert_eq!(
            merge_detail_p2.selected_parent_oid.as_deref(),
            Some(p2_oid.as_str())
        );
        assert!(merge_detail_p2
            .files
            .iter()
            .any(|f| f.repo_path == "README.md" && f.status == FileChangeStatus::Modified));
        assert!(merge_detail_p2
            .files
            .iter()
            .any(|f| f.repo_path == "new_name.txt"
                && f.status == FileChangeStatus::Renamed
                && f.old_path.as_deref() == Some("old_name.txt")));

        // D. 非法 parent_oid 返回 InvalidInput
        let bad_parent_err = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: merge_oid.clone(),
                parent_oid: Some(root_oid.clone()),
                request_id: "detail-merge-bad-parent".to_string(),
            },
            &env_state,
        ))
        .expect_err("non-parent oid must be rejected");
        assert_eq!(bad_parent_err.code, AppErrorCode::InvalidInput);

        // E. Commit Diff（read_file_diff_with_env）：根提交文本、图片、二进制，普通提交纯重命名，合并提交双 Parent 切换
        let make_commit_diff_req = |path: &str, commit: &str, parent: Option<&str>| DiffRequest {
            repo_id: handle.repo_id().to_string(),
            repo_path: path.to_string(),
            basis: DiffBasis::Commit,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some(format!("cdiff-{path}")),
            hunk_index: None,
            chunk_index: None,
            commit_oid: Some(commit.to_string()),
            parent_oid: parent.map(ToString::to_string),
        };

        let root_readme_diff = block_on(read_file_diff_with_env(
            &handle,
            make_commit_diff_req("README.md", &root_oid, None),
            &env_state,
        ))
        .expect("root commit README.md diff");
        assert_eq!(root_readme_diff.basis, DiffBasis::Commit);
        assert_eq!(root_readme_diff.kind, DiffKind::Text);
        assert_eq!(
            root_readme_diff.commit_oid.as_deref(),
            Some(root_oid.as_str())
        );
        assert_eq!(root_readme_diff.parent_oid, None);
        assert_eq!(root_readme_diff.old_mode, None);
        assert_eq!(root_readme_diff.new_mode.as_deref(), Some("100644"));
        assert_eq!(root_readme_diff.lines.len(), 2);
        assert!(root_readme_diff
            .lines
            .iter()
            .all(|l| l.kind == DiffLineKind::Addition));

        let root_img_diff = block_on(read_file_diff_with_env(
            &handle,
            make_commit_diff_req("icon.png", &root_oid, None),
            &env_state,
        ))
        .expect("root commit image diff");
        assert_eq!(root_img_diff.kind, DiffKind::Image);
        let img_meta = root_img_diff.image_diff.expect("image diff metadata");
        assert!(img_meta.old_side.is_none());
        let new_img = img_meta.new_side.expect("new image side");
        assert_eq!(new_img.width, 2);
        assert_eq!(new_img.height, 2);
        assert!(new_img.preview_handle.is_some());

        let root_bin_diff = block_on(read_file_diff_with_env(
            &handle,
            make_commit_diff_req("blob.bin", &root_oid, None),
            &env_state,
        ))
        .expect("root commit binary diff");
        assert_eq!(root_bin_diff.kind, DiffKind::Binary);
        assert!(root_bin_diff.summary_only);

        let rename_diff = block_on(read_file_diff_with_env(
            &handle,
            make_commit_diff_req("new_name.txt", &p1_oid, None),
            &env_state,
        ))
        .expect("pure rename commit diff");
        assert_eq!(rename_diff.kind, DiffKind::RenameOnly);
        assert_eq!(rename_diff.old_path.as_deref(), Some("old_name.txt"));
        assert_eq!(rename_diff.new_path.as_deref(), Some("new_name.txt"));
        assert_eq!(rename_diff.parent_oid.as_deref(), Some(root_oid.as_str()));

        let merge_diff_vs_p1 = block_on(read_file_diff_with_env(
            &handle,
            make_commit_diff_req("shared.txt", &merge_oid, Some(&p1_oid)),
            &env_state,
        ))
        .expect("merge commit diff vs p1");
        let merge_diff_vs_p2 = block_on(read_file_diff_with_env(
            &handle,
            make_commit_diff_req("shared.txt", &merge_oid, Some(&p2_oid)),
            &env_state,
        ))
        .expect("merge commit diff vs p2");

        assert_eq!(
            merge_diff_vs_p1.parent_oid.as_deref(),
            Some(p1_oid.as_str())
        );
        assert_eq!(
            merge_diff_vs_p2.parent_oid.as_deref(),
            Some(p2_oid.as_str())
        );
        assert_ne!(
            merge_diff_vs_p1.source_fingerprint,
            merge_diff_vs_p2.source_fingerprint
        );
        assert!(merge_diff_vs_p1
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion && l.content == "main version"));
        assert!(merge_diff_vs_p2
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion && l.content == "side version"));
        assert!(merge_diff_vs_p1.lines.iter().any(
            |l| l.kind == DiffLineKind::Addition && l.content == "merged main+side resolution"
        ));

        // F. P2-02：以独立原生 `git diff-tree` 结果为真值，精确核对根提交与合并提交两个 Parent 的完整文件集合、
        //    状态、新旧路径（杜绝并集误绿），并逐项回放对应 Commit Diff 验证全部成功一致
        let normalize_detail_files = |files: &[CommitFileEntry]| {
            let mut v: Vec<(String, FileChangeStatus, Option<String>)> = files
                .iter()
                .map(|f| (f.repo_path.clone(), f.status, f.old_path.clone()))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
            v
        };

        let expected_root_files =
            collect_independent_diff_tree_truth(root, EMPTY_TREE_OID, &root_oid);
        assert_eq!(
            normalize_detail_files(&root_detail.files),
            expected_root_files,
            "root commit detail files must exactly match independent git diff-tree"
        );

        let expected_merge_p1_files =
            collect_independent_diff_tree_truth(root, &p1_oid, &merge_oid);
        assert_eq!(
            normalize_detail_files(&merge_detail_p1.files),
            expected_merge_p1_files,
            "merge commit detail vs parent 1 must exactly match independent git diff-tree"
        );
        assert!(
            !merge_detail_p1
                .files
                .iter()
                .any(|f| f.repo_path == "new_name.txt"),
            "parent 1 file list must not leak parent 2-only changes"
        );

        let expected_merge_p2_files =
            collect_independent_diff_tree_truth(root, &p2_oid, &merge_oid);
        assert_eq!(
            normalize_detail_files(&merge_detail_p2.files),
            expected_merge_p2_files,
            "merge commit detail vs parent 2 must exactly match independent git diff-tree"
        );
        assert!(
            !merge_detail_p2
                .files
                .iter()
                .any(|f| f.repo_path == "side_only.txt"),
            "parent 2 file list must not leak parent 1-only changes"
        );

        for detail in [&root_detail, &merge_detail_p1, &merge_detail_p2] {
            for file in &detail.files {
                let replayed = block_on(read_file_diff_with_env(
                    &handle,
                    make_commit_diff_req(
                        &file.repo_path,
                        &detail.commit_oid,
                        detail.selected_parent_oid.as_deref(),
                    ),
                    &env_state,
                ))
                .unwrap_or_else(|err| {
                    panic!(
                        "replaying commit diff failed for '{}' (commit={}, parent={:?}): {:?}",
                        file.repo_path, detail.commit_oid, detail.selected_parent_oid, err
                    )
                });
                assert_eq!(replayed.basis, DiffBasis::Commit);
                assert_eq!(
                    replayed.commit_oid.as_deref(),
                    Some(detail.commit_oid.as_str())
                );
                assert_eq!(replayed.parent_oid, detail.selected_parent_oid);
                assert_eq!(replayed.repo_path, file.repo_path);
                if file.status == FileChangeStatus::Renamed {
                    assert_eq!(replayed.old_path, file.old_path);
                    assert_eq!(replayed.new_path.as_deref(), Some(file.repo_path.as_str()));
                }
            }
        }
    }

    #[test]
    fn amend_baseline_covers_unborn_root_normal_merge_pushed_unpushed_and_detached() {
        use crate::repo_manager::RepoManager;

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());

        // 1. Unborn HEAD 必须返回明确 InvalidInput 错误
        let unborn_repo = init_main_branch_fixture_repo("turret-reader-11a2-amend-unborn");
        let (unborn_handle, _) =
            block_on(manager.open_repo_handle(unborn_repo.path(), None)).expect("open unborn repo");
        let unborn_err = block_on(get_amend_baseline_with_env(
            &unborn_handle,
            AmendBaselineRequest {
                repo_id: unborn_handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect_err("unborn HEAD amend baseline must fail");
        assert_eq!(unborn_err.code, AppErrorCode::InvalidInput);

        // 2. 根提交、普通提交（已推送 / 未推送）、合并提交、Detached HEAD 与进行中冲突态
        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-11a2-amend-full");
        let bare_dir = sandbox.path().join("origin.git");
        let work_dir = sandbox.path().join("work");
        fs::create_dir_all(&bare_dir).expect("create bare dir");
        fs::create_dir_all(&work_dir).expect("create work dir");

        assert_git_ok(&bare_dir, &["init", "--bare"]);
        assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let bare_str = bare_dir.to_string_lossy().into_owned();

        assert_git_ok(&work_dir, &["init"]);
        assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.name", "Turret Test"],
        );
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
        assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);

        // 根提交（尚未推送，无上游）
        write_file_rel(&work_dir, "a.txt", b"root\n");
        assert_git_ok(&work_dir, &["add", "a.txt"]);
        assert_git_ok(
            &work_dir,
            &["commit", "-m", "root subject", "-m", "root body line"],
        );
        let root_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let (handle, _) =
            block_on(manager.open_repo_handle(&work_dir, None)).expect("open work repo");
        let root_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("root amend baseline");
        assert_eq!(root_base.head_oid, root_oid);
        assert!(root_base.parent_oids.is_empty());
        assert_eq!(root_base.subject, "root subject");
        assert_eq!(root_base.body, "root body line");
        assert!(root_base.is_root_commit);
        assert!(!root_base.is_merge_commit);
        assert!(!root_base.is_pushed_to_upstream);
        assert_eq!(root_base.upstream_ref, None);
        assert!(root_base.can_amend_message_only);

        // 推送根提交并建立上游跟踪，再新增 1 条普通提交（先未推送、再推送）
        assert_git_ok(&work_dir, &["push", "-u", "origin", "main"]);
        write_file_rel(&work_dir, "b.txt", b"second\n");
        assert_git_ok(&work_dir, &["add", "b.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "second commit"]);
        let second_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let unpushed_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("unpushed normal amend baseline");
        assert_eq!(unpushed_base.head_oid, second_oid);
        assert_eq!(unpushed_base.parent_oids, vec![root_oid.clone()]);
        assert!(!unpushed_base.is_root_commit);
        assert!(!unpushed_base.is_merge_commit);
        assert!(!unpushed_base.is_pushed_to_upstream);
        assert_eq!(
            unpushed_base.upstream_ref.as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert!(unpushed_base.can_amend_message_only);

        assert_git_ok(&work_dir, &["push", "origin", "main"]);
        let pushed_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("pushed normal amend baseline");
        assert!(pushed_base.is_pushed_to_upstream);
        assert_eq!(
            pushed_base.upstream_ref.as_deref(),
            Some("refs/remotes/origin/main")
        );

        // 合并提交（未推送）
        assert_git_ok(&work_dir, &["checkout", "-b", "feat/merge-test", &root_oid]);
        write_file_rel(&work_dir, "c.txt", b"branch c\n");
        assert_git_ok(&work_dir, &["add", "c.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "branch c"]);
        assert_git_ok(&work_dir, &["checkout", "main"]);
        assert_git_ok(
            &work_dir,
            &[
                "merge",
                "--no-ff",
                "feat/merge-test",
                "-m",
                "merge feat/merge-test",
                "-m",
                "Merge details.",
            ],
        );

        let merge_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("merge amend baseline");
        assert!(!merge_base.is_root_commit);
        assert!(merge_base.is_merge_commit);
        assert_eq!(merge_base.parent_oids.len(), 2);
        assert!(!merge_base.is_pushed_to_upstream);
        assert_eq!(merge_base.subject, "merge feat/merge-test");
        assert_eq!(merge_base.body, "Merge details.");
        assert!(merge_base.can_amend_message_only);

        // Detached HEAD：无上游，is_pushed_to_upstream=false，可 amend
        assert_git_ok(&work_dir, &["checkout", "--detach", "HEAD"]);
        let detached_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("detached amend baseline");
        assert_eq!(detached_base.upstream_ref, None);
        assert!(!detached_base.is_pushed_to_upstream);
        assert!(detached_base.can_amend_message_only);

        // 进行中合并冲突：can_amend_message_only 必须为 false
        assert_git_ok(&work_dir, &["checkout", "main"]);
        write_file_rel(&work_dir, "conflict.txt", b"main side\n");
        assert_git_ok(&work_dir, &["add", "conflict.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "main conflict side"]);

        assert_git_ok(&work_dir, &["checkout", "-b", "feat/conflict", &root_oid]);
        write_file_rel(&work_dir, "conflict.txt", b"feat side\n");
        assert_git_ok(&work_dir, &["add", "conflict.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "feat conflict side"]);

        assert_git_ok(&work_dir, &["checkout", "main"]);
        let conflict_merge = run_git_fixture(&work_dir, &["merge", "feat/conflict"]);
        assert!(!conflict_merge.status.success());

        let conflict_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline during merge conflict");
        assert!(!conflict_base.can_amend_message_only);
    }

    // ========================================================================
    // 11A.2 R2 回归测试：P1-07 / P1-11 / P1-12 / P1-13 / P1-14 / P1-15 / P1-16 / P1-17 / P2-02 / P2-05 / P2-06
    // ========================================================================

    /// 辅助：携带标准输入字节执行隔离 Git 测试命令（用于跨平台 `git mktree -z` / `git commit-tree` 等）
    fn run_git_fixture_with_stdin(
        dir: &Path,
        args: &[&str],
        stdin_bytes: &[u8],
    ) -> std::process::Output {
        use std::io::Write;
        let mut cmd = Command::new(platform::default_git_program(platform::current_platform()));
        cmd.args(args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        platform::strip_inherited_git_env(&mut cmd);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", isolated_global_config_path())
            .env("GIT_AUTHOR_NAME", "Turret Test")
            .env("GIT_AUTHOR_EMAIL", "test@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Turret Test")
            .env("GIT_COMMITTER_EMAIL", "test@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        let mut child = cmd.spawn().expect("spawn fixture git command with stdin");
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_bytes)
                .expect("write fixture git stdin bytes");
        }
        child
            .wait_with_output()
            .expect("wait fixture git command with stdin")
    }

    /// 辅助：直接运行独立原始 `git diff-tree -r -M -z --no-commit-id --raw --no-abbrev` 作为 P2-02 真值
    fn collect_independent_diff_tree_truth(
        repo_root: &Path,
        base_oid: &str,
        commit_oid: &str,
    ) -> Vec<(String, FileChangeStatus, Option<String>)> {
        let out = run_git_fixture(
            repo_root,
            &[
                "-c",
                "core.quotePath=false",
                "diff-tree",
                "-r",
                "-M",
                "-z",
                "--no-commit-id",
                "--raw",
                "--no-abbrev",
                base_oid,
                commit_oid,
            ],
        );
        assert!(
            out.status.success(),
            "independent git diff-tree failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parts: Vec<&[u8]> = out.stdout.split(|&b| b == 0).collect();
        let mut truth = Vec::new();
        let mut idx = 0usize;
        while idx < parts.len() {
            let meta = parts[idx];
            idx += 1;
            if meta.is_empty() || !meta.starts_with(b":") {
                continue;
            }
            let meta_str = std::str::from_utf8(&meta[1..]).expect("diff-tree meta utf-8");
            let mut cols = meta_str.split_ascii_whitespace();
            let _old_mode = cols.next().expect("old mode");
            let _new_mode = cols.next().expect("new mode");
            let _old_oid = cols.next().expect("old oid");
            let _new_oid = cols.next().expect("new oid");
            let status_tok = cols.next().expect("status");
            let status_code = status_tok.as_bytes()[0];
            let status = match status_code {
                b'A' => FileChangeStatus::Added,
                b'M' => FileChangeStatus::Modified,
                b'D' => FileChangeStatus::Deleted,
                b'R' => FileChangeStatus::Renamed,
                b'C' => FileChangeStatus::Copied,
                b'T' => FileChangeStatus::TypeChanged,
                b'U' => FileChangeStatus::Conflicted,
                other => panic!("unexpected diff-tree status byte: 0x{other:02x}"),
            };
            if matches!(status_code, b'R' | b'C') {
                let old_p = encode_repo_path_bytes(parts[idx]);
                let new_p = encode_repo_path_bytes(parts[idx + 1]);
                idx += 2;
                truth.push((new_p, status, Some(old_p)));
            } else {
                let path = encode_repo_path_bytes(parts[idx]);
                idx += 1;
                truth.push((path, status, None));
            }
        }
        truth.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        truth
    }

    #[test]
    fn p1_07_image_preview_binds_session_generation_and_rejects_after_close_or_reopen() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-p107-session-preview");
        let root = repo.path();

        let ihdr_buf = make_ihdr_payload(3, 3);
        let ihdr_slice: &[u8] = &ihdr_buf;
        let idat_slice: &[u8] = &[0x08, 0xD7, 0x63, 0xF8, 0x0F, 0x00, 0x01, 0x01];
        let empty_slice: &[u8] = &[];
        let png_bytes = build_png_with_chunks(&[
            (b"IHDR", ihdr_slice),
            (b"IDAT", idat_slice),
            (b"IEND", empty_slice),
        ]);
        write_file_rel(root, "logo.png", &png_bytes);
        assert_git_ok(root, &["add", "logo.png"]);
        assert_git_ok(root, &["commit", "-m", "add png"]);
        let head_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let env_state = EnvFixState::new();
        let manager = Arc::new(RepoManager::new(env_state.clone()));
        let (handle1, snap1) =
            block_on(manager.open_repo_handle(root, None)).expect("open repo session 1");
        let gen1 = handle1.session_generation();
        assert!(handle1.is_session_active());
        assert!(!handle1.is_closed());

        let make_commit_img_req = |snap: &RepoSnapshot| DiffRequest {
            repo_id: snap.repo_id.clone(),
            repo_path: "logo.png".to_string(),
            basis: DiffBasis::Commit,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some("p107-commit-img".to_string()),
            hunk_index: None,
            chunk_index: None,
            commit_oid: Some(head_oid.clone()),
            parent_oid: None,
        };

        // 1. 在途 Commit 图片 Diff 期间关仓（Arc<RepoHandle> 仍被当前读取持有）：
        //    必须拒绝签发新预览句柄并返回 StaleState
        let mgr_for_close = Arc::clone(&manager);
        let id_for_close = handle1.repo_id().to_string();
        let mid_close_err = block_on(read_file_diff_with_env_internal(
            &handle1,
            make_commit_img_req(&snap1),
            &env_state,
            Some(Box::new(move || {
                let _ = mgr_for_close.close_repo(&id_for_close);
            })),
        ))
        .expect_err("in-flight commit image diff closed mid-flight must return StaleState");
        assert_eq!(mid_close_err.code, AppErrorCode::StaleState);
        assert!(handle1.is_closed());
        assert!(!handle1.is_session_active());

        // 对已关闭的句柄继续调用 read_file_diff 同样必须被拒绝
        let after_close_err = block_on(read_file_diff_with_env(
            &handle1,
            make_commit_img_req(&snap1),
            &env_state,
        ))
        .expect_err("closed handle must not serve commit image diff");
        assert_eq!(after_close_err.code, AppErrorCode::StaleState);

        // 2. 重开同仓进入新会话代次 gen2，签发预览句柄后再关仓（同时保持 handle2 存活以模拟旧 watch 仍未 Drop）：
        //    解析端不得退回旧 watch 版本，必须立即拒绝旧会话句柄
        let (handle2, snap2) =
            block_on(manager.open_repo_handle(root, None)).expect("reopen repo session 2");
        let gen2 = handle2.session_generation();
        assert!(gen2 > gen1, "reopened session must advance generation");

        let diff2 = block_on(read_file_diff_with_env(
            &handle2,
            make_commit_img_req(&snap2),
            &env_state,
        ))
        .expect("active session 2 commit image diff must succeed");
        let side2 = diff2
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("new_side metadata");
        let preview_h2 = side2
            .preview_handle
            .as_deref()
            .expect("active session 2 must issue preview_handle");

        assert!(resolve_image_preview_handle(
            preview_h2,
            &snap2.repo_id,
            snap2.state_version,
            snap2.index_version,
        )
        .is_ok());

        // 关仓但刻意保持 `handle2` 不 Drop（watch 通道仍然活着），检验会话关闭标记立即生效
        assert!(manager.close_repo(handle2.repo_id()));
        assert!(handle2.is_closed());
        assert!(!handle2.is_session_active());

        let resolve_closed = resolve_image_preview_handle(
            preview_h2,
            &snap2.repo_id,
            snap2.state_version,
            snap2.index_version,
        )
        .expect_err("closed session preview handle must fail even while RepoHandle Arc is alive");
        assert_eq!(resolve_closed.code, AppErrorCode::StaleState);

        let strict_closed = resolve_image_preview_handle_strict(
            preview_h2,
            &snap2.repo_id,
            DiffBasis::Commit,
            snap2.state_version,
            snap2.index_version,
            "new",
            &side2.fingerprint,
        )
        .expect_err("strict resolve on closed session must return StaleState");
        assert_eq!(strict_closed.code, AppErrorCode::StaleState);
        assert_eq!(
            strict_closed
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("preview_not_found_or_expired")
        );

        // 3. 再次重开进入 gen3：gen2 的旧句柄继续失效，gen3 新签发句柄正常可用
        let (handle3, snap3) =
            block_on(manager.open_repo_handle(root, None)).expect("reopen repo session 3");
        assert!(handle3.session_generation() > gen2);
        assert_eq!(
            resolve_image_preview_handle(
                preview_h2,
                &snap2.repo_id,
                snap2.state_version,
                snap2.index_version,
            )
            .expect_err("superseded generation handle must stay revoked")
            .code,
            AppErrorCode::StaleState
        );

        let diff3 = block_on(read_file_diff_with_env(
            &handle3,
            make_commit_img_req(&snap3),
            &env_state,
        ))
        .expect("active session 3 commit image diff must succeed");
        let side3 = diff3
            .image_diff
            .as_ref()
            .and_then(|m| m.new_side.as_ref())
            .expect("session 3 new_side");
        let preview_h3 = side3
            .preview_handle
            .as_deref()
            .expect("session 3 preview handle");
        let payload3 = resolve_image_preview_handle_strict(
            preview_h3,
            &snap3.repo_id,
            DiffBasis::Commit,
            snap3.state_version,
            snap3.index_version,
            "new",
            &side3.fingerprint,
        )
        .expect("active session 3 preview handle must resolve");
        assert_eq!(payload3.bytes, png_bytes);

        let _ = manager.close_repo(handle3.repo_id());
    }

    #[test]
    fn p1_11_history_cursor_binds_commit_graph_and_rejects_branch_switch_or_merge_drift() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-p111-cursor-graph");
        let root = repo.path();

        // 构造同时间戳合并图：base -> (m1 -> m2) + (s1 -> s2) -> M（共 6 个提交）
        write_file_rel(root, "base.txt", b"base\n");
        assert_git_ok(root, &["add", "base.txt"]);
        assert_git_ok(root, &["commit", "-m", "base"]);
        let base_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        write_file_rel(root, "m1.txt", b"m1\n");
        assert_git_ok(root, &["add", "m1.txt"]);
        assert_git_ok(root, &["commit", "-m", "m1"]);
        write_file_rel(root, "m2.txt", b"m2\n");
        assert_git_ok(root, &["add", "m2.txt"]);
        assert_git_ok(root, &["commit", "-m", "m2"]);

        assert_git_ok(root, &["checkout", "-b", "side", &base_oid]);
        write_file_rel(root, "s1.txt", b"s1\n");
        assert_git_ok(root, &["add", "s1.txt"]);
        assert_git_ok(root, &["commit", "-m", "s1"]);
        write_file_rel(root, "s2.txt", b"s2\n");
        assert_git_ok(root, &["add", "s2.txt"]);
        assert_git_ok(root, &["commit", "-m", "s2"]);

        assert_git_ok(root, &["checkout", "main"]);
        assert_git_ok(root, &["merge", "--no-ff", "side", "-m", "M: merge side"]);
        let merge_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();
        assert_git_ok(root, &["branch", "full-merge-backup", &merge_oid]);

        let expected_full: Vec<String> = assert_git_ok(root, &["rev-list", "HEAD"])
            .lines()
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        assert_eq!(expected_full.len(), 6);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open p111 repo");

        // 1. 翻页期间切到仍包含游标提交但缺失合并另一侧的分支 -> 必须返回 StaleState，不得静默丢侧枝提交
        let p1_head = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: None,
                limit: 3,
                request_id: "p111-head-p1".to_string(),
            },
            &env_state,
        ))
        .expect("head page 1");
        assert!(p1_head.has_more);
        let p1_head_cursor = p1_head.next_cursor.expect("head page 1 cursor");
        // 在游标末条提交上创建并切到新分支：该分支仍包含 cursor.last_oid，但原合并图未读侧枝已不可达
        assert_git_ok(
            root,
            &["checkout", "-b", "switch-target", &p1_head_cursor.last_oid],
        );
        let branch_switch_err = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: Some(p1_head_cursor),
                limit: 3,
                request_id: "p111-head-p2-switched".to_string(),
            },
            &env_state,
        ))
        .expect_err("branch switch during HEAD pagination must return StaleState");
        assert_eq!(branch_switch_err.code, AppErrorCode::StaleState);

        // 2. 按显式 refName 分页期间，该引用非快进回退至游标提交（丢弃合并另一侧分支）-> 必须返回 StaleState
        assert_git_ok(root, &["checkout", "main"]);
        let p1_named = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/main".to_string()),
                cursor: None,
                limit: 3,
                request_id: "p111-named-p1".to_string(),
            },
            &env_state,
        ))
        .expect("named ref page 1");
        let p1_named_cursor = p1_named.next_cursor.expect("named ref page 1 cursor");
        assert_git_ok(root, &["reset", "--hard", &p1_named_cursor.last_oid]);

        let merge_drift_err = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/main".to_string()),
                cursor: Some(p1_named_cursor),
                limit: 3,
                request_id: "p111-named-p2-drifted".to_string(),
            },
            &env_state,
        ))
        .expect_err("non-fast-forward merge side-branch drift must return StaleState");
        assert_eq!(merge_drift_err.code, AppErrorCode::StaleState);

        // 3. 未经首次查询锚定的伪造/过期游标 -> 无法证明提交图连续，必须返回 StaleState
        let forged_err = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: Some("refs/heads/full-merge-backup".to_string()),
                cursor: Some(CommitHistoryCursor {
                    last_oid: base_oid,
                    last_committer_timestamp_sec: 1_700_000_000,
                    offset: 1,
                }),
                limit: 3,
                request_id: "p111-forged".to_string(),
            },
            &env_state,
        ))
        .expect_err("unanchored cursor must return StaleState");
        assert_eq!(forged_err.code, AppErrorCode::StaleState);

        // 4. 固定提交图下同时间戳全量分页仍 100% 无重复无遗漏
        let mut cursor = None;
        let mut seen = Vec::new();
        loop {
            let page = block_on(list_history_with_env(
                &handle,
                CommitHistoryRequest {
                    repo_id: handle.repo_id().to_string(),
                    ref_name: Some("refs/heads/full-merge-backup".to_string()),
                    cursor: cursor.clone(),
                    limit: 2,
                    request_id: "p111-stable".to_string(),
                },
                &env_state,
            ))
            .expect("fixed graph pagination must succeed");
            seen.extend(page.entries.into_iter().map(|e| e.oid));
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }
        assert_eq!(seen, expected_full);
    }

    #[test]
    fn p1_12_list_refs_and_amend_baseline_keep_versions_consistent_and_handle_mid_read_drift() {
        use crate::repo_manager::RepoManager;
        use std::sync::atomic::AtomicBool;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p112-consistency");
        let bare_dir = sandbox.path().join("origin.git");
        let work_dir = sandbox.path().join("work");
        fs::create_dir_all(&bare_dir).expect("create bare dir");
        fs::create_dir_all(&work_dir).expect("create work dir");

        assert_git_ok(&bare_dir, &["init", "--bare"]);
        assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let bare_str = bare_dir.to_string_lossy().into_owned();

        assert_git_ok(&work_dir, &["init"]);
        assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.name", "Turret Test"],
        );
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
        assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);

        write_file_rel(&work_dir, "a.txt", b"c1\n");
        assert_git_ok(&work_dir, &["add", "a.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "c1"]);
        assert_git_ok(&work_dir, &["push", "-u", "origin", "main"]);

        // 构造无远端上游的分支 `local-only`
        assert_git_ok(&work_dir, &["checkout", "-b", "local-only"]);
        write_file_rel(&work_dir, "local.txt", b"local branch\n");
        assert_git_ok(&work_dir, &["add", "local.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "local only commit"]);
        let local_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();
        assert_git_ok(&work_dir, &["checkout", "main"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap1) =
            block_on(manager.open_repo_handle(&work_dir, None)).expect("open work repo");

        // 1. 外部新增提交后不手动刷新，list_refs 与 get_amend_baseline 必须推进版本号而非返回旧版本配新 HEAD
        write_file_rel(&work_dir, "a.txt", b"c1\nc2\n");
        assert_git_ok(&work_dir, &["add", "a.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "c2"]);
        let c2_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let refs_c2 = block_on(list_refs_with_env(
            &handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("list_refs after external commit");
        assert_eq!(refs_c2.head_oid.as_deref(), Some(c2_oid.as_str()));
        assert!(
            refs_c2.state_version > snap1.state_version,
            "list_refs must advance state_version instead of returning stale version with new HEAD"
        );
        assert_eq!(
            refs_c2.state_version,
            handle.latest_snapshot().state_version
        );

        write_file_rel(&work_dir, "a.txt", b"c1\nc2\nc3\n");
        assert_git_ok(&work_dir, &["add", "a.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "c3"]);
        assert_git_ok(&work_dir, &["push", "origin", "main"]);
        let c3_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let base_c3 = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline after external commit");
        assert_eq!(base_c3.head_oid, c3_oid);
        assert!(base_c3.state_version > refs_c2.state_version);
        assert!(base_c3.index_version > snap1.index_version);
        assert_eq!(
            (base_c3.state_version, base_c3.index_version),
            handle.current_versions()
        );
        assert!(base_c3.is_pushed_to_upstream);

        // 2. 读中单次 checkout 漂移：安全重读并返回新分支一致状态，绝不返回旧 HEAD 配新分支上游
        let fired = Arc::new(AtomicBool::new(false));
        let fired_clone = Arc::clone(&fired);
        let dir_for_once = work_dir.clone();
        let once_hook: MidReadAttemptHook = Arc::new(move |attempt| {
            if attempt == 0 && !fired_clone.swap(true, Ordering::SeqCst) {
                assert_git_ok(&dir_for_once, &["checkout", "local-only"]);
            }
        });
        let retried_base = block_on(get_amend_baseline_with_env_internal(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
            Some(once_hook),
        ))
        .expect("single mid-read checkout should safely re-read consistent state");
        assert!(fired.load(Ordering::SeqCst));
        assert_eq!(retried_base.head_oid, local_oid);
        assert_eq!(retried_base.upstream_ref, None);
        assert!(!retried_base.is_pushed_to_upstream);
        assert!(retried_base.state_version > base_c3.state_version);
        assert_eq!(
            (retried_base.state_version, retried_base.index_version),
            handle.current_versions()
        );

        // 3. 持续读中 checkout 漂移超过重试上限 -> 明确返回 StaleState
        let dir_for_loop_refs = work_dir.clone();
        let loop_hook_refs: MidReadAttemptHook = Arc::new(move |attempt| {
            let target = if attempt % 2 == 0 {
                "main"
            } else {
                "local-only"
            };
            assert_git_ok(&dir_for_loop_refs, &["checkout", target]);
        });
        let refs_stale_err = block_on(list_refs_with_env_internal(
            &handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
            Some(loop_hook_refs),
        ))
        .expect_err("persistent mid-read checkout during list_refs must return StaleState");
        assert_eq!(refs_stale_err.code, AppErrorCode::StaleState);

        assert_git_ok(&work_dir, &["checkout", "local-only"]);
        let dir_for_loop_amend = work_dir.clone();
        let loop_hook_amend: MidReadAttemptHook = Arc::new(move |attempt| {
            let target = if attempt % 2 == 0 {
                "main"
            } else {
                "local-only"
            };
            assert_git_ok(&dir_for_loop_amend, &["checkout", target]);
        });
        let amend_stale_err = block_on(get_amend_baseline_with_env_internal(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
            Some(loop_hook_amend),
        ))
        .expect_err(
            "persistent mid-read checkout during get_amend_baseline must return StaleState",
        );
        assert_eq!(amend_stale_err.code, AppErrorCode::StaleState);
    }

    #[test]
    fn p1_13_commit_diff_enforces_unified_version_and_head_consistency() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-p113-commit-diff-ver");
        let root = repo.path();

        write_file_rel(root, "app.txt", b"v1\n");
        assert_git_ok(root, &["add", "app.txt"]);
        assert_git_ok(root, &["commit", "-m", "commit v1"]);

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap1) =
            block_on(manager.open_repo_handle(root, None)).expect("open p113 repo");

        // 外部推进 HEAD 至 v2（先不刷新 handle）
        write_file_rel(root, "app.txt", b"v1\nv2\n");
        assert_git_ok(root, &["add", "app.txt"]);
        assert_git_ok(root, &["commit", "-m", "commit v2"]);
        let c2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let make_head_diff_req = |state_ver: u64, index_ver: u64| DiffRequest {
            repo_id: handle.repo_id().to_string(),
            repo_path: "app.txt".to_string(),
            basis: DiffBasis::Commit,
            ignore_whitespace: false,
            state_version: state_ver,
            index_version: index_ver,
            request_id: Some("p113-head".to_string()),
            hunk_index: None,
            chunk_index: None,
            commit_oid: Some("HEAD".to_string()),
            parent_oid: None,
        };

        // 1. 句柄未刷新但磁盘 HEAD 已推进：旧快照版本请求 commitOid=HEAD 必须返回 StaleState，不得偷读 v2
        let unrefreshed_err = block_on(read_file_diff_with_env(
            &handle,
            make_head_diff_req(snap1.state_version, snap1.index_version),
            &env_state,
        ))
        .expect_err(
            "external HEAD advance before refresh must reject commitOid=HEAD with StaleState",
        );
        assert_eq!(unrefreshed_err.code, AppErrorCode::StaleState);

        // 2. 句柄刷新至 snap2 后，携带旧 state_version 或旧 index_version 的 Commit Diff 均须返回 StaleState
        let snap2 = block_on(handle.refresh_snapshot(None)).expect("refresh to snap2");
        assert!(snap2.state_version > snap1.state_version);
        assert!(snap2.index_version > snap1.index_version);

        let stale_state_err = block_on(read_file_diff_with_env(
            &handle,
            make_head_diff_req(snap1.state_version, snap2.index_version),
            &env_state,
        ))
        .expect_err("stale state_version must be rejected on Commit Diff");
        assert_eq!(stale_state_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_state_err.latest_state_version,
            Some(snap2.state_version)
        );

        let stale_index_err = block_on(read_file_diff_with_env(
            &handle,
            make_head_diff_req(snap2.state_version, snap1.index_version),
            &env_state,
        ))
        .expect_err("stale index_version must be rejected on Commit Diff");
        assert_eq!(stale_index_err.code, AppErrorCode::StaleState);
        assert_eq!(
            stale_index_err.latest_index_version,
            Some(snap2.index_version)
        );

        // 3. 版本一致时 commitOid=HEAD 严格绑定解析到 c2_oid 并返回正确差异
        let head_ok = block_on(read_file_diff_with_env(
            &handle,
            make_head_diff_req(snap2.state_version, snap2.index_version),
            &env_state,
        ))
        .expect("matching version commitOid=HEAD must succeed");
        assert_eq!(head_ok.commit_oid.as_deref(), Some(c2_oid.as_str()));
        assert!(head_ok
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition && l.content == "v2"));

        // 4. 读中外部推进 HEAD 至 v3（返回前复核拦截）-> 必须返回 StaleState
        let root_for_hook = root.to_path_buf();
        let mid_drift_err = block_on(read_file_diff_with_env_internal(
            &handle,
            make_head_diff_req(snap2.state_version, snap2.index_version),
            &env_state,
            Some(Box::new(move || {
                write_file_rel(&root_for_hook, "app.txt", b"v1\nv2\nv3\n");
                assert_git_ok(&root_for_hook, &["add", "app.txt"]);
                assert_git_ok(&root_for_hook, &["commit", "-m", "commit v3"]);
            })),
        ))
        .expect_err("mid-read HEAD advance during Commit Diff must return StaleState");
        assert_eq!(mid_drift_err.code, AppErrorCode::StaleState);
    }

    #[test]
    fn p1_14_special_paths_with_tab_newline_and_pure_spaces_roundtrip_commit_detail_and_diff() {
        use crate::repo_manager::RepoManager;

        // 1. 编码/解码无损与碰撞免疫校验
        let special_cases: &[(&[u8], &str)] = &[
            (b"tab\tname.txt", "tab line\n"),
            (b"line1\nline2.txt", "newline path line\n"),
            (b" ", "single space path line\n"),
            (b"dir/   ", "nested pure spaces path line\n"),
            (b"gitraw:literal.txt", "literal prefix line\n"),
        ];
        for (raw_path, _) in special_cases {
            let encoded = encode_repo_path_bytes(raw_path);
            assert!(
                !encoded.trim().is_empty() && !encoded.chars().any(char::is_control),
                "encoded repo_path '{encoded}' must satisfy validate_required_token"
            );
            assert_eq!(
                decode_repo_path_bytes(&encoded).expect("decode encoded special path"),
                *raw_path
            );
        }
        assert!(encode_repo_path_bytes(b"tab\tname.txt").starts_with(RAW_PATH_HEX_PREFIX));
        assert!(encode_repo_path_bytes(b"line1\nline2.txt").starts_with(RAW_PATH_HEX_PREFIX));
        assert!(encode_repo_path_bytes(b" ").starts_with(RAW_PATH_HEX_PREFIX));
        assert_eq!(
            encode_repo_path_bytes(b"gitraw:literal.txt"),
            "gitraw:lit:gitraw:literal.txt"
        );

        // 2. 通过跨平台 Git 对象树（`hash-object` + `mktree -z` + `commit-tree`）构造包含 `\t`、`\n`、纯空格路径的真实提交，
        //    无需受宿主工作区文件系统文件名字符限制
        let repo = init_main_branch_fixture_repo("turret-reader-p114-special-paths");
        let root = repo.path();
        write_file_rel(root, "seed.txt", b"seed\n");
        assert_git_ok(root, &["add", "seed.txt"]);
        assert_git_ok(root, &["commit", "-m", "seed"]);

        let hash_blob = |content: &[u8]| -> String {
            let out = run_git_fixture_with_stdin(root, &["hash-object", "-w", "--stdin"], content);
            assert!(
                out.status.success(),
                "hash-object failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        let tab_oid = hash_blob(b"tab line\n");
        let nl_oid = hash_blob(b"newline path line\n");
        let space_oid = hash_blob(b"single space path line\n");
        let dir_spaces_oid = hash_blob(b"nested pure spaces path line\n");
        let lit_oid = hash_blob(b"literal prefix line\n");

        // 先建子目录 `dir` 的子树（含纯三空格文件 `"   "`）
        let mut sub_tree_input = Vec::new();
        sub_tree_input.extend_from_slice(format!("100644 blob {dir_spaces_oid}\t   ").as_bytes());
        sub_tree_input.push(0);
        let sub_tree_out = run_git_fixture_with_stdin(root, &["mktree", "-z"], &sub_tree_input);
        assert!(
            sub_tree_out.status.success(),
            "mktree sub failed: {}",
            String::from_utf8_lossy(&sub_tree_out.stderr)
        );
        let dir_tree_oid = String::from_utf8_lossy(&sub_tree_out.stdout)
            .trim()
            .to_string();

        let mut root_tree_input = Vec::new();
        for (mode_type_oid, name_bytes) in [
            (
                format!("100644 blob {tab_oid}"),
                b"tab\tname.txt".as_slice(),
            ),
            (
                format!("100644 blob {nl_oid}"),
                b"line1\nline2.txt".as_slice(),
            ),
            (format!("100644 blob {space_oid}"), b" ".as_slice()),
            (format!("040000 tree {dir_tree_oid}"), b"dir".as_slice()),
            (
                format!("100644 blob {lit_oid}"),
                b"gitraw:literal.txt".as_slice(),
            ),
        ] {
            root_tree_input.extend_from_slice(mode_type_oid.as_bytes());
            root_tree_input.push(b'\t');
            root_tree_input.extend_from_slice(name_bytes);
            root_tree_input.push(0);
        }
        let root_tree_out = run_git_fixture_with_stdin(root, &["mktree", "-z"], &root_tree_input);
        assert!(
            root_tree_out.status.success(),
            "mktree root failed: {}",
            String::from_utf8_lossy(&root_tree_out.stderr)
        );
        let tree_oid = String::from_utf8_lossy(&root_tree_out.stdout)
            .trim()
            .to_string();

        let commit_out = run_git_fixture_with_stdin(
            root,
            &["commit-tree", &tree_oid],
            b"feat: special paths commit\n",
        );
        assert!(
            commit_out.status.success(),
            "commit-tree failed: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );
        let special_commit_oid = String::from_utf8_lossy(&commit_out.stdout)
            .trim()
            .to_ascii_lowercase();
        assert_git_ok(
            root,
            &[
                "update-ref",
                "refs/heads/special-paths",
                &special_commit_oid,
            ],
        );

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p114 repo");

        let detail = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: special_commit_oid.clone(),
                parent_oid: None,
                request_id: "p114-detail".to_string(),
            },
            &env_state,
        ))
        .expect("get_commit_detail on special paths commit");
        assert_eq!(detail.files.len(), special_cases.len());

        // 逐项回放详情返回的 repo_path 到冻结契约校验与 Commit Diff
        for file in &detail.files {
            let decoded =
                decode_repo_path_bytes(&file.repo_path).expect("lossless decode of detail path");
            let expected_line = special_cases
                .iter()
                .find(|(raw, _)| *raw == decoded.as_slice())
                .map(|(_, content)| content.trim_end_matches('\n'))
                .unwrap_or_else(|| panic!("unexpected decoded path: {decoded:?}"));

            let diff_req = DiffRequest {
                repo_id: handle.repo_id().to_string(),
                repo_path: file.repo_path.clone(),
                basis: DiffBasis::Commit,
                ignore_whitespace: false,
                state_version: snap.state_version,
                index_version: snap.index_version,
                request_id: Some("p114-diff".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: Some(special_commit_oid.clone()),
                parent_oid: None,
            };
            validate_commit_diff_request(&diff_req)
                .expect("detail repo_path must pass frozen validate_commit_diff_request");

            let diff = block_on(read_file_diff_with_env(&handle, diff_req, &env_state))
                .unwrap_or_else(|err| {
                    panic!(
                        "Commit Diff failed for special path '{}' (decoded {:?}): {:?}",
                        file.repo_path, decoded, err
                    )
                });
            assert_eq!(diff.kind, DiffKind::Text);
            assert_eq!(diff.repo_path, file.repo_path);
            assert!(
                diff.lines
                    .iter()
                    .any(|l| l.kind == DiffLineKind::Addition && l.content == expected_line),
                "diff for {:?} missing expected line '{}': {:?}",
                decoded,
                expected_line,
                diff.lines
            );
            assert_eq!(
                diff.new_path.as_deref(),
                Some(String::from_utf8_lossy(&decoded).as_ref())
            );
        }

        // NUL 字节与 `.git` 管理目录即使经 `gitraw:` 十六进制编码依然必须被拒绝
        for forbidden in ["gitraw:610062", "gitraw:2e6769742f48454144"] {
            let err = block_on(read_file_diff_with_env(
                &handle,
                DiffRequest {
                    repo_id: handle.repo_id().to_string(),
                    repo_path: forbidden.to_string(),
                    basis: DiffBasis::Commit,
                    ignore_whitespace: false,
                    state_version: snap.state_version,
                    index_version: snap.index_version,
                    request_id: Some("p114-bad".to_string()),
                    hunk_index: None,
                    chunk_index: None,
                    commit_oid: Some(special_commit_oid.clone()),
                    parent_oid: None,
                },
                &env_state,
            ))
            .expect_err("forbidden hex-encoded path must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
    }

    #[test]
    fn p1_15_symlink_rename_commit_diff_matches_commit_detail() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-p115-symlink-rename");
        let root = repo.path();

        let hash_blob = |content: &[u8]| -> String {
            let out = run_git_fixture_with_stdin(root, &["hash-object", "-w", "--stdin"], content);
            assert!(out.status.success());
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        let link_target_oid = hash_blob(b"targets/real_file.txt");
        let long_shared_prefix =
            "targets/shared_prefix_block_0123456789_0123456789_0123456789/second_block_0123456789_0123456789_0123456789/";
        let mod_target_v1_oid = hash_blob(format!("{long_shared_prefix}v1.txt").as_bytes());
        let mod_target_v2_oid = hash_blob(format!("{long_shared_prefix}v2.txt").as_bytes());
        let png_link_v1_oid = hash_blob(b"assets/logo_v1.png");
        let png_link_v2_oid = hash_blob(b"assets/logo_v2.png");

        // 跨平台通过 `git update-index --cacheinfo 120000,...` 写入符号链接条目，无需特权
        assert_git_ok(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{link_target_oid},old_link"),
            ],
        );
        assert_git_ok(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{mod_target_v1_oid},mod_old_link"),
            ],
        );
        assert_git_ok(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{png_link_v1_oid},logo_link.png"),
            ],
        );
        assert_git_ok(root, &["commit", "-m", "c1: add symlinks"]);

        // 提交 2：
        // - old_link -> new_link（R100 纯重命名符号链接）
        // - mod_old_link -> mod_new_link（高相似度改名 + 目标微调）
        // - logo_link.png（符号链接目标变化，绝不可被当作 PNG 图片解析）
        assert_git_ok(root, &["rm", "--cached", "old_link", "mod_old_link"]);
        assert_git_ok(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{link_target_oid},new_link"),
            ],
        );
        assert_git_ok(
            root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{mod_target_v2_oid},mod_new_link"),
            ],
        );
        assert_git_ok(
            root,
            &[
                "update-index",
                "--cacheinfo",
                &format!("120000,{png_link_v2_oid},logo_link.png"),
            ],
        );
        assert_git_ok(root, &["commit", "-m", "c2: rename and update symlinks"]);
        let c2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, snap) =
            block_on(manager.open_repo_handle(root, None)).expect("open p115 repo");

        let detail = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: c2_oid.clone(),
                parent_oid: None,
                request_id: "p115-detail".to_string(),
            },
            &env_state,
        ))
        .expect("p115 commit detail");

        let pure_link_entry = detail
            .files
            .iter()
            .find(|f| f.repo_path == "new_link")
            .expect("new_link must be present in commit detail");
        assert_eq!(pure_link_entry.status, FileChangeStatus::Renamed);
        assert_eq!(pure_link_entry.old_path.as_deref(), Some("old_link"));

        let make_req = |path: &str| DiffRequest {
            repo_id: handle.repo_id().to_string(),
            repo_path: path.to_string(),
            basis: DiffBasis::Commit,
            ignore_whitespace: false,
            state_version: snap.state_version,
            index_version: snap.index_version,
            request_id: Some(format!("p115-{path}")),
            hunk_index: None,
            chunk_index: None,
            commit_oid: Some(c2_oid.clone()),
            parent_oid: None,
        };

        // 1. R100 符号链接纯重命名必须返回 RenameOnly 且完整保留 120000 模式与新旧双路径，绝不误判为新增
        let pure_rename_diff = block_on(read_file_diff_with_env(
            &handle,
            make_req("new_link"),
            &env_state,
        ))
        .expect("R100 symlink pure rename diff");
        assert_eq!(pure_rename_diff.kind, DiffKind::RenameOnly);
        assert_eq!(pure_rename_diff.old_mode.as_deref(), Some("120000"));
        assert_eq!(pure_rename_diff.new_mode.as_deref(), Some("120000"));
        assert_eq!(pure_rename_diff.old_path.as_deref(), Some("old_link"));
        assert_eq!(pure_rename_diff.new_path.as_deref(), Some("new_link"));
        assert!(pure_rename_diff.lines.is_empty());

        // 2. 改名 + 目标变化的符号链接：Git 对符号链接只做完全相同（R100）的重命名检测，
        //    内容有变化时如实呈现为「删除旧链接 + 新增新链接」，详情与单文件 Diff 必须保持一致，且不得误入图片分支
        let mod_link_entry = detail
            .files
            .iter()
            .find(|f| f.repo_path == "mod_new_link")
            .expect("mod_new_link in detail");
        assert_eq!(mod_link_entry.status, FileChangeStatus::Added);
        assert_eq!(mod_link_entry.old_path, None);
        let mod_old_link_entry = detail
            .files
            .iter()
            .find(|f| f.repo_path == "mod_old_link")
            .expect("mod_old_link in detail");
        assert_eq!(mod_old_link_entry.status, FileChangeStatus::Deleted);
        let mod_new_link_diff = block_on(read_file_diff_with_env(
            &handle,
            make_req("mod_new_link"),
            &env_state,
        ))
        .expect("modified symlink new path diff");
        assert_eq!(mod_new_link_diff.kind, DiffKind::Text);
        assert!(mod_new_link_diff.image_diff.is_none());
        assert_eq!(mod_new_link_diff.new_path.as_deref(), Some("mod_new_link"));
        assert!(mod_new_link_diff
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition && l.content.ends_with("v2.txt")));
        assert!(!mod_new_link_diff
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion));
        let mod_old_link_diff = block_on(read_file_diff_with_env(
            &handle,
            make_req("mod_old_link"),
            &env_state,
        ))
        .expect("modified symlink old path diff");
        assert_eq!(mod_old_link_diff.kind, DiffKind::Text);
        assert!(mod_old_link_diff.image_diff.is_none());
        assert!(mod_old_link_diff
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Deletion && l.content.ends_with("v1.txt")));
        assert!(!mod_old_link_diff
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Addition));

        // 3. `.png` 后缀符号链接修改目标文本不得误入图片分支
        let png_link_diff = block_on(read_file_diff_with_env(
            &handle,
            make_req("logo_link.png"),
            &env_state,
        ))
        .expect("symlink named .png diff");
        assert_eq!(png_link_diff.kind, DiffKind::Text);
        assert!(png_link_diff.image_diff.is_none());
    }

    #[test]
    fn p1_16_full_commit_message_and_nul_framing_consistent_across_history_detail_and_amend() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-p116-full-message");
        let root = repo.path();
        let msg_tmp = ExclusiveTempDir::new_or_panic("turret-reader-p116-msgs");

        // 父提交：多行首段 + 0x1f 控制分隔符
        let parent_msg_path = msg_tmp.path().join("parent.msg");
        fs::write(
            &parent_msg_path,
            "父标题\n父首段第二行\n\n父正文含\x1f分隔符\n",
        )
        .expect("write parent msg");
        write_file_rel(root, "a.txt", b"v1\n");
        assert_git_ok(root, &["add", "a.txt"]);
        assert_git_ok(
            root,
            &[
                "commit",
                "--cleanup=verbatim",
                "-F",
                parent_msg_path.to_str().expect("parent msg path"),
            ],
        );

        // 子提交：CRLF + 多行首段 `标题\r\n第二行\r\n\r\n正文` + 标题与正文均含 0x1f
        let child_msg_path = msg_tmp.path().join("child.msg");
        fs::write(
            &child_msg_path,
            "标题\x1f首行\r\n第二行\r\n\r\n正文\x1f保留\r\n",
        )
        .expect("write child msg");
        write_file_rel(root, "a.txt", b"v2\n");
        assert_git_ok(root, &["add", "a.txt"]);
        assert_git_ok(
            root,
            &[
                "commit",
                "--cleanup=verbatim",
                "-F",
                child_msg_path.to_str().expect("child msg path"),
            ],
        );
        let head_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open p116 repo");

        let history = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: None,
                limit: 10,
                request_id: "p116-hist".to_string(),
            },
            &env_state,
        ))
        .expect("p116 history");
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[0].subject, "标题\x1f首行");
        assert_eq!(history.entries[1].subject, "父标题");

        let detail = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: head_oid.clone(),
                parent_oid: None,
                request_id: "p116-detail".to_string(),
            },
            &env_state,
        ))
        .expect("p116 detail");
        assert_eq!(detail.subject, "标题\x1f首行");
        assert_eq!(detail.body, "第二行\n\n正文\x1f保留");
        assert_eq!(detail.parents.len(), 1);
        assert_eq!(detail.parents[0].subject, "父标题");

        let amend = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("p116 amend baseline");
        assert_eq!(amend.subject, "标题\x1f首行");
        assert_eq!(amend.body, "第二行\n\n正文\x1f保留");
        // 三处完全一致
        assert_eq!(history.entries[0].subject, detail.subject);
        assert_eq!(detail.subject, amend.subject);
        assert_eq!(detail.body, amend.body);
    }

    #[test]
    fn p1_17_amend_eligibility_blocks_cherry_pick_resolved_and_all_in_progress_states() {
        use crate::repo_manager::RepoManager;

        let repo = init_main_branch_fixture_repo("turret-reader-p117-amend-states");
        let root = repo.path();
        let git_dir = root.join(".git");

        // 基础提交 + 分支冲突样本
        write_file_rel(root, "shared.txt", b"base\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert_git_ok(root, &["commit", "-m", "base"]);
        let base_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        assert_git_ok(root, &["checkout", "-b", "topic"]);
        write_file_rel(root, "shared.txt", b"topic conflict\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert_git_ok(root, &["commit", "-m", "topic change"]);
        let topic_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        assert_git_ok(root, &["checkout", "main"]);
        write_file_rel(root, "shared.txt", b"main v2\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert_git_ok(root, &["commit", "-m", "main v2"]);
        let main_v2_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, _) = block_on(manager.open_repo_handle(root, None)).expect("open p117 repo");

        // 1. 核心场景：cherry-pick 冲突已全部解决并暂存（冲突数为 0），但 CHERRY_PICK_HEAD 仍存在 -> 必须禁止 Amend
        let cp_out = run_git_fixture(root, &["cherry-pick", &topic_oid]);
        assert!(!cp_out.status.success(), "cherry-pick must conflict");
        write_file_rel(root, "shared.txt", b"resolved cherry-pick\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert!(
            assert_git_ok(root, &["ls-files", "-u"]).trim().is_empty(),
            "conflicts must be fully resolved and staged (conflict_count == 0)"
        );
        assert!(git_dir.join("CHERRY_PICK_HEAD").is_file());

        assert_eq!(
            check_amend_allowed(
                &git_dir,
                HeadKind::Normal,
                Some(&main_v2_oid),
                RepoOperationKind::CherryPicking,
                false,
            ),
            Err(AmendBlockReason::CherryPickInProgress)
        );
        let cp_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline during resolved cherry-pick");
        assert!(
            !cp_base.can_amend_message_only,
            "cherry-pick with resolved conflicts while CHERRY_PICK_HEAD exists must disallow amend"
        );
        assert_git_ok(root, &["cherry-pick", "--abort"]);

        // 2. REVERT_HEAD（冲突已解决并暂存，冲突数为 0）-> 必须禁止 Amend
        write_file_rel(root, "shared.txt", b"main v3\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert_git_ok(root, &["commit", "-m", "main v3"]);
        let rv_out = run_git_fixture(root, &["revert", "--no-edit", &main_v2_oid]);
        assert!(!rv_out.status.success(), "revert must conflict");
        write_file_rel(root, "shared.txt", b"resolved revert\n");
        assert_git_ok(root, &["add", "shared.txt"]);
        assert!(assert_git_ok(root, &["ls-files", "-u"]).trim().is_empty());
        assert!(git_dir.join("REVERT_HEAD").is_file());

        let rv_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline during resolved revert");
        assert!(!rv_base.can_amend_message_only);
        assert_git_ok(root, &["revert", "--abort"]);

        // 3. BISECT_LOG（真实 git bisect 进行中）-> 必须禁止 Amend
        assert_git_ok(root, &["bisect", "start", "HEAD", &base_oid]);
        assert!(git_dir.join("BISECT_LOG").is_file());
        let bisect_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline during bisect");
        assert!(!bisect_base.can_amend_message_only);
        assert_git_ok(root, &["bisect", "reset"]);

        // 4. rebase-merge 与 rebase-apply（含 applying / rebasing）及 MERGE_HEAD -> 均禁止 Amend
        let head_oid = assert_git_ok(root, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();
        let rebase_merge_dir = git_dir.join("rebase-merge");
        fs::create_dir_all(&rebase_merge_dir).expect("create rebase-merge");
        let rm_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline during rebase-merge");
        assert!(!rm_base.can_amend_message_only);
        fs::remove_dir_all(&rebase_merge_dir).expect("cleanup rebase-merge");

        let rebase_apply_dir = git_dir.join("rebase-apply");
        fs::create_dir_all(&rebase_apply_dir).expect("create rebase-apply");
        fs::write(rebase_apply_dir.join("applying"), b"\n").expect("write applying marker");
        let ra_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline during rebase-apply/applying");
        assert!(!ra_base.can_amend_message_only);
        assert_eq!(
            check_amend_allowed(
                &git_dir,
                HeadKind::Normal,
                Some(&head_oid),
                RepoOperationKind::None,
                false,
            ),
            Err(AmendBlockReason::RebaseInProgress)
        );
        fs::remove_dir_all(&rebase_apply_dir).expect("cleanup rebase-apply");

        // 清理全部进行中标记后恢复允许 Amend
        let clean_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("clean amend baseline");
        assert!(clean_base.can_amend_message_only);
    }

    #[test]
    fn p2_05_amend_baseline_distinguishes_local_tracking_branch_from_real_remote_upstream() {
        use crate::repo_manager::RepoManager;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p205-local-tracking");
        let work_dir = sandbox.path().join("work");
        let bare_dir = sandbox.path().join("origin.git");
        fs::create_dir_all(&work_dir).expect("create work dir");
        fs::create_dir_all(&bare_dir).expect("create bare dir");

        assert_git_ok(&work_dir, &["init"]);
        assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.name", "Turret Test"],
        );
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);

        write_file_rel(&work_dir, "a.txt", b"v1\n");
        assert_git_ok(&work_dir, &["add", "a.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "main commit"]);

        // 创建本地跟踪分支 `feat/local-track` 跟踪本地 `main`（branch.feat/local-track.remote = .）
        assert_git_ok(&work_dir, &["checkout", "-b", "feat/local-track", "main"]);
        assert_git_ok(&work_dir, &["branch", "--set-upstream-to=main"]);
        assert_eq!(
            assert_git_ok(
                &work_dir,
                &["config", "--get", "branch.feat/local-track.remote"]
            )
            .trim(),
            "."
        );

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, _) =
            block_on(manager.open_repo_handle(&work_dir, None)).expect("open p205 repo");

        // 本地跟踪分支绝不可误判为已推送远端
        let local_track_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline on local tracking branch");
        assert!(
            !local_track_base.is_pushed_to_upstream,
            "local tracking branch (remote=.) must NOT be reported as pushed to remote upstream"
        );
        assert_eq!(local_track_base.upstream_ref, None);

        // 绑定真实 bare 远端并 push -u 后，才应报告 is_pushed_to_upstream = true
        assert_git_ok(&bare_dir, &["init", "--bare"]);
        let bare_str = bare_dir.to_string_lossy().into_owned();
        assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);
        assert_git_ok(&work_dir, &["push", "-u", "origin", "feat/local-track"]);

        let remote_track_base = block_on(get_amend_baseline_with_env(
            &handle,
            AmendBaselineRequest {
                repo_id: handle.repo_id().to_string(),
            },
            &env_state,
        ))
        .expect("amend baseline after real remote push");
        assert!(remote_track_base.is_pushed_to_upstream);
        assert_eq!(
            remote_track_base.upstream_ref.as_deref(),
            Some("refs/remotes/origin/feat/local-track")
        );
    }

    #[test]
    fn p2_06_history_and_detail_badges_preserve_valid_slash_head_refs_and_filter_remote_symref() {
        use crate::repo_manager::RepoManager;

        let sandbox = ExclusiveTempDir::new_or_panic("turret-reader-p206-badges");
        let bare_dir = sandbox.path().join("origin.git");
        let work_dir = sandbox.path().join("work");
        fs::create_dir_all(&bare_dir).expect("create bare dir");
        fs::create_dir_all(&work_dir).expect("create work dir");

        assert_git_ok(&bare_dir, &["init", "--bare"]);
        assert_git_ok(&bare_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let bare_str = bare_dir.to_string_lossy().into_owned();

        assert_git_ok(&work_dir, &["init"]);
        assert_git_ok(&work_dir, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.name", "Turret Test"],
        );
        assert_git_ok(
            &work_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        assert_git_ok(&work_dir, &["config", "--local", "core.autocrlf", "false"]);
        assert_git_ok(&work_dir, &["remote", "add", "origin", &bare_str]);

        write_file_rel(&work_dir, "readme.txt", b"hello\n");
        assert_git_ok(&work_dir, &["add", "readme.txt"]);
        assert_git_ok(&work_dir, &["commit", "-m", "initial commit"]);
        assert_git_ok(&work_dir, &["push", "-u", "origin", "main"]);
        assert_git_ok(&work_dir, &["remote", "set-head", "origin", "main"]);

        // 创建合法的 `refs/heads/staging/HEAD` 本地分支与 `refs/tags/releases/HEAD` 标签
        assert_git_ok(&work_dir, &["branch", "staging/HEAD"]);
        assert_git_ok(&work_dir, &["tag", "releases/HEAD"]);
        let head_oid = assert_git_ok(&work_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_ascii_lowercase();

        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state.clone());
        let (handle, _) =
            block_on(manager.open_repo_handle(&work_dir, None)).expect("open p206 repo");

        let history = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: None,
                limit: 10,
                request_id: "p206-hist".to_string(),
            },
            &env_state,
        ))
        .expect("p206 history");
        let hist_badges = &history.entries[0].ref_badges;
        assert!(
            hist_badges.iter().any(|b| b == "staging/HEAD"),
            "valid local branch refs/heads/staging/HEAD must be preserved, got: {hist_badges:?}"
        );
        assert!(
            hist_badges.iter().any(|b| b == "tag: releases/HEAD"),
            "valid tag refs/tags/releases/HEAD must be preserved, got: {hist_badges:?}"
        );
        assert!(
            hist_badges.iter().any(|b| b == "origin/main"),
            "remote tracking branch origin/main must be preserved, got: {hist_badges:?}"
        );
        assert!(
            !hist_badges
                .iter()
                .any(|b| b == "origin/HEAD" || b.starts_with("origin/HEAD -> ")),
            "real remote symref origin/HEAD must be filtered out, got: {hist_badges:?}"
        );

        let detail = block_on(get_commit_detail_with_env(
            &handle,
            CommitDetailRequest {
                repo_id: handle.repo_id().to_string(),
                commit_oid: head_oid.clone(),
                parent_oid: None,
                request_id: "p206-detail".to_string(),
            },
            &env_state,
        ))
        .expect("p206 detail");
        assert!(detail.ref_badges.iter().any(|b| b == "staging/HEAD"));
        assert!(detail.ref_badges.iter().any(|b| b == "tag: releases/HEAD"));
        assert!(!detail
            .ref_badges
            .iter()
            .any(|b| b == "origin/HEAD" || b.starts_with("origin/HEAD -> ")));

        // 检出到 `staging/HEAD` 时，`HEAD -> staging/HEAD` 也必须完整保留
        assert_git_ok(&work_dir, &["checkout", "staging/HEAD"]);
        let checked_out_hist = block_on(list_history_with_env(
            &handle,
            CommitHistoryRequest {
                repo_id: handle.repo_id().to_string(),
                ref_name: None,
                cursor: None,
                limit: 10,
                request_id: "p206-hist-co".to_string(),
            },
            &env_state,
        ))
        .expect("p206 checked out staging/HEAD history");
        assert!(
            checked_out_hist.entries[0]
                .ref_badges
                .iter()
                .any(|b| b == "HEAD -> staging/HEAD"),
            "HEAD -> staging/HEAD must be preserved, got: {:?}",
            checked_out_hist.entries[0].ref_badges
        );
    }
}
