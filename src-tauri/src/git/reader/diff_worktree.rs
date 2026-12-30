//! 工作区文件 Diff 读取、二进制嗅探与补丁构造。

use super::{
    check_cancelled, contains_subslice, discover_attributes_filters,
    open_regular_worktree_file_safely, read_open_file_bounded_cancellable, run_readonly_git,
    verify_opened_worktree_file_identity, GitRepoBinding, RawDiffBasis, RawDiffFallback,
    RawDiffOutput, ValidatedRepoPath, LFS_HEAD_PEEK_BYTES, LFS_POINTER_VERSION_PREFIX,
    MAX_READONLY_DIFF_FILE_BYTES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::AppError;
use crate::ipc::HeadKind;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::path::Path;

/// Git 二进制嗅探前缀窗口大小（与 Git `buffer_is_binary` 的 8000 字节约定一致）
pub(super) const BINARY_SNIFF_LEN: usize = 8_000;

/// Unified Diff 标准无末尾换行标记文本
pub(super) const NO_NEWLINE_TEXT: &str = "\\ No newline at end of file";

/// 组装 Staged / Unstaged 原始差异参数（显式禁色、禁用外部 diff/textconv、Unborn 仓以空树 OID 为基准）
pub(super) fn build_raw_diff_args(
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
            args.push(OsString::from("--unified=3"));
            args.push(OsString::from("--binary"));
            if head_kind == HeadKind::Unborn {
                args.push(OsString::from(empty_tree_oid));
            }
        }
        RawDiffBasis::Unstaged => {
            args.push(OsString::from("--no-color"));
            args.push(OsString::from("--no-ext-diff"));
            args.push(OsString::from("--no-textconv"));
            args.push(OsString::from("--unified=3"));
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
pub(super) async fn is_path_tracked_in_index(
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

pub(super) enum WorktreeFileForDiff {
    Missing,
    Regular { mode: u32, bytes: Vec<u8> },
}

/// 安全只读分块读取工作区仓内普通文件（拒绝符号链接、非普通文件、越界路径与超限体积；块间检查取消并核验描述符身份，P1-01 / P1-R3-06）
pub(super) fn read_worktree_file_for_diff(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<WorktreeFileForDiff, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("读取工作区文件 '{}' 已取消", rel_path.display()),
            None,
            None,
        ));
    }
    let Some(mut opened) =
        open_regular_worktree_file_safely(canonical_worktree_root, rel_path, true)?
    else {
        return Ok(WorktreeFileForDiff::Missing);
    };

    let file_len = opened.opened_meta.len();
    if file_len > MAX_READONLY_DIFF_FILE_BYTES {
        return Err(AppError::invalid_input(format!(
            "File exceeds maximum readonly diff size limit ({file_len} bytes > {MAX_READONLY_DIFF_FILE_BYTES} bytes)"
        )));
    }

    let label = rel_path.to_string_lossy();
    let bytes = read_open_file_bounded_cancellable(
        &mut opened.file,
        Some(file_len),
        MAX_READONLY_DIFF_FILE_BYTES,
        cancel,
        &label,
    )?;

    verify_opened_worktree_file_identity(
        &opened.file,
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
pub(super) async fn read_untracked_file_raw_diff(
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
    let cancel_owned = cancel.cloned();
    let wt_file = tokio::task::spawn_blocking(move || {
        read_worktree_file_for_diff(&wt_owned, &rel_owned, cancel_owned.as_ref())
    })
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

pub(super) fn is_binary_buffer(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(BINARY_SNIFF_LEN);
    bytes[..check_len].contains(&0)
}

pub(super) fn format_git_diff_path(raw_bytes: &[u8]) -> String {
    String::from_utf8_lossy(raw_bytes).into_owned()
}

pub(super) fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

/// 构造未跟踪新文件的标准 unified diff（空文件输出合法 new file mode header，二进制输出 `Binary files /dev/null and b/<path> differ`）
pub(super) fn build_untracked_new_file_diff(
    display_path: &str,
    mode: u32,
    bytes: &[u8],
) -> Vec<u8> {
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
pub(super) fn build_added_bytes_diff(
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

pub(super) fn build_deleted_bytes_diff(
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
pub(super) fn append_single_sided_text_hunk(out: &mut Vec<u8>, prefix: u8, bytes: &[u8]) {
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
