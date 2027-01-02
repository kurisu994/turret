//! 已跟踪文本文件单 Hunk Discard 隔离副本执行、未选区域逐字节保真校验与同目录安全原子发布
//! （P0-R5-02 / P0-R6-01 / P0-R6-02 / P0-R6-03 / P0-R6-04 / P1-R6-03 / P1-R6-05 / P1-R6-06 / P1-R6-08 / P2-R6-01）：
//! - 在 `0700` 私有隔离目录中以 `0600` 副本及沿途 `.gitattributes` 执行隔离 `git apply --reverse`（禁 Split Index 与外部 Hook）；
//! - 常规文件发布前以 O(1) 内存流式核验结果文件的未选前缀、未选后缀、夹心上下文行与总行数逐字节保真，杜绝过滤器或自动行尾转换改写未选内容；
//! - 同目录以 `0600` 私有权限独占创建随机临时文件、完整复制并读回核验 macOS xattr/资源分支、文件级 ACL 及文件权限、`sync_all` 落盘后再原子替换；
//! - 已删除文本文件（新侧 `/dev/null` 且当前仍 `Missing`）支持隔离副本反向创建并使用禁止覆盖原子发布，绝不覆盖并发新建文件。

use super::hunk::{HunkBeforeApplySpawnHook, PatchTempFileGuard};
use super::process_stdin::run_command_with_stdin_file;
use super::write_errors::classify_git_write_error;
use super::write_support::{
    apply_d0_isolation_auth_env_lockdown, check_cancelled, ensure_no_external_index_lock,
    path_for_git_env, verify_write_context_identity_async,
};
use super::WRITE_GIT_TIMEOUT;
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::patcher::HunkDiscardUnselectedSpec;
use crate::git::reader::{
    verify_hunk_write_source_anchor_unchanged, HunkWriteSourceAnchor, HunkWriteTargetAnchor,
    RawDiffBasis, RawWorktreeFileAnchor, Sha256,
};
use crate::ipc::AppError;
use crate::platform::{
    self, AuthMode, ExclusiveTempDir, FileIdentity, PathResolutionMode, PinnedDirectoryHandle,
};
use crate::repo_manager::{RepoHandle, RepoSessionToken, WriteContext};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;

/// 流式复制与写入固定分块大小（64 KiB）
const HUNK_DISCARD_STREAM_CHUNK: usize = 64 * 1024;

/// 流式按行区间采集文件未选前缀、未选后缀与 Hunk 内部夹心上下文行的精确字节长度与 SHA-256（O(1) 内存，无整文件大小上限，P0-R6-01 / P0-R6-02）
pub(super) struct StreamingLineRegionDigest {
    prefix_lines: u64,
    suffix_skip_lines: u64,
    inner_ctx_offsets: Vec<u64>,
    inner_ctx_cursor: usize,
    current_line: u64,
    total_bytes: u64,
    last_byte: Option<u8>,
    prefix_bytes: u64,
    prefix_hasher: Sha256,
    suffix_bytes: u64,
    suffix_hasher: Sha256,
    inner_ctx_bytes: u64,
    inner_ctx_lines: u64,
    inner_ctx_hasher: Sha256,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LineRegionDigestSummary {
    total_bytes: u64,
    total_lines: u64,
    prefix_bytes: u64,
    prefix_sha256: [u8; 32],
    suffix_bytes: u64,
    suffix_sha256: [u8; 32],
    inner_ctx_bytes: u64,
    inner_ctx_lines: u64,
    inner_ctx_sha256: [u8; 32],
}

impl StreamingLineRegionDigest {
    pub(super) fn new(prefix_lines: u64, suffix_skip_lines: u64, inner_ctx_offsets: Vec<u64>) -> Self {
        Self {
            prefix_lines,
            suffix_skip_lines,
            inner_ctx_offsets,
            inner_ctx_cursor: 0,
            current_line: 0,
            total_bytes: 0,
            last_byte: None,
            prefix_bytes: 0,
            prefix_hasher: Sha256::new(),
            suffix_bytes: 0,
            suffix_hasher: Sha256::new(),
            inner_ctx_bytes: 0,
            inner_ctx_lines: 0,
            inner_ctx_hasher: Sha256::new(),
        }
    }

    pub(super) fn feed(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(chunk.len() as u64);
        self.last_byte = chunk.last().copied();

        let mut pos = 0usize;
        while pos < chunk.len() {
            let line_idx = self.current_line;
            let (seg, ended_line) = match chunk[pos..].iter().position(|&b| b == b'\n') {
                Some(nl_rel) => {
                    let end = pos + nl_rel + 1;
                    let slice = &chunk[pos..end];
                    pos = end;
                    self.current_line = self.current_line.saturating_add(1);
                    (slice, true)
                }
                None => {
                    let slice = &chunk[pos..];
                    pos = chunk.len();
                    (slice, false)
                }
            };

            if line_idx < self.prefix_lines {
                self.prefix_bytes = self.prefix_bytes.saturating_add(seg.len() as u64);
                self.prefix_hasher.update(seg);
            } else if line_idx >= self.suffix_skip_lines {
                self.suffix_bytes = self.suffix_bytes.saturating_add(seg.len() as u64);
                self.suffix_hasher.update(seg);
            } else {
                let rel_in_core = line_idx - self.prefix_lines;
                while self
                    .inner_ctx_offsets
                    .get(self.inner_ctx_cursor)
                    .is_some_and(|&off| off < rel_in_core)
                {
                    self.inner_ctx_cursor += 1;
                }
                if self.inner_ctx_offsets.get(self.inner_ctx_cursor) == Some(&rel_in_core) {
                    self.inner_ctx_bytes = self.inner_ctx_bytes.saturating_add(seg.len() as u64);
                    self.inner_ctx_hasher.update(seg);
                    if ended_line {
                        self.inner_ctx_lines = self.inner_ctx_lines.saturating_add(1);
                        self.inner_ctx_hasher.update(b"\0");
                        self.inner_ctx_cursor += 1;
                    }
                }
            }
        }
    }

    pub(super) fn finish(self) -> LineRegionDigestSummary {
        let total_lines = if self.total_bytes == 0 {
            0
        } else if self.last_byte == Some(b'\n') {
            self.current_line
        } else {
            self.current_line.saturating_add(1)
        };
        LineRegionDigestSummary {
            total_bytes: self.total_bytes,
            total_lines,
            prefix_bytes: self.prefix_bytes,
            prefix_sha256: self.prefix_hasher.finalize(),
            suffix_bytes: self.suffix_bytes,
            suffix_sha256: self.suffix_hasher.finalize(),
            inner_ctx_bytes: self.inner_ctx_bytes,
            inner_ctx_lines: self.inner_ctx_lines,
            inner_ctx_sha256: self.inner_ctx_hasher.finalize(),
        }
    }
}

/// 流式扫描隔离副本生成的补丁结果文件，验证所有未选区域与上下文行逐字节保真（P0-R6-01 / P0-R6-02）
pub(super) fn verify_discard_result_unselected_bytes_streaming(
    result_path: &Path,
    orig_summary: &LineRegionDigestSummary,
    spec: &HunkDiscardUnselectedSpec,
    cancel: Option<&CancellationToken>,
    display_label: &str,
) -> Result<(), AppError> {
    let expected_result_lines = orig_summary
        .total_lines
        .checked_sub(spec.changed_new_lines)
        .and_then(|v| v.checked_add(spec.changed_old_lines))
        .ok_or_else(|| {
            AppError::invalid_input(format!(
                "目标文件 '{display_label}' 的未选区间行数校验发生下溢或溢出，已拒绝发布并保留原文件"
            ))
        })?;

    let result_suffix_skip = spec.prefix_lines.saturating_add(spec.changed_old_lines);
    let mut analyzer = StreamingLineRegionDigest::new(
        spec.prefix_lines,
        result_suffix_skip,
        spec.result_inner_ctx_offsets.clone(),
    );
    let mut file = fs::File::open(result_path).map_err(|err| {
        AppError::io_error(format!(
            "打开隔离副本结果文件校验未选区域失败（原文件 '{display_label}' 已完整保留）: {err}"
        ))
    })?;
    let mut buf = vec![0u8; HUNK_DISCARD_STREAM_CHUNK];
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("校验局部撤销结果 '{display_label}' 未选字节已取消（原文件已保留）"),
                None,
                None,
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => analyzer.feed(&buf[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "流式读取隔离副本结果校验未选字节失败（原文件 '{display_label}' 已完整保留）: {err}"
                )));
            }
        }
    }

    let result_summary = analyzer.finish();
    let bounds_ok = orig_summary
        .prefix_bytes
        .saturating_add(orig_summary.suffix_bytes)
        <= result_summary.total_bytes;
    let lines_ok = result_summary.total_lines == expected_result_lines;
    let prefix_ok = result_summary.prefix_bytes == orig_summary.prefix_bytes
        && result_summary.prefix_sha256 == orig_summary.prefix_sha256;
    let suffix_ok = result_summary.suffix_bytes == orig_summary.suffix_bytes
        && result_summary.suffix_sha256 == orig_summary.suffix_sha256;
    let inner_ctx_ok = result_summary.inner_ctx_bytes == orig_summary.inner_ctx_bytes
        && result_summary.inner_ctx_lines == orig_summary.inner_ctx_lines
        && result_summary.inner_ctx_sha256 == orig_summary.inner_ctx_sha256;

    if !bounds_ok || !lines_ok || !prefix_ok || !suffix_ok || !inner_ctx_ok {
        return Err(AppError::invalid_input(format!(
            "检测到局部撤销补丁在隔离副本中改写了目标文件 '{display_label}' 的未选区域或未修改上下文行字节（例如自动行尾 LF/CRLF 重写或自定义过滤器生效），为保护未选内容已拒绝发布并完整保留原文件，请改用文件级恢复或手动编辑"
        )));
    }
    Ok(())
}

/// 托管同目录独占临时文件句柄的 RAII 守卫：在原子替换成功移交前任何失败或取消均安全清理，绝不误删原文件
struct HunkDiscardTempGuard<'a> {
    pinned_parent: &'a PinnedDirectoryHandle,
    tmp_name: String,
    tmp_identity: FileIdentity,
    tmp_file: Option<fs::File>,
    armed: bool,
}

impl<'a> HunkDiscardTempGuard<'a> {
    fn new(
        pinned_parent: &'a PinnedDirectoryHandle,
        tmp_name: String,
        tmp_identity: FileIdentity,
        tmp_file: fs::File,
    ) -> Self {
        Self {
            pinned_parent,
            tmp_name,
            tmp_identity,
            tmp_file: Some(tmp_file),
            armed: true,
        }
    }

