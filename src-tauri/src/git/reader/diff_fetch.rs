//! 结构化 Diff 参数构造与未跟踪文件直读。

use super::{
    collect_tracked_path_specs, discover_attributes_filters, hash_regular_file_full_cancellable,
    index_oversized_untracked_file, open_regular_worktree_file_safely, read_up_to,
    run_readonly_git_with_filter_recovery, select_empty_tree_oid,
    verify_opened_worktree_file_identity, RawDiffBasis, Sha256, TrackedDiffFetchCtx,
    UntrackedDirectOutcome, BINARY_SNIFF_LEN, MAX_OVERSIZED_UNTRACKED_INDEX_BYTES,
    MAX_READONLY_DIFF_FILE_BYTES, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::ipc::{AppError, AppErrorCode, DiffKind, DiffLine, HeadKind};
use std::ffi::OsString;
use std::io::{ErrorKind, Read};
use std::path::Path;

/// 解析后的单个 Hunk（含稳定 `hunk_id` 与全部行）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedDiffHunk {
    pub(super) hunk_id: String,
    pub(super) hunk_index: u32,
    pub(super) lines: Vec<DiffLine>,
}

/// 解析后的单文件 Unified Diff 结构
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedUnifiedDiff {
    pub(super) kind: DiffKind,
    pub(super) old_mode: Option<String>,
    pub(super) new_mode: Option<String>,
    pub(super) old_path: Option<String>,
    pub(super) new_path: Option<String>,
    pub(super) hunks: Vec<ParsedDiffHunk>,
    pub(super) binary_notice: Option<String>,
}

/// 单个 `diff --git` 区块的中间解析结果
pub(super) struct RawParsedSection {
    pub(super) old_mode: Option<String>,
    pub(super) new_mode: Option<String>,
    pub(super) old_oid: Option<String>,
    pub(super) new_oid: Option<String>,
    pub(super) old_path: Option<String>,
    pub(super) new_path: Option<String>,
    pub(super) diff_header_matches_target: bool,
    pub(super) saw_new_file_mode: bool,
    pub(super) saw_deleted_file_mode: bool,
    pub(super) has_diff_header: bool,
    pub(super) is_rename: bool,
    pub(super) is_binary: bool,
    pub(super) binary_notice: Option<String>,
    pub(super) hunks: Vec<ParsedDiffHunk>,
}

/// 纯只读读取已跟踪单文件原始差异（绝不运行 `git add -N` 或任何写入 Index/工作区的操作）
pub(super) async fn fetch_tracked_file_diff_payload(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
    ignore_whitespace: bool,
) -> Result<Vec<u8>, AppError> {
    // 复用既有属性过滤驱动发现与精准只读 Filter 降级恢复逻辑（贯穿取消令牌，P1-R4-08）
    let detected_filters = discover_attributes_filters(
        ctx.runner,
        ctx.paths,
        ctx.binding,
        basis,
        Some(ctx.validated.os_path_spec.as_os_str()),
        ctx.cancel,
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
        ctx.cancel,
        READONLY_GIT_TIMEOUT,
        "git diff",
    )
    .await?;

    Ok(recovered.output.stdout)
}

/// 组装 10D.1 结构化单文件只读 `git diff` 参数（显式锁定 `a/`/`b/` 前缀，支持 `-w`、Unborn 空树与重命名探测）
pub(super) fn build_structured_diff_args(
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
    args.push(OsString::from("--unified=3"));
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

/// 纯只读直接读取未跟踪工作区普通文件（支持 <=16 MiB 分块可取消直构、16~64 MiB 流式分片建索引、>64 MiB 有界摘要及任意体积二进制摘要；P1-01 / P1-R3-06）
pub(super) fn read_untracked_structured_diff_direct(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<UntrackedDirectOutcome, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("读取未跟踪文件 '{}' 已取消", rel_path.display()),
            None,
            None,
        ));
    }
    let Some(mut opened) =
        open_regular_worktree_file_safely(canonical_worktree_root, rel_path, true)?
    else {
        return Ok(UntrackedDirectOutcome::Missing);
    };

    let mode = opened.mode;
    let file_len = opened.opened_meta.len();
    let canonical_file = opened.canonical_path.clone();

    // 超出 64 MiB：有界嗅探已打开句柄并可取消计算全量摘要，不再调用不可取消哈希
    if file_len > MAX_OVERSIZED_UNTRACKED_INDEX_BYTES {
        let mut head = [0u8; BINARY_SNIFF_LEN];
        let n = read_up_to(&mut opened.file, &mut head).map_err(|err| {
            AppError::io_error(format!(
                "Failed to sniff oversized untracked file {}: {err}",
                canonical_file.display()
            ))
        })?;
        let full_digest = match hash_regular_file_full_cancellable(&canonical_file, file_len, cancel)
        {
            Ok(d) => Some(d),
            Err(err) if err.code == AppErrorCode::Cancelled => return Err(err),
            Err(_) => None,
        };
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
        if let Some(digest) = full_digest {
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

    // 16 MiB ~ 64 MiB：流式恒定内存建索引，块间响应取消，并在索引后复核句柄未漂移
    if file_len > MAX_READONLY_DIFF_FILE_BYTES {
        let outcome = index_oversized_untracked_file(&canonical_file, mode, file_len, cancel)?;
        verify_opened_worktree_file_identity(
            &opened.file,
            canonical_worktree_root,
            rel_path,
            &canonical_file,
            &opened.opened_meta,
        )?;
        return Ok(outcome);
    }

    // <= 16 MiB：有界 64 KiB 分块读取并在块间检查取消信号（P1-R3-06）
    let mut bytes = Vec::with_capacity(file_len.min(64 * 1024) as usize);
    let mut buf = [0u8; 64 * 1024];
    let mut grew_beyond_limit = false;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("分块读取未跟踪文件 '{}' 已取消", rel_path.display()),
                None,
                None,
            ));
        }
        match opened.file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let next_len = (bytes.len() as u64).saturating_add(n as u64);
                if next_len > MAX_READONLY_DIFF_FILE_BYTES {
                    grew_beyond_limit = true;
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to read untracked worktree file {}: {err}",
                    canonical_file.display()
                )));
            }
        }
    }
    if grew_beyond_limit {
        // 文件在读取瞬间膨胀超过 16 MiB：转交有界流式索引处理（若继续变化则由读后身份与锚点拦截）
        return index_oversized_untracked_file(
            &canonical_file,
            mode,
            MAX_OVERSIZED_UNTRACKED_INDEX_BYTES,
            cancel,
        );
    }

    verify_opened_worktree_file_identity(
        &opened.file,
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