    fn file_mut(&mut self) -> &mut fs::File {
        self.tmp_file
            .as_mut()
            .expect("hunk discard temp file present while armed")
    }

    fn take_for_replace(mut self) -> fs::File {
        self.armed = false;
        self.tmp_file
            .take()
            .expect("hunk discard temp file present at replace handoff")
    }
}

impl Drop for HunkDiscardTempGuard<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let cleanup_res = if let Some(file) = self.tmp_file.take() {
            self.pinned_parent.dispose_open_child_file_handle(
                &self.tmp_name,
                self.tmp_identity,
                file,
            )
        } else {
            self.pinned_parent
                .unlink_child_if_identity_matches(&self.tmp_name, self.tmp_identity)
        };
        if let Err(err) = cleanup_res {
            eprintln!(
                "[turret][hunk-discard] 清理局部撤销临时文件 '{}' 失败（已保留路径）: {err}",
                self.pinned_parent.path().join(&self.tmp_name).display()
            );
        }
    }
}

/// 测试专用：向同目录临时文件发布写入底层 `Write::write` 注入部分写入后的真实 I/O 故障（如 `ENOSPC` / `EDQUOT`，P0-R5-02 / P2-R6-01）
pub(super) struct HunkDiscardPublishIoInjector {
    /// 实际允许写入底层临时文件的字节配额（>0 时真实写入部分字节后再于底层 `write` 返回错误，完整覆盖部分写入失败路径）
    pub(super) fail_after_bytes: usize,
    pub(super) make_error: Box<dyn FnOnce() -> std::io::Error + Send + 'static>,
}

/// 包装真实 `Write` 以在写入达到配额后于底层 `Write::write` 注入可返回 I/O 错误，使错误统一流经生产 `copy_stream_cancellable` 错误处理路径（P2-R6-01）
struct FaultInjectingWriter<'a, W: Write> {
    inner: &'a mut W,
    remaining_quota: usize,
    make_error: Option<Box<dyn FnOnce() -> std::io::Error + Send + 'static>>,
}

impl<W: Write> Write for FaultInjectingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining_quota > 0 {
            let allowed = buf.len().min(self.remaining_quota);
            let written = self.inner.write(&buf[..allowed])?;
            self.remaining_quota = self.remaining_quota.saturating_sub(written);
            return Ok(written);
        }
        if let Some(make_err) = self.make_error.take() {
            return Err(make_err());
        }
        Err(std::io::Error::new(
            ErrorKind::WriteZero,
            "injected write failure after partial write",
        ))
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// 隔离副本应用反向补丁与安全发布所需上下文参数（常规已跟踪文本文件）
pub(super) struct IsolatedHunkDiscardParams<'a> {
    pub(super) ctx: &'a WriteContext,
    pub(super) handle: &'a RepoHandle,
    pub(super) session_token: &'a RepoSessionToken,
    pub(super) extra_envs: &'a [(OsString, OsString)],
    pub(super) rel_path: &'a Path,
    pub(super) canonical_repo_path: &'a str,
    pub(super) orig_identity: FileIdentity,
    pub(super) source_anchor: &'a HunkWriteSourceAnchor,
    pub(super) git_apply_args: &'a [&'static str],
    pub(super) unselected_spec: &'a HunkDiscardUnselectedSpec,
    pub(super) patch_guard: &'a PatchTempFileGuard,
    pub(super) before_apply_spawn_hook: Option<HunkBeforeApplySpawnHook>,
    pub(super) after_temp_prepared_hook: Option<HunkBeforeApplySpawnHook>,
    pub(super) inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
}

/// 隔离副本反向创建与禁止覆盖发布所需上下文参数（已删除文本文件，P1-R6-03）
pub(super) struct IsolatedHunkDiscardRecreateParams<'a> {
    pub(super) ctx: &'a WriteContext,
    pub(super) handle: &'a RepoHandle,
    pub(super) session_token: &'a RepoSessionToken,
    pub(super) extra_envs: &'a [(OsString, OsString)],
    pub(super) rel_path: &'a Path,
    pub(super) canonical_repo_path: &'a str,
    pub(super) source_anchor: &'a HunkWriteSourceAnchor,
    pub(super) git_apply_args: &'a [&'static str],
    pub(super) patch_guard: &'a PatchTempFileGuard,
    pub(super) before_apply_spawn_hook: Option<HunkBeforeApplySpawnHook>,
    pub(super) after_temp_prepared_hook: Option<HunkBeforeApplySpawnHook>,
    pub(super) inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
}

/// 将相对路径的正常段拼接为 Git 使用的正斜杠 `OsString` 路径规格
fn git_slash_path_spec(rel_path: &Path) -> OsString {
    let mut out = OsString::new();
    let mut first = true;
    for comp in rel_path.components() {
        if let Component::Normal(seg) = comp {
            if !first {
                out.push("/");
            }
            first = false;
            out.push(seg);
        }
    }
    out
}

/// 流式将已打开源文件分块同时写入主目标与可选副本流，并可选同步喂入未选区域行哈希器（块间检查取消）
fn copy_stream_cancellable_tee<W: Write>(
    src: &mut fs::File,
    dst: &mut W,
    mut secondary_dst: Option<&mut fs::File>,
    mut observer: Option<&mut StreamingLineRegionDigest>,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> std::io::Result<u64> {
    let mut buf = vec![0u8; HUNK_DISCARD_STREAM_CHUNK];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(std::io::Error::new(
                ErrorKind::Interrupted,
                format!("流式写入 '{label}' 已取消"),
            ));
        }
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(ref mut obs) = observer {
                    obs.feed(&buf[..n]);
                }
                dst.write_all(&buf[..n])?;
                if let Some(ref mut sec) = secondary_dst {
                    sec.write_all(&buf[..n])?;
                }
                total = total.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

/// 流式将已打开源文件分块复制到任意目标写入流，可选同步喂入未选区域行哈希器（块间检查取消）
fn copy_stream_cancellable<W: Write>(
    src: &mut fs::File,
    dst: &mut W,
    observer: Option<&mut StreamingLineRegionDigest>,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> std::io::Result<u64> {
    copy_stream_cancellable_tee(src, dst, None, observer, cancel, label)
}

/// 流式计算已打开常规文件完整字节长度与 SHA-256（支持读取中取消，用于耗时准备后、原子替换前复核原文件正文，P0-R7-04）
fn hash_open_file_exact_cancellable(
    file: &mut fs::File,
    cancel: Option<&CancellationToken>,
    op_id: &str,
    label: &str,
) -> Result<(u64, [u8; 32]), AppError> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HUNK_DISCARD_STREAM_CHUNK];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                Some(op_id.to_string()),
                format!("最终复核原文件 '{label}' 内容已取消（原文件已完整保留）"),
                None,
                None,
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total = total.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "最终复核原文件 '{label}' 内容读取失败（已拒绝替换并保留原文件）: {err}"
                )));
            }
        }
    }
    Ok((total, hasher.finalize()))
}

/// 复制从仓库根目录到目标文件现存祖先目录沿途的 `.gitattributes` 常规文件到隔离工作区（私有 `0600` 副本）：
/// - P1-R7-02：目标文件本身为根目录或嵌套 `.gitattributes` 时直接跳过，复用已建立副本（或重建路径保持初始缺失），绝不二次独占创建导致 `AlreadyExists`；
/// - P1-R7-03：记录工作区中缺失（`NotFound` / `NotADirectory`）的祖先 `.gitattributes` 相对路径并返回，供后续从 Index 回退加载，保证与真实 Git 属性语义一致。
fn copy_ancestor_gitattributes_to_sandbox(
    worktree_root: &Path,
    sandbox_wt: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<Vec<PathBuf>, AppError> {
    let case_sensitive = platform::is_dir_case_sensitive(worktree_root);
    let mut ancestor_dirs: Vec<PathBuf> = vec![PathBuf::new()];
    let mut cur = PathBuf::new();
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    for seg in components.iter().take(components.len().saturating_sub(1)) {
        cur.push(seg);
        ancestor_dirs.push(cur.clone());
    }

    let mut missing_in_worktree: Vec<PathBuf> = Vec::new();
    for rel_dir in ancestor_dirs {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                "准备局部撤销隔离副本属性文件已取消",
                None,
                None,
            ));
        }
        let rel_attr = if rel_dir.as_os_str().is_empty() {
            PathBuf::from(".gitattributes")
        } else {
            rel_dir.join(".gitattributes")
        };
        // P1-R7-02：目标本身为 `.gitattributes`（根目录或任意子目录）时跳过重复创建，直接复用既有目标副本或保持新建前缺失态
        let same_as_target = rel_attr == rel_path
            || (!case_sensitive
                && rel_attr
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&rel_path.to_string_lossy()));
        if same_as_target {
            continue;
        }

        let src_dir = if rel_dir.as_os_str().is_empty() {
            worktree_root.to_path_buf()
        } else {
            worktree_root.join(&rel_dir)
        };
        let src_attr = src_dir.join(".gitattributes");
        let meta = match fs::symlink_metadata(&src_attr) {
            Ok(m) => m,
            Err(err) if matches!(err.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                missing_in_worktree.push(rel_attr);
                continue;
            }
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取属性文件 '{}' 元数据失败: {err}",
                    src_attr.display()
                )));
            }
        };
        if meta.file_type().is_symlink()
            || platform::is_symlink_or_reparse_point(&src_attr).unwrap_or(true)
            || !meta.file_type().is_file()
        {
            continue;
        }
        let dst_dir = if rel_dir.as_os_str().is_empty() {
            sandbox_wt.to_path_buf()
        } else {
            sandbox_wt.join(&rel_dir)
        };
        fs::create_dir_all(&dst_dir).map_err(|err| {
            AppError::io_error(format!(
                "创建局部撤销隔离副本目录 '{}' 失败: {err}",
                dst_dir.display()
            ))
        })?;
        let mut src_f = fs::File::open(&src_attr).map_err(|err| {
            AppError::io_error(format!(
                "打开属性文件 '{}' 失败: {err}",
                src_attr.display()
            ))
        })?;
        let dst_attr = dst_dir.join(".gitattributes");
        let mut dst_f = platform::create_private_file_new(&dst_attr).map_err(|err| {
            AppError::io_error(format!("写入隔离副本 .gitattributes 失败: {err}"))
        })?;
        copy_stream_cancellable(&mut src_f, &mut dst_f, None, cancel, ".gitattributes").map_err(
            |err| {
                if err.kind() == ErrorKind::Interrupted
                    && cancel.is_some_and(CancellationToken::is_cancelled)
                {
                    AppError::cancelled(None, "复制隔离副本 .gitattributes 已取消", None, None)
                } else {
                    AppError::io_error(format!("复制隔离副本 .gitattributes 失败: {err}"))
                }
            },
        )?;
    }

    Ok(missing_in_worktree)
}

/// 构造严格遵循 D0 隔离约束（禁 Split Index、禁 fsmonitor、禁外部 Hook、`GIT_OPTIONAL_LOCKS=0`、`GIT_NO_LAZY_FETCH=1`）的只读辅助 Git 命令
fn build_sandbox_readonly_git_command(
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
    empty_hooks_dir: &Path,
    extra_global_args: &[OsString],
    sub_args: &[OsString],
) -> std::process::Command {
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(empty_hooks_dir));

    let mut all_args = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.splitIndex=false"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        OsString::from("core.quotePath=false"),
        OsString::from("-c"),
        OsString::from("color.ui=false"),
    ];
    all_args.extend(extra_global_args.iter().cloned());
    all_args.extend(sub_args.iter().cloned());

    let arg_refs: Vec<&OsStr> = all_args.iter().map(OsString::as_os_str).collect();
    let runner = ProcessRunner::new(ctx.env_state.clone())
        .with_extra_envs(ctx.git_env_overrides.clone());
    let d0_isolated = runner.is_d0_isolated();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(&ctx.worktree_root),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(&ctx.worktree_root));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    } else {
        cmd.env_remove("GIT_COMMON_DIR");
    }
    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);
    cmd
}

/// P1-R7-03：工作区缺失祖先 `.gitattributes` 时，严格按 D0 规则只读回退读取真实 Index（stage 0 常规文件）中的有效属性并写入隔离工作区，
/// 确保整目录删除或缺失属性文件场景下的反向创建/撤销与真实 Git 检出语义（如 CRLF/LF）完全一致。
async fn populate_missing_index_gitattributes_to_sandbox(
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
    sandbox_dir: &ExclusiveTempDir,
    sandbox_wt: &Path,
    missing_rel_attrs: &[PathBuf],
) -> Result<(), AppError> {
    if missing_rel_attrs.is_empty() {
        return Ok(());
    }
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "从 Index 加载回退祖先 .gitattributes 已取消",
    )?;

    let empty_hooks_dir = sandbox_dir.path().join("empty-hooks");
    fs::create_dir_all(&empty_hooks_dir).map_err(|err| {
        AppError::io_error(format!("创建索引属性回退隔离空 Hook 目录失败: {err}"))
    })?;
    let _ = platform::set_private_dir_permissions(&empty_hooks_dir);

    let mut sub_args = vec![
        OsString::from("ls-files"),
        OsString::from("--stage"),
        OsString::from("-z"),
        OsString::from("--"),
    ];
    for rel_attr in missing_rel_attrs {
        sub_args.push(git_slash_path_spec(rel_attr));
    }

    let runner = ProcessRunner::new(ctx.env_state.clone())
        .with_extra_envs(ctx.git_env_overrides.clone());
    let ls_cmd =
        build_sandbox_readonly_git_command(ctx, extra_envs, &empty_hooks_dir, &[], &sub_args);
    let ls_out = runner
        .run_command(ls_cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
        .await?;
    if ls_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "从 Index 查询祖先 .gitattributes 已取消",
            None,
            None,
        ));
    }
    if !ls_out.success {
        return Err(classify_git_write_error(
            &ls_out,
            &ctx.git_dir,
            &ctx.operation_id,
            "git ls-files --stage (.gitattributes fallback)",
        ));
    }

    // 解析 stage 0 常规文件（100644/100755）条目并逐项读取其 Index blob 写入隔离工作区
    let mut to_restore: Vec<(PathBuf, String)> = Vec::new();
    for rec in ls_out.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab_pos) = rec.iter().position(|&b| b == b'\t') else {
            continue;
        };
        let header = std::str::from_utf8(&rec[..tab_pos]).unwrap_or("");
        let mut fields = header.split_ascii_whitespace();
        let (Some(mode_s), Some(oid_s), Some(stage_s)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if stage_s != "0" {
            continue;
        }
        let Ok(mode) = u32::from_str_radix(mode_s, 8) else {
            continue;
        };
        if mode != 0o100644 && mode != 0o100755 {
            continue;
        }
        let raw_path = &rec[tab_pos + 1..];
        let rel_attr = platform::path_buf_from_raw_bytes(raw_path).map_err(|err| {
            AppError::io_error(format!("解析 Index 祖先 .gitattributes 路径失败: {err}"))
        })?;
        to_restore.push((rel_attr, oid_s.to_ascii_lowercase()));
    }

    for (rel_attr, blob_oid) in to_restore {
        check_cancelled(
            ctx.cancel.as_ref(),
            &ctx.operation_id,
            "从 Index 读取回退祖先 .gitattributes 内容已取消",
        )?;
        let cat_args = [
            OsString::from("cat-file"),
            OsString::from("blob"),
            OsString::from(&blob_oid),
        ];
        let cat_cmd =
            build_sandbox_readonly_git_command(ctx, extra_envs, &empty_hooks_dir, &[], &cat_args);
        let cat_out = runner
            .run_command(cat_cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
            .await?;
        if cat_out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                "读取 Index 祖先 .gitattributes blob 已取消",
                None,
                None,
            ));
        }
        if !cat_out.success {
            return Err(classify_git_write_error(
                &cat_out,
                &ctx.git_dir,
                &ctx.operation_id,
                "git cat-file blob (.gitattributes fallback)",
            ));
        }

        let dst_attr = sandbox_wt.join(&rel_attr);
        let payload = cat_out.stdout;
        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            if let Some(parent) = dst_attr.parent() {
                fs::create_dir_all(parent).map_err(|err| {
                    AppError::io_error(format!(
                        "创建隔离副本 Index 属性目录 '{}' 失败: {err}",
                        parent.display()
                    ))
                })?;
            }
            let mut f = platform::create_private_file_new(&dst_attr).map_err(|err| {
                AppError::io_error(format!(
                    "写入隔离副本 Index 回退 .gitattributes '{}' 失败: {err}",
                    dst_attr.display()
                ))
            })?;
            f.write_all(&payload).map_err(|err| {
                AppError::io_error(format!(
                    "写入隔离副本 Index 回退 .gitattributes 内容失败: {err}"
                ))
            })?;
            Ok(())
        })
        .await
        .map_err(|err| AppError::internal_error(format!("写入 Index 属性回退文件任务失败: {err}")))??;
    }

    Ok(())
}

/// P0-R7-01：补充结果文件的 Git 规范化（clean）内容保真校验：
/// - 若原文件或结果文件命中了任何实际生效的 Git clean/转换规则（`clean(orig) != orig` 或 `clean(result) != result`），
///   则把 `clean(orig)` 导出到完全无属性、无过滤器、无行尾转换的纯净独立目录中应用同一份反向补丁，
///   确认结果文件经 Git 规范化后的 blob OID 与“选中 Hunk 在规范化内容上产生的预期结果”严格一致；
/// - 即使存在改变行坐标映射的过滤器使物理行巧合通过未选区间校验，此处仍 100% 捕获并安全拒绝且保留原文件。
#[allow(clippy::too_many_arguments)]
async fn verify_discard_result_normalized_content_matches(
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
    sandbox_dir: &ExclusiveTempDir,
    rel_path: &Path,
    orig_copy_path: &Path,
    sandbox_result_path: &Path,
    patch_guard: &PatchTempFileGuard,
    display_label: &str,
) -> Result<(), AppError> {
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "校验局部撤销结果规范化内容已取消（原文件已保留）",
    )?;

    let empty_hooks_dir = sandbox_dir.path().join("empty-hooks");
    let norm_objects_dir = sandbox_dir.path().join("norm-objects");
    fs::create_dir_all(&empty_hooks_dir).map_err(|err| {
        AppError::io_error(format!("创建规范化校验空 Hook 目录失败: {err}"))
    })?;
    let _ = platform::set_private_dir_permissions(&empty_hooks_dir);
    fs::create_dir_all(&norm_objects_dir).map_err(|err| {
        AppError::io_error(format!("创建规范化校验隔离对象目录失败: {err}"))
    })?;

    let runner = ProcessRunner::new(ctx.env_state.clone())
        .with_extra_envs(ctx.git_env_overrides.clone());
    let mut path_flag = OsString::from("--path=");
    path_flag.push(git_slash_path_spec(rel_path));
    let real_objects_dir = ctx.common_dir.join("objects");

    let run_hash_object = |write_to_norm_obj: bool,
                           use_filters: bool,
                           file_path: &Path|
     -> std::process::Command {
        let mut extra_global = Vec::new();
        if write_to_norm_obj {
            extra_global.extend([
                OsString::from("-c"),
                OsString::from("core.compression=0"),
                OsString::from("-c"),
                OsString::from("core.looseCompression=0"),
            ]);
        }
        let mut sub_args = vec![OsString::from("hash-object")];
        if write_to_norm_obj {
            sub_args.push(OsString::from("-w"));
        }
        if use_filters {
            sub_args.push(path_flag.clone());
        } else {
            sub_args.push(OsString::from("--no-filters"));
        }
        sub_args.push(OsString::from("--"));
        sub_args.push(path_for_git_env(file_path));

        let mut cmd = build_sandbox_readonly_git_command(
            ctx,
            extra_envs,
            &empty_hooks_dir,
            &extra_global,
            &sub_args,
        );
        if write_to_norm_obj {
            cmd.env("GIT_OBJECT_DIRECTORY", path_for_git_env(&norm_objects_dir));
            cmd.env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                path_for_git_env(&real_objects_dir),
            );
        }
        cmd
    };

    let parse_oid = |out: &crate::env_fix::CommandOutput, stage: &str| -> Result<String, AppError> {
        if out.cancelled {
            return Err(AppError::cancelled(
                Some(ctx.operation_id.clone()),
                format!("规范化保真校验（{stage}）已取消（原文件已保留）"),
                None,
                None,
            ));
        }
        if !out.success {
            return Err(AppError::invalid_input(format!(
                "目标文件 '{display_label}' 在规范化保真校验（{stage}）阶段失败，已拒绝发布并保留原文件: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let oid = String::from_utf8_lossy(&out.stdout)
            .trim()
            .to_ascii_lowercase();
        if oid.len() < 40 || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AppError::invalid_input(format!(
                "目标文件 '{display_label}' 规范化校验（{stage}）返回非法对象摘要，已拒绝发布并保留原文件"
            )));
        }
        Ok(oid)
    };

    let orig_raw_out = runner
        .run_command(
            run_hash_object(false, false, orig_copy_path),
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?;
    let orig_raw_oid = parse_oid(&orig_raw_out, "orig-raw")?;

    let orig_clean_out = runner
        .run_command(
            run_hash_object(true, true, orig_copy_path),
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?;
    let orig_clean_oid = parse_oid(&orig_clean_out, "orig-clean")?;

    let result_raw_out = runner
        .run_command(
            run_hash_object(false, false, sandbox_result_path),
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?;
    let result_raw_oid = parse_oid(&result_raw_out, "result-raw")?;

    let result_clean_out = runner
        .run_command(
            run_hash_object(false, true, sandbox_result_path),
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?;
    let result_clean_oid = parse_oid(&result_clean_out, "result-clean")?;

    // 若原文件与结果文件均与各自 Git 规范化内容严格字节恒等，则不存在任何行映射或内容转换，无需二次应用补丁
    if orig_clean_oid == orig_raw_oid && result_clean_oid == result_raw_oid {
        return Ok(());
    }

    // 存在实际生效的 Git 内容转换：从隔离对象库导出 clean(orig)，在完全关闭转换的非仓库纯净目录中应用同一份反向补丁
    let cat_args = [
        OsString::from("cat-file"),
        OsString::from("blob"),
        OsString::from(&orig_clean_oid),
    ];
    let mut cat_cmd =
        build_sandbox_readonly_git_command(ctx, extra_envs, &empty_hooks_dir, &[], &cat_args);
    cat_cmd.env("GIT_OBJECT_DIRECTORY", path_for_git_env(&norm_objects_dir));
    cat_cmd.env(
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        path_for_git_env(&real_objects_dir),
    );
    let cat_out = runner
        .run_command(cat_cmd, ctx.cancel.as_ref(), Some(WRITE_GIT_TIMEOUT))
        .await?;
    if cat_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "读取规范化原内容已取消（原文件已保留）",
            None,
            None,
        ));
    }
    if !cat_out.success {
        return Err(AppError::invalid_input(format!(
            "读取目标文件 '{display_label}' 规范化内容失败，已拒绝发布并保留原文件: {}",
            String::from_utf8_lossy(&cat_out.stderr).trim()
        )));
    }

    let clean_wt = sandbox_dir.path().join("clean-wt");
    let clean_target = clean_wt.join(rel_path);
    let empty_cfg = sandbox_dir.path().join("empty.gitconfig");
    let empty_attr = sandbox_dir.path().join("empty.gitattributes");
    let clean_bytes = cat_out.stdout;
    let clean_wt_c = clean_wt.clone();
    let clean_target_c = clean_target.clone();
    let empty_cfg_c = empty_cfg.clone();
    let empty_attr_c = empty_attr.clone();
    tokio::task::spawn_blocking(move || -> Result<(), AppError> {
        fs::create_dir_all(&clean_wt_c)
            .map_err(|err| AppError::io_error(format!("创建规范化比对目录失败: {err}")))?;
        if let Some(p) = clean_target_c.parent() {
            fs::create_dir_all(p)
                .map_err(|err| AppError::io_error(format!("创建规范化比对父目录失败: {err}")))?;
        }
        let mut f = platform::create_private_file_new(&clean_target_c)
            .map_err(|err| AppError::io_error(format!("创建规范化比对文件失败: {err}")))?;
        f.write_all(&clean_bytes)
            .map_err(|err| AppError::io_error(format!("写入规范化比对文件失败: {err}")))?;
        let _ = platform::create_private_file_new(&empty_cfg_c);
        let _ = platform::create_private_file_new(&empty_attr_c);
        Ok(())
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备规范化比对目录任务失败: {err}")))??;

    let patch_open_path = patch_guard.file_path().to_path_buf();
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&patch_open_path))
        .await
        .map_err(|err| AppError::internal_error(format!("打开临时补丁文件任务失败: {err}")))?
        .map_err(|err| AppError::io_error(format!("打开临时补丁文件失败: {err}")))?;

    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));
    let mut attr_kv = OsString::from("core.attributesFile=");
    attr_kv.push(path_for_git_env(&empty_attr));
    let pure_args = [
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.autocrlf=false"),
        OsString::from("-c"),
        OsString::from("core.safecrlf=false"),
        OsString::from("-c"),
        OsString::from("core.eol=lf"),
        OsString::from("-c"),
        OsString::from("core.splitIndex=false"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        attr_kv,
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("apply.whitespace=nowarn"),
        OsString::from("apply"),
        OsString::from("--reverse"),
    ];
    let pure_arg_refs: Vec<&OsStr> = pure_args.iter().map(OsString::as_os_str).collect();
    let mut pure_cmd = runner.build_git_std_command(
        None,
        &pure_arg_refs,
        Some(&clean_wt),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    pure_cmd.env_remove("GIT_DIR");
    pure_cmd.env_remove("GIT_WORK_TREE");
    pure_cmd.env_remove("GIT_COMMON_DIR");
    pure_cmd.env_remove("GIT_INDEX_FILE");
    pure_cmd.env("GIT_CEILING_DIRECTORIES", path_for_git_env(sandbox_dir.path()));
    pure_cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    pure_cmd.env("GIT_CONFIG_GLOBAL", path_for_git_env(&empty_cfg));
    pure_cmd.env("GIT_OPTIONAL_LOCKS", "0");
    pure_cmd.env("GIT_NO_LAZY_FETCH", "1");
    if runner.is_d0_isolated() {
        apply_d0_isolation_auth_env_lockdown(&mut pure_cmd);
    }
    platform::strip_unconfigured_inherited_git_env(&mut pure_cmd);

    let pure_out = run_command_with_stdin_file(
        &ctx.env_state,
        pure_cmd,
        stdin_file,
        ctx.cancel.as_ref(),
        Some(WRITE_GIT_TIMEOUT),
    )
    .await?;
    if pure_out.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "规范化空间反向补丁保真校验已取消（原文件已保留）",
            None,
            None,
        ));
    }
    if !pure_out.success {
        return Err(AppError::invalid_input(format!(
            "目标文件 '{display_label}' 在 Git 规范化内容上无法等价应用选中 Hunk 的反向补丁，已拒绝发布并保留原文件: {}",
            String::from_utf8_lossy(&pure_out.stderr).trim()
        )));
    }

    let expected_clean_out = runner
        .run_command(
            run_hash_object(false, false, &clean_target),
            ctx.cancel.as_ref(),
            Some(WRITE_GIT_TIMEOUT),
        )
        .await?;
    let expected_clean_oid = parse_oid(&expected_clean_out, "expected-clean")?;

    if result_clean_oid != expected_clean_oid {
        return Err(AppError::invalid_input(format!(
            "检测到局部撤销结果经 Git 规范化（clean）后的内容与在规范化基准上撤销选中 Hunk 的预期结果不一致（目标 '{display_label}' 可能受到改变行映射的过滤器或有损转换影响），为防止未选内容永久丢失已拒绝发布并完整保留原文件"
        )));
    }

    Ok(())
}

/// 在隔离副本工作区上执行 `git apply --reverse`（完全禁用 Split Index 与外部 Hook，不触碰真实工作区与真实 Index，P0-R6-03 / P0-R6-04）
async fn run_git_apply_reverse_in_sandbox(
    ctx: &WriteContext,
    extra_envs: &[(OsString, OsString)],
    sandbox_dir: &ExclusiveTempDir,
    sandbox_wt: &Path,
    git_apply_args: &[&'static str],
    patch_guard: &PatchTempFileGuard,
) -> Result<(), AppError> {
    let empty_hooks_dir = sandbox_dir.path().join("empty-hooks");
    fs::create_dir_all(&empty_hooks_dir).map_err(|err| {
        AppError::io_error(format!("创建局部撤销隔离空 Hook 目录失败: {err}"))
    })?;
    let _ = platform::set_private_dir_permissions(&empty_hooks_dir);

    let patch_open_path = patch_guard.file_path().to_path_buf();
    let stdin_file = tokio::task::spawn_blocking(move || fs::File::open(&patch_open_path))
        .await
        .map_err(|err| AppError::internal_error(format!("打开临时补丁文件任务失败: {err}")))?
        .map_err(|err| AppError::io_error(format!("打开临时补丁文件失败: {err}")))?;

    let dummy_index = sandbox_dir.path().join("dummy.index");
    let mut hooks_kv = OsString::from("core.hooksPath=");
    hooks_kv.push(path_for_git_env(&empty_hooks_dir));

    let mut apply_args = vec![
        OsString::from("--no-optional-locks"),
        OsString::from("--literal-pathspecs"),
        OsString::from("-c"),
        OsString::from("core.splitIndex=false"),
        OsString::from("-c"),
        OsString::from("core.fsmonitor=false"),
        OsString::from("-c"),
        hooks_kv,
        OsString::from("-c"),
        OsString::from("color.ui=false"),
        OsString::from("-c"),
        OsString::from("apply.whitespace=nowarn"),
        OsString::from("apply"),
    ];
    for flag in git_apply_args {
        apply_args.push(OsString::from(flag));
    }
    let arg_refs: Vec<&OsStr> = apply_args.iter().map(OsString::as_os_str).collect();

    let runner = ProcessRunner::new(ctx.env_state.clone())
        .with_extra_envs(ctx.git_env_overrides.clone());
    let d0_isolated = runner.is_d0_isolated();
    let mut cmd = runner.build_git_std_command(
        None,
        &arg_refs,
        Some(sandbox_wt),
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.env("GIT_DIR", path_for_git_env(&ctx.git_dir));
    cmd.env("GIT_WORK_TREE", path_for_git_env(sandbox_wt));
    cmd.env("GIT_INDEX_FILE", path_for_git_env(&dummy_index));
    if ctx.common_dir != ctx.git_dir {
        cmd.env("GIT_COMMON_DIR", path_for_git_env(&ctx.common_dir));
    } else {
        cmd.env_remove("GIT_COMMON_DIR");
    }
    if d0_isolated {
        apply_d0_isolation_auth_env_lockdown(&mut cmd);
    }
    platform::strip_unconfigured_inherited_git_env(&mut cmd);

    let output = run_command_with_stdin_file(
        &ctx.env_state,
        cmd,
        stdin_file,
        ctx.cancel.as_ref(),
        Some(WRITE_GIT_TIMEOUT),
    )
    .await?;

    if output.cancelled {
        return Err(AppError::cancelled(
            Some(ctx.operation_id.clone()),
            "git apply --reverse（隔离副本）已取消，原工作区文件已完整保留",
            None,
            None,
        ));
    }
    if !output.success {
        return Err(classify_git_write_error(
            &output,
            &ctx.git_dir,
            &ctx.operation_id,
            "git apply --reverse",
        ));
    }
    Ok(())
}

/// 记录本次已删除文件反向创建操作在真实工作区中新创建的单级空祖先目录及其身份（P2-R7-04）
struct CreatedAncestorDir {
    parent_path: PathBuf,
    dir_name: OsString,
    full_path: PathBuf,
    identity: FileIdentity,
}

/// 托管本次反向创建新建祖先目录的 RAII 清理守卫（P2-R7-04）：
/// - 仅在最终禁止覆盖发布成功后解除；
/// - 失败或取消时逆序核验每级目录节点身份且仅删除空目录（绝不删除非本次创建或非空目录）；
/// - 无法安全清理时保留目录并将准确残留路径与原因附在返回的错误说明中。
struct CreatedAncestorDirsGuard {
    created: Vec<CreatedAncestorDir>,
    armed: bool,
}

impl CreatedAncestorDirsGuard {
    fn new(created: Vec<CreatedAncestorDir>) -> Self {
        Self {
            created,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn cleanup_now(&mut self) -> Vec<String> {
        if !self.armed {
            return Vec::new();
        }
        self.armed = false;
        let mut residuals = Vec::new();
        for entry in self.created.iter().rev() {
            let res = platform::open_pinned_directory_nofollow(&entry.parent_path)
                .and_then(|pinned| pinned.rmdir_child_dir_nofollow(&entry.dir_name, entry.identity));
            match res {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => {
                    residuals.push(format!("'{}' ({err})", entry.full_path.display()));
                }
            }
        }
        residuals
    }

    fn cleanup_and_annotate(&mut self, mut err: AppError) -> AppError {
        let residuals = self.cleanup_now();
        if !residuals.is_empty() {
            err.message.push_str(&format!(
                "；同时未能安全清理本次新建的空目录（已保留残留目录）: {}",
                residuals.join(", ")
            ));
        }
        err
    }
}

impl Drop for CreatedAncestorDirsGuard {
    fn drop(&mut self) {
        let residuals = self.cleanup_now();
        if !residuals.is_empty() {
            eprintln!(
                "[turret][hunk-discard] 反向创建中止后未能清理本次新建目录（已保留）: {}",
                residuals.join(", ")
            );
        }
    }
}

/// 沿已验证常规祖先目录安全逐级创建缺失的父目录（绝不跟随符号链接/重解析点或穿透非目录阻挡文件，并记录本次新建目录供失败逆序清理，P1-R6-03 / P2-R7-04）
fn ensure_safe_parent_dirs_for_recreate(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    display_label: &str,
) -> Result<(PathBuf, CreatedAncestorDirsGuard), AppError> {
    let components: Vec<&OsStr> = rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(seg) => Some(seg),
            _ => None,
        })
        .collect();
    if components.is_empty() {
        return Err(AppError::invalid_input("目标工作区文件路径不能为空"));
    }

    let mut cur = canonical_worktree_root.to_path_buf();
    let mut created_dirs: Vec<CreatedAncestorDir> = Vec::new();
    for &seg in &components[..components.len() - 1] {
        let parent_dir = cur.clone();
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                let is_reparse = platform::is_symlink_or_reparse_point(&cur).map_err(|err| {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    guard.cleanup_and_annotate(AppError::io_error(format!(
                        "检查重建目标 '{display_label}' 祖先目录 '{}' 重解析点属性失败: {err}",
                        cur.display()
                    )))
                })?;
                if meta.file_type().is_symlink() || is_reparse || !meta.file_type().is_dir() {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    return Err(guard.cleanup_and_annotate(AppError::invalid_input(format!(
                        "目标 '{display_label}' 的祖先路径 '{}' 为符号链接或非目录文件，拒绝反向创建以防越界或覆盖",
                        cur.display()
                    ))));
                }
                let canon = fs::canonicalize(&cur).map_err(|err| {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    guard.cleanup_and_annotate(AppError::io_error(format!(
                        "规范化祖先目录 '{}' 失败: {err}",
                        cur.display()
                    )))
                })?;
                if !canon.starts_with(canonical_worktree_root) {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    return Err(guard.cleanup_and_annotate(AppError::invalid_input(format!(
                        "目标 '{display_label}' 的祖先目录逃逸出仓库工作区根目录，已拒绝反向创建"
                    ))));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::create_dir(&cur).map_err(|create_err| {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    guard.cleanup_and_annotate(AppError::io_error(format!(
                        "创建重建目标 '{display_label}' 缺失父目录 '{}' 失败: {create_err}",
                        cur.display()
                    )))
                })?;
                let dir_id = platform::symlink_file_identity(&cur).map_err(|id_err| {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    guard.cleanup_and_annotate(AppError::io_error(format!(
                        "读取新建祖先目录 '{}' 身份失败: {id_err}",
                        cur.display()
                    )))
                })?;
                created_dirs.push(CreatedAncestorDir {
                    parent_path: parent_dir,
                    dir_name: seg.to_os_string(),
                    full_path: cur.clone(),
                    identity: dir_id,
                });
                let canon = fs::canonicalize(&cur).map_err(|c_err| {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    guard.cleanup_and_annotate(AppError::io_error(format!(
                        "核验新建祖先目录 '{}' 失败: {c_err}",
                        cur.display()
                    )))
                })?;
                if !canon.starts_with(canonical_worktree_root) {
                    let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                    return Err(guard.cleanup_and_annotate(AppError::invalid_input(format!(
                        "新建祖先目录 '{}' 逃逸出仓库工作区根目录，已中止反向创建",
                        cur.display()
                    ))));
                }
            }
            Err(err) => {
                let mut guard = CreatedAncestorDirsGuard::new(std::mem::take(&mut created_dirs));
                return Err(guard.cleanup_and_annotate(AppError::io_error(format!(
                    "检查重建目标 '{display_label}' 祖先目录 '{}' 失败: {err}",
                    cur.display()
                ))));
            }
        }
    }
    Ok((cur, CreatedAncestorDirsGuard::new(created_dirs)))
}

/// 流式将已打开源文件分块写入目标流，同时计算精确写入字节长度与 SHA-256（O(1) 内存，供 Hunk Discard 发布前直接确定写后指纹，R2-08）
fn copy_stream_cancellable_hashed<W: Write>(
    src: &mut fs::File,
    dst: &mut W,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> std::io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HUNK_DISCARD_STREAM_CHUNK];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(std::io::Error::new(
                ErrorKind::Interrupted,
                format!("流式写入 '{label}' 已取消"),
            ));
        }
        match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                dst.write_all(&buf[..n])?;
                total = total.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok((total, hasher.finalize_hex()))
}

/// 统一写入隔离副本结果流至同目录私有临时文件，并返回实际写入内容的精确 `(byte_len, sha256_hex)`（P0-R5-02 / P2-R6-01 / R2-08）
fn copy_result_into_temp_file(
    sandbox_result_path: &Path,
    tmp_file: &mut fs::File,
    inject_publish_io_error: Option<HunkDiscardPublishIoInjector>,
    cancel: Option<&CancellationToken>,
    op_id: &str,
    target_disp: &str,
) -> Result<(u64, String), AppError> {
    let mut result_file = fs::File::open(sandbox_result_path).map_err(|err| {
        AppError::io_error(format!(
            "打开隔离副本补丁结果失败（原工作区文件 '{target_disp}' 与未选内容已完整保留）: {err}"
        ))
    })?;
    let copy_res = match inject_publish_io_error {
        Some(injector) => {
            let mut fault_writer = FaultInjectingWriter {
                inner: tmp_file,
                remaining_quota: injector.fail_after_bytes,
                make_error: Some(injector.make_error),
            };
            copy_stream_cancellable_hashed(&mut result_file, &mut fault_writer, cancel, target_disp)
        }
        None => copy_stream_cancellable_hashed(&mut result_file, tmp_file, cancel, target_disp),
    };
    copy_res.map_err(|err| {
        if err.kind() == ErrorKind::Interrupted
            && cancel.is_some_and(CancellationToken::is_cancelled)
        {
            AppError::cancelled(
                Some(op_id.to_string()),
                format!("写入局部撤销临时文件已取消（原工作区文件 '{target_disp}' 已完整保留）"),
                None,
                None,
            )
        } else {
            AppError::io_error(format!(
                "写入局部撤销临时文件失败（可能磁盘空间或配额不足；原工作区文件 '{target_disp}' 与未选内容已完整保留）: {err}"
            ))
        }
    })
}

/// 在隔离副本上执行常规已跟踪文本文件的单 Hunk 反向补丁、校验未选字节保真并同目录原子替换原工作区文件，
/// 直接返回原子发布内容的确定写后指纹（绝不在发布后重读磁盘，R2-08）
pub(super) async fn execute_isolated_hunk_discard(
    params: IsolatedHunkDiscardParams<'_>,
) -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
    let ctx = params.ctx;
    let rel_path = params.rel_path;
    let target_full_path = ctx.worktree_root.join(rel_path);
    let target_parent_dir = target_full_path
        .parent()
        .ok_or_else(|| AppError::invalid_input("目标工作区文件路径缺少父目录"))?
        .to_path_buf();
    let leaf_name = rel_path
        .file_name()
        .ok_or_else(|| AppError::invalid_input("目标工作区文件路径缺少文件名"))?
        .to_os_string();

    // 1. 钉住直接父目录，非跟随读取原文件权限、扩展属性/资源分支与文件级 ACL，并边流式复制到 `0700`/`0600` 隔离副本边计算未选区域逐字节摘要
    let wt_for_prep = ctx.worktree_root.clone();
    let parent_for_prep = target_parent_dir.clone();
    let leaf_for_prep = leaf_name.clone();
    let rel_for_prep = rel_path.to_path_buf();
    let orig_identity = params.orig_identity;
    let spec_for_prep = params.unselected_spec.clone();
    let cancel_for_prep = ctx.cancel.clone();
    let op_id_for_prep = ctx.operation_id.clone();

    let (sandbox_dir, orig_perms, orig_xattrs, orig_acl, orig_region_summary, missing_rel_attrs) =
        tokio::task::spawn_blocking(move || {
            let pinned_parent = platform::open_pinned_directory_nofollow(&parent_for_prep)
                .map_err(|err| {
                    AppError::io_error(format!("钉住目标文件父目录失败，已保留原文件: {err}"))
                })?;
            let opened = pinned_parent
                .open_child_regular_file_nofollow_os(&leaf_for_prep, false)
                .map_err(|err| {
                    AppError::io_error(format!("非跟随打开目标常规文件失败，已保留原文件: {err}"))
                })?;
            let Some((info, mut orig_file)) = opened else {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{}' 在准备局部撤销副本前已消失，请刷新后重试",
                        rel_for_prep.display()
                    ),
                    Some(op_id_for_prep),
                    None,
                    None,
                ));
            };
            if info.identity != orig_identity {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{}' 节点身份在准备局部撤销副本前已变化，已中止操作并保留原文件",
                        rel_for_prep.display()
                    ),
                    Some(op_id_for_prep),
                    None,
                    None,
                ));
            }
            let orig_perms = orig_file
                .metadata()
                .map_err(|err| {
                    AppError::io_error(format!("读取原文件权限元数据失败，已保留原文件: {err}"))
                })?
                .permissions();
            // P0-R5-02 / P1-R5-01：读取全部扩展属性与 macOS 资源分支；读取失败一律 fail-closed 拒绝替换并保留原文件
            let orig_xattrs = platform::read_file_xattrs(&orig_file).map_err(|err| {
                AppError::io_error(format!(
                    "读取原文件扩展属性或资源分支失败（为防止丢失附属数据已拒绝单块 Discard 并保留原文件）: {err}"
                ))
            })?;
            // P1-R6-06：读取 macOS 文件级扩展 ACL；读取失败一律 fail-closed 拒绝替换并保留原文件
            let orig_acl = platform::read_file_acl(&orig_file).map_err(|err| {
                AppError::io_error(format!(
                    "读取原文件访问控制列表（ACL）失败（为防止丢失权限约束已拒绝单块 Discard 并保留原文件）: {err}"
                ))
            })?;

            // P1-R6-08：`ExclusiveTempDir` 创建瞬间即为 0700 私有目录，副本文件创建瞬间即为 0600 私有文件
            let sandbox_dir = ExclusiveTempDir::new("turret-hunk-discard-sandbox").map_err(|err| {
                AppError::io_error(format!(
                    "创建局部撤销隔离副本目录失败（原文件已完整保留）: {err}"
                ))
            })?;
            let sandbox_wt = sandbox_dir.path().join("wt");
            let sandbox_target = sandbox_wt.join(&rel_for_prep);
            if let Some(sb_parent) = sandbox_target.parent() {
                fs::create_dir_all(sb_parent).map_err(|err| {
                    AppError::io_error(format!(
                        "创建隔离副本子目录失败（原文件已完整保留）: {err}"
                    ))
                })?;
            }
            let mut sb_file = platform::create_private_file_new(&sandbox_target).map_err(|err| {
                AppError::io_error(format!(
                    "创建隔离副本文件失败（原文件已完整保留）: {err}"
                ))
            })?;
            let orig_copy_path = sandbox_dir.path().join("orig.bin");
            let mut orig_copy_file =
                platform::create_private_file_new(&orig_copy_path).map_err(|err| {
                    AppError::io_error(format!(
                        "创建原始副本校验文件失败（原文件已完整保留）: {err}"
                    ))
                })?;

            let orig_suffix_skip = spec_for_prep
                .prefix_lines
                .saturating_add(spec_for_prep.changed_new_lines);
            let mut orig_analyzer = StreamingLineRegionDigest::new(
                spec_for_prep.prefix_lines,
                orig_suffix_skip,
                spec_for_prep.orig_inner_ctx_offsets.clone(),
            );
            let label = rel_for_prep.to_string_lossy();
            copy_stream_cancellable_tee(
                &mut orig_file,
                &mut sb_file,
                Some(&mut orig_copy_file),
                Some(&mut orig_analyzer),
                cancel_for_prep.as_ref(),
                &label,
            )
            .map_err(|err| {
                if err.kind() == ErrorKind::Interrupted
                    && cancel_for_prep
                        .as_ref()
                        .is_some_and(CancellationToken::is_cancelled)
                {
                    AppError::cancelled(
                        Some(op_id_for_prep.clone()),
                        "复制局部撤销隔离副本已取消（原文件已保留）",
                        None,
                        None,
                    )
                } else {
                    AppError::io_error(format!(
                        "复制目标文件至局部撤销隔离副本失败（原文件已完整保留）: {err}"
                    ))
                }
            })?;
            let orig_summary = orig_analyzer.finish();
            drop(orig_copy_file);
            drop(sb_file);
            drop(orig_file);
            drop(pinned_parent);

            let missing_rel_attrs = copy_ancestor_gitattributes_to_sandbox(
                &wt_for_prep,
                &sandbox_wt,
                &rel_for_prep,
                cancel_for_prep.as_ref(),
            )?;

            Ok::<_, AppError>((
                sandbox_dir,
                orig_perms,
                orig_xattrs,
                orig_acl,
                orig_summary,
                missing_rel_attrs,
            ))
        })
        .await
        .map_err(|err| AppError::internal_error(format!("准备局部撤销隔离副本任务失败: {err}")))??;

    // 1.5 P1-R7-03：工作区缺失祖先 `.gitattributes` 时，从 Index 回退补齐有效属性至隔离工作区
    let sandbox_wt = sandbox_dir.path().join("wt");
    populate_missing_index_gitattributes_to_sandbox(
        ctx,
        params.extra_envs,
        &sandbox_dir,
        &sandbox_wt,
        &missing_rel_attrs,
    )
    .await?;

    // 2. 在隔离副本工作区上执行 `git apply --reverse`（禁 Split Index 与外部 Hook）
    run_git_apply_reverse_in_sandbox(
        ctx,
        params.extra_envs,
        &sandbox_dir,
        &sandbox_wt,
        params.git_apply_args,
        params.patch_guard,
    )
    .await?;

    // 3. 核验隔离副本结果文件存在、为常规文件，所有未选区域与上下文行字节 100% 未被改写（P0-R6-01 / P0-R6-02），
    //    并且结果文件的 Git 规范化内容与“在规范化基准上撤销选中 Hunk 的预期结果”完全一致（P0-R7-01）
    let sandbox_result_path = sandbox_wt.join(rel_path);
    let orig_copy_path = sandbox_dir.path().join("orig.bin");
    let result_meta = fs::symlink_metadata(&sandbox_result_path).map_err(|err| {
        AppError::io_error(format!(
            "局部撤销隔离副本结果文件缺失或无法访问（原工作区文件 '{}' 已完整保留）: {err}",
            target_full_path.display()
        ))
    })?;
    if result_meta.file_type().is_symlink() || !result_meta.file_type().is_file() {
        return Err(AppError::invalid_input(format!(
            "局部撤销补丁在隔离副本中未产出合法常规文件，为保护原文件 '{}' 已中止替换",
            target_full_path.display()
        )));
    }

    let result_path_for_verify = sandbox_result_path.clone();
    let spec_for_verify = params.unselected_spec.clone();
    let cancel_for_verify = ctx.cancel.clone();
    let label_for_verify = rel_path.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || {
        verify_discard_result_unselected_bytes_streaming(
            &result_path_for_verify,
            &orig_region_summary,
            &spec_for_verify,
            cancel_for_verify.as_ref(),
            &label_for_verify,
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("校验隔离副本未选区域字节任务失败: {err}")))??;

    let norm_label = rel_path.to_string_lossy().into_owned();
    verify_discard_result_normalized_content_matches(
        ctx,
        params.extra_envs,
        &sandbox_dir,
        rel_path,
        &orig_copy_path,
        &sandbox_result_path,
        params.patch_guard,
        &norm_label,
    )
    .await?;

    if let Some(hook) = params.before_apply_spawn_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("执行 Hunk 写前竞态测试钩子失败: {err}"))
        })?;
    }

    // 4. 发布准备前复核取消态、会话活跃性、仓库规范身份、外部锁及工作区原始字节/HEAD/Index/转换属性锚点
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "Hunk 局部撤销操作在原子发布前已取消，原工作区文件已完整保留",
    )?;
    if params.session_token.is_closed()
        || !params.handle.is_session_token_current(params.session_token)
    {
        return Err(AppError::stale_state(
            "仓库会话在发布局部撤销结果前已关闭，已中止写入并保留原文件",
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    }
    verify_write_context_identity_async(ctx).await?;
    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
    verify_hunk_write_source_anchor_unchanged(
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
        ctx.is_linked_worktree,
        &ctx.env_state,
        params.extra_envs,
        params.canonical_repo_path,
        RawDiffBasis::Unstaged,
        params.source_anchor,
        &ctx.operation_id,
        ctx.base_state_version,
        ctx.base_index_version,
        ctx.cancel.as_ref(),
    )
    .await?;

    // 提取原常规文件正文锚点，供耗时写入/元数据写回/刷盘完成后的最终正文复核（P0-R7-04）
    let (expected_orig_byte_len, expected_orig_sha256) = match &params.source_anchor.target {
        HunkWriteTargetAnchor::Unstaged(RawWorktreeFileAnchor::Regular {
            byte_len,
            sha256,
            ..
        }) => (*byte_len, *sha256),
        _ => {
            return Err(AppError::stale_state(
                format!(
                    "目标文件 '{}' 缺少有效的常规文件正文来源锚点，已拒绝发布并保留原文件",
                    target_full_path.display()
                ),
                Some(ctx.operation_id.clone()),
                Some(ctx.base_state_version),
                Some(ctx.base_index_version),
            ));
        }
    };

    // 5. 同目录以 0600 独占创建临时文件 -> 流式写入结果 -> 复制并核验 xattr/资源分支 -> 恢复权限 -> 同步并核验 ACL（含 None 清除）-> sync_all -> 最终正文/身份/附属内容/取消/会话复核（P0-R7-04）-> 原子替换
    let parent_for_pub = target_parent_dir;
    let leaf_for_pub = leaf_name;
    let target_disp = target_full_path.display().to_string();
    let cancel_for_pub = ctx.cancel.clone();
    let session_closed_for_pub = params.session_token.closed_flag();
    let op_id_for_pub = ctx.operation_id.clone();
    let base_state = ctx.base_state_version;
    let base_index = ctx.base_index_version;
    let inject_publish_io_error = params.inject_publish_io_error;
    let after_temp_prepared_hook = params.after_temp_prepared_hook;

    let published_fp = tokio::task::spawn_blocking(
        move || -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
        let pinned_parent = platform::open_pinned_directory_nofollow(&parent_for_pub).map_err(
            |err| {
                AppError::io_error(format!(
                    "发布局部撤销结果前钉住父目录失败（原文件 '{}' 与未选内容已完整保留）: {err}",
                    target_disp
                ))
            },
        )?;

        // 在目标同目录以不可预测随机名独占创建 0600 私有临时文件（全程由 RAII 守卫托管清理）
        let mut created_tmp = None;
        for _ in 0..8 {
            let cand = format!(".turret-hunk-discard-{}.tmp", uuid::Uuid::new_v4().simple());
            match pinned_parent.create_child_file_exclusive_nofollow(&cand) {
                Ok((info, file)) => {
                    created_tmp = Some((cand, info.identity, file));
                    break;
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "在目标目录创建局部撤销临时文件失败（原工作区文件 '{target_disp}' 与未选内容已完整保留）: {err}"
                    )));
                }
            }
        }
        let Some((tmp_name, tmp_identity, tmp_file)) = created_tmp else {
            return Err(AppError::io_error(format!(
                "无法在目标目录分配独占局部撤销临时文件（原工作区文件 '{target_disp}' 与未选内容已完整保留）"
            )));
        };
        let mut tmp_guard =
            HunkDiscardTempGuard::new(&pinned_parent, tmp_name.clone(), tmp_identity, tmp_file);

        // 流式写入隔离副本生成的补丁结果字节到同目录临时文件
        let (published_len, published_sha) = copy_result_into_temp_file(
            &sandbox_result_path,
            tmp_guard.file_mut(),
            inject_publish_io_error,
            cancel_for_pub.as_ref(),
            &op_id_for_pub,
            &target_disp,
        )?;

        // 先复制并读回核验 macOS 资源分支/用户扩展属性，再恢复原权限，最后同步并读回核验文件级 ACL（含原文件无 ACL 时显式清除继承 ACL）
        if !orig_xattrs.is_empty() {
            platform::apply_and_verify_file_xattrs(tmp_guard.file_mut(), &orig_xattrs).map_err(
                |err| {
                    AppError::io_error(format!(
                        "保留原文件 '{target_disp}' 的扩展属性或资源分支失败（已拒绝替换，原文件与未选内容已完整保留）: {err}"
                    ))
                },
            )?;
        }

        tmp_guard
            .file_mut()
            .set_permissions(orig_perms.clone())
            .map_err(|err| {
                AppError::io_error(format!(
                    "恢复局部撤销临时文件权限失败（原文件 '{target_disp}' 与未选内容已完整保留）: {err}"
                ))
            })?;

        platform::apply_and_verify_file_acl(tmp_guard.file_mut(), orig_acl.as_deref()).map_err(
            |err| {
                AppError::io_error(format!(
                    "精确同步原文件 '{target_disp}' 的文件级访问控制列表（ACL）失败（已拒绝替换，原文件与未选内容已完整保留）: {err}"
                ))
            },
        )?;

        // R2-08：原子发布前直接基于已校验并落盘的私有临时文件句柄构造确定写后指纹，彻底封闭发布后外部保存被吸收窗口
        let published_permissions_mode = platform::permissions_mode_fingerprint(
            &tmp_guard
                .file_mut()
                .metadata()
                .map_err(|err| {
                    AppError::io_error(format!(
                        "读回局部撤销临时文件 '{target_disp}' 权限失败: {err}"
                    ))
                })?
                .permissions(),
        );
        let published_xattrs_digest =
            crate::git::reader::compute_xattrs_digest_from_list(&orig_xattrs);
        let published_acl_sha256 = orig_acl
            .as_deref()
            .map(crate::undo_stack::fs_safe::sha256_bytes_hex);

        tmp_guard.file_mut().sync_all().map_err(|err| {
            AppError::io_error(format!(
                "刷盘局部撤销临时文件失败（可能磁盘空间或配额不足；原工作区文件 '{target_disp}' 与未选内容已完整保留）: {err}"
            ))
        })?;

        // 可控测试屏障：位于耗时大文件复制、元数据写回与刷盘完成之后、最终正文/身份复核之前（P0-R7-04）
        if let Some(hook) = after_temp_prepared_hook {
            hook();
        }

        // P0-R7-04：所有耗时准备工作完成后、原子替换移交前，最终复核取消态、会话活跃性及原文件正文、权限、身份、xattr 与 ACL 未被编辑器新保存修改！
        if cancel_for_pub
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                Some(op_id_for_pub),
                format!("局部撤销在最终复核前已取消（原工作区文件 '{target_disp}' 已完整保留）"),
                None,
                None,
            ));
        }
        if session_closed_for_pub.load(Ordering::Acquire) {
            return Err(AppError::stale_state(
                format!(
                    "仓库会话在局部撤销原子替换前已关闭，已中止发布并保留原文件 '{target_disp}'"
                ),
                Some(op_id_for_pub),
                Some(base_state),
                Some(base_index),
            ));
        }

        {
            let opened = pinned_parent
                .open_child_regular_file_nofollow_os(&leaf_for_pub, false)
                .map_err(|err| {
                    AppError::io_error(format!(
                        "发布前最终复核原文件 '{target_disp}' 失败（原文件已完整保留）: {err}"
                    ))
                })?;
            let Some((live_info, mut live_file)) = opened else {
                return Err(AppError::stale_state(
                    format!("目标文件 '{target_disp}' 在发布局部撤销前已消失，请刷新后重试"),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            };
            if live_info.identity != orig_identity {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{target_disp}' 在局部撤销准备期间被外部替换，已中止发布并保留原文件"
                    ),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            }
            let live_perms = live_file
                .metadata()
                .map_err(|err| {
                    AppError::io_error(format!(
                        "发布前最终复核原文件 '{target_disp}' 权限失败（已拒绝替换并保留原文件）: {err}"
                    ))
                })?
                .permissions();
            if live_perms != orig_perms {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{target_disp}' 的权限在局部撤销准备期间发生变化，已中止发布并保留原文件"
                    ),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            }
            let live_xattrs = platform::read_file_xattrs(&live_file).map_err(|err| {
                AppError::io_error(format!(
                    "发布前最终复核原文件 '{target_disp}' 扩展属性或资源分支失败（已拒绝替换并保留原文件）: {err}"
                ))
            })?;
            if live_xattrs != orig_xattrs {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{target_disp}' 的扩展属性或资源分支在局部撤销准备期间发生变化，已中止发布并保留原文件"
                    ),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            }
            let live_acl = platform::read_file_acl(&live_file).map_err(|err| {
                AppError::io_error(format!(
                    "发布前最终复核原文件 '{target_disp}' 访问控制列表（ACL）失败（已拒绝替换并保留原文件）: {err}"
                ))
            })?;
            if live_acl != orig_acl {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{target_disp}' 的访问控制列表（ACL）在局部撤销准备期间发生变化，已中止发布并保留原文件"
                    ),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            }
            let (live_len, live_sha256) = hash_open_file_exact_cancellable(
                &mut live_file,
                cancel_for_pub.as_ref(),
                &op_id_for_pub,
                &target_disp,
            )?;
            if live_len != expected_orig_byte_len || live_sha256 != expected_orig_sha256 {
                return Err(AppError::stale_state(
                    format!(
                        "目标文件 '{target_disp}' 在局部撤销耗时准备期间被外部编辑保存（同 inode 正文已变化），为防止覆盖最新保存内容已中止发布并完整保留原文件"
                    ),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            }
        }

        if cancel_for_pub
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(AppError::cancelled(
                Some(op_id_for_pub),
                format!("局部撤销在原子替换前已取消（原工作区文件 '{target_disp}' 已完整保留）"),
                None,
                None,
            ));
        }
        if session_closed_for_pub.load(Ordering::Acquire) {
            return Err(AppError::stale_state(
                format!(
                    "仓库会话在局部撤销原子替换前已关闭，已中止发布并保留原文件 '{target_disp}'"
                ),
                Some(op_id_for_pub),
                Some(base_state),
                Some(base_index),
            ));
        }

        let owned_tmp = tmp_guard.take_for_replace();
        pinned_parent
            .replace_existing_child_with_verified_temp_nofollow(
                &tmp_name,
                tmp_identity,
                owned_tmp,
                &leaf_for_pub,
                orig_identity,
            )
            .map_err(|err| {
                let msg = err.to_string();
                if err.kind() == ErrorKind::AlreadyExists {
                    AppError::stale_state(
                        format!(
                            "目标文件 '{target_disp}' 在原子替换前发生并发变更，已中止替换并保留原文件: {msg}"
                        ),
                        Some(op_id_for_pub.clone()),
                        Some(base_state),
                        Some(base_index),
                    )
                } else if msg.contains("POST_REPLACE_VERIFY_IO_ERROR")
                    || msg.contains("REPLACE_PARTIAL_FAILURE")
                {
                    // P1-R6-05：区分提交后核验失败/部分替换异常与提交前失败，如实透出底层状态与备份路径
                    AppError::io_error(format!(
                        "原子替换目标文件 '{target_disp}' 发生提交后或部分替换异常（请按详情核对目标与备份状态）: {msg}"
                    ))
                } else {
                    AppError::io_error(format!(
                        "原子替换目标文件 '{target_disp}' 在提交前失败（原文件与未选内容已完整保留）: {msg}"
                    ))
                }
            })?;

        drop(sandbox_dir);
        Ok(
            crate::undo_stack::types::CapturedWorktreeEntryFingerprint::RegularFile {
                byte_len: published_len,
                content_sha256: published_sha,
                permissions_mode: published_permissions_mode,
                xattrs_digest: published_xattrs_digest,
                acl_sha256: published_acl_sha256,
            },
        )
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待局部撤销安全发布任务失败: {err}")))??;

    Ok(published_fp)
}

/// 在隔离副本上执行已删除文本文件（新侧 `/dev/null`、当前仍 `Missing`）的反向创建，并以禁止覆盖模式原子发布，
/// 直接返回原子发布内容的确定写后指纹（绝不在发布后重读磁盘，P1-R6-03 / P1-R7-03 / P2-R7-04 / R2-08）
pub(super) async fn execute_isolated_hunk_discard_recreate(
    params: IsolatedHunkDiscardRecreateParams<'_>,
) -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
    let ctx = params.ctx;
    let rel_path = params.rel_path;
    let target_full_path = ctx.worktree_root.join(rel_path);
    let leaf_name = rel_path
        .file_name()
        .ok_or_else(|| AppError::invalid_input("目标工作区文件路径缺少文件名"))?
        .to_os_string();

    // 1. 准备 0700 私有隔离工作区并复制现存沿途 `.gitattributes`（目标文件在隔离工作区初始缺失；记录缺失属性以回退读取 Index）
    let wt_for_prep = ctx.worktree_root.clone();
    let rel_for_prep = rel_path.to_path_buf();
    let cancel_for_prep = ctx.cancel.clone();
    let (sandbox_dir, missing_rel_attrs) = tokio::task::spawn_blocking(move || {
        let sandbox_dir = ExclusiveTempDir::new("turret-hunk-discard-recreate").map_err(|err| {
            AppError::io_error(format!("创建已删除文本文件反向创建隔离目录失败: {err}"))
        })?;
        let sandbox_wt = sandbox_dir.path().join("wt");
        fs::create_dir_all(&sandbox_wt).map_err(|err| {
            AppError::io_error(format!("创建隔离工作区根目录失败: {err}"))
        })?;
        let missing = copy_ancestor_gitattributes_to_sandbox(
            &wt_for_prep,
            &sandbox_wt,
            &rel_for_prep,
            cancel_for_prep.as_ref(),
        )?;
        Ok::<_, AppError>((sandbox_dir, missing))
    })
    .await
    .map_err(|err| AppError::internal_error(format!("准备已删除文件反向创建副本任务失败: {err}")))??;

    // 1.5 P1-R7-03：工作区缺失祖先 `.gitattributes`（如整目录删除）时，从 Index 回退补齐有效属性文件，保证 CRLF/LF 语义与真实 Git 一致
    let sandbox_wt = sandbox_dir.path().join("wt");
    populate_missing_index_gitattributes_to_sandbox(
        ctx,
        params.extra_envs,
        &sandbox_dir,
        &sandbox_wt,
        &missing_rel_attrs,
    )
    .await?;

    // 2. 在隔离工作区执行 `git apply --reverse` 反向创建目标文件
    run_git_apply_reverse_in_sandbox(
        ctx,
        params.extra_envs,
        &sandbox_dir,
        &sandbox_wt,
        params.git_apply_args,
        params.patch_guard,
    )
    .await?;

    // 3. 核验隔离副本已成功反向创建常规文件并读取其目标权限
    let sandbox_result_path = sandbox_wt.join(rel_path);
    let result_meta = fs::symlink_metadata(&sandbox_result_path).map_err(|err| {
        AppError::io_error(format!(
            "已删除文本文件反向创建后隔离结果缺失或无法访问: {err}"
        ))
    })?;
    if result_meta.file_type().is_symlink() || !result_meta.file_type().is_file() {
        return Err(AppError::invalid_input(format!(
            "反向创建补丁在隔离副本中未产出合法常规文件，已中止发布 '{}'",
            target_full_path.display()
        )));
    }
    let result_perms = result_meta.permissions();

    if let Some(hook) = params.before_apply_spawn_hook {
        tokio::task::spawn_blocking(hook).await.map_err(|err| {
            AppError::internal_error(format!("执行 Hunk 写前竞态测试钩子失败: {err}"))
        })?;
    }

    // 4. 最终发布前复核取消态、会话活跃性、仓库规范身份、外部锁及目标仍为 Missing / Index / HEAD / 属性未变
    check_cancelled(
        ctx.cancel.as_ref(),
        &ctx.operation_id,
        "已删除文本文件反向创建在发布前已取消",
    )?;
    if params.session_token.is_closed()
        || !params.handle.is_session_token_current(params.session_token)
    {
        return Err(AppError::stale_state(
            "仓库会话在发布反向创建结果前已关闭，已中止写入",
            Some(ctx.operation_id.clone()),
            Some(ctx.base_state_version),
            Some(ctx.base_index_version),
        ));
    }
    verify_write_context_identity_async(ctx).await?;
    ensure_no_external_index_lock(&ctx.git_dir, &ctx.operation_id)?;
    verify_hunk_write_source_anchor_unchanged(
        &ctx.worktree_root,
        &ctx.git_dir,
        &ctx.common_dir,
        ctx.is_linked_worktree,
        &ctx.env_state,
        params.extra_envs,
        params.canonical_repo_path,
        RawDiffBasis::Unstaged,
        params.source_anchor,
        &ctx.operation_id,
        ctx.base_state_version,
        ctx.base_index_version,
        ctx.cancel.as_ref(),
    )
    .await?;

    // 5. 安全确保父目录存在（并托管本次新建目录供失败/取消逆序安全清理，P2-R7-04）-> 钉住父目录 -> 0600 独占临时文件写入并刷盘 -> 禁止覆盖发布
    let wt_for_pub = ctx.worktree_root.clone();
    let rel_for_pub = rel_path.to_path_buf();
    let leaf_for_pub = leaf_name;
    let target_disp = target_full_path.display().to_string();
    let cancel_for_pub = ctx.cancel.clone();
    let session_closed_for_pub = params.session_token.closed_flag();
    let op_id_for_pub = ctx.operation_id.clone();
    let base_state = ctx.base_state_version;
    let base_index = ctx.base_index_version;
    let inject_publish_io_error = params.inject_publish_io_error;
    let after_temp_prepared_hook = params.after_temp_prepared_hook;

    let published_fp = tokio::task::spawn_blocking(
        move || -> Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> {
        let (target_parent_dir, mut dirs_guard) =
            ensure_safe_parent_dirs_for_recreate(&wt_for_pub, &rel_for_pub, &target_disp)?;

        let publish_res: Result<crate::undo_stack::types::CapturedWorktreeEntryFingerprint, AppError> = (|| {
            let pinned_parent =
                platform::open_pinned_directory_nofollow(&target_parent_dir).map_err(|err| {
                    AppError::io_error(format!(
                        "钉住反向创建目标 '{target_disp}' 父目录失败: {err}"
                    ))
                })?;

            // 在目标同目录以不可预测随机名独占创建 0600 临时文件
            let mut created_tmp = None;
            for _ in 0..8 {
                let cand = format!(".turret-hunk-discard-{}.tmp", uuid::Uuid::new_v4().simple());
                match pinned_parent.create_child_file_exclusive_nofollow(&cand) {
                    Ok((info, file)) => {
                        created_tmp = Some((cand, info.identity, file));
                        break;
                    }
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                    Err(err) => {
                        return Err(AppError::io_error(format!(
                            "在目标目录创建反向创建临时文件失败: {err}"
                        )));
                    }
                }
            }
            let Some((tmp_name, tmp_identity, tmp_file)) = created_tmp else {
                return Err(AppError::io_error(
                    "无法在目标目录分配独占反向创建临时文件",
                ));
            };
            let mut tmp_guard = HunkDiscardTempGuard::new(
                &pinned_parent,
                tmp_name.clone(),
                tmp_identity,
                tmp_file,
            );

            let (published_len, published_sha) = copy_result_into_temp_file(
                &sandbox_result_path,
                tmp_guard.file_mut(),
                inject_publish_io_error,
                cancel_for_pub.as_ref(),
                &op_id_for_pub,
                &target_disp,
            )?;

            tmp_guard
                .file_mut()
                .set_permissions(result_perms)
                .map_err(|err| {
                    AppError::io_error(format!(
                        "设置反向创建临时文件 '{target_disp}' 权限失败: {err}"
                    ))
                })?;

            let published_permissions_mode = platform::permissions_mode_fingerprint(
                &tmp_guard
                    .file_mut()
                    .metadata()
                    .map_err(|err| {
                        AppError::io_error(format!(
                            "读回反向创建临时文件 '{target_disp}' 权限失败: {err}"
                        ))
                    })?
                    .permissions(),
            );
            let published_xattrs = platform::read_file_xattrs(tmp_guard.file_mut()).map_err(
                |err| {
                    AppError::io_error(format!(
                        "读回反向创建临时文件 '{target_disp}' 扩展属性失败: {err}"
                    ))
                },
            )?;
            let published_xattrs_digest =
                crate::git::reader::compute_xattrs_digest_from_list(&published_xattrs);
            let published_acl_sha256 = platform::read_file_acl(tmp_guard.file_mut())
                .map_err(|err| {
                    AppError::io_error(format!(
                        "读回反向创建临时文件 '{target_disp}' ACL 失败: {err}"
                    ))
                })?
                .as_deref()
                .map(crate::undo_stack::fs_safe::sha256_bytes_hex);

            tmp_guard.file_mut().sync_all().map_err(|err| {
                AppError::io_error(format!(
                    "刷盘反向创建临时文件 '{target_disp}' 失败: {err}"
                ))
            })?;

            if let Some(hook) = after_temp_prepared_hook {
                hook();
            }

            if cancel_for_pub
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
            {
                return Err(AppError::cancelled(
                    Some(op_id_for_pub.clone()),
                    format!("已删除文本文件 '{target_disp}' 反向创建在发布前已取消"),
                    None,
                    None,
                ));
            }
            if session_closed_for_pub.load(Ordering::Acquire) {
                return Err(AppError::stale_state(
                    format!("仓库会话在反向创建 '{target_disp}' 发布前已关闭，已中止发布"),
                    Some(op_id_for_pub.clone()),
                    Some(base_state),
                    Some(base_index),
                ));
            }

            let owned_tmp = tmp_guard.take_for_replace();
            pinned_parent
                .publish_new_child_from_verified_temp_no_replace_nofollow(
                    &tmp_name,
                    tmp_identity,
                    owned_tmp,
                    &leaf_for_pub,
                )
                .map_err(|err| {
                    if err.kind() == ErrorKind::AlreadyExists {
                        AppError::stale_state(
                            format!(
                                "目标路径 '{target_disp}' 在反向创建发布前已被外部新建，为避免覆盖已中止发布并保留现有文件: {err}"
                            ),
                            Some(op_id_for_pub.clone()),
                            Some(base_state),
                            Some(base_index),
                        )
                    } else {
                        AppError::io_error(format!(
                            "禁止覆盖发布反向创建文件 '{target_disp}' 失败: {err}"
                        ))
                    }
                })?;
            Ok(
                crate::undo_stack::types::CapturedWorktreeEntryFingerprint::RegularFile {
                    byte_len: published_len,
                    content_sha256: published_sha,
                    permissions_mode: published_permissions_mode,
                    xattrs_digest: published_xattrs_digest,
                    acl_sha256: published_acl_sha256,
                },
            )
        })();

        match publish_res {
            Ok(fp) => {
                dirs_guard.disarm();
                drop(sandbox_dir);
                Ok(fp)
            }
            Err(err) => {
                // 此时闭包内 `tmp_guard` 和 `pinned_parent` 已释放且临时文件已清理，逆序尝试安全清理本次新建的空目录并附带残留诊断
                let annotated = dirs_guard.cleanup_and_annotate(err);
                drop(sandbox_dir);
                Err(annotated)
            }
        }
    })
    .await
    .map_err(|err| AppError::internal_error(format!("等待反向创建安全发布任务失败: {err}")))??;

    Ok(published_fp)
}
