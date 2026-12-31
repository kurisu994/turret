//! 已追踪文件原始 Diff 获取与未过滤变更检测。

use super::{
    discover_attributes_filters, encode_repo_path_bytes, run_readonly_git_with_filter_recovery,
    select_empty_tree_oid, validate_and_resolve_repo_path, GitRepoBinding, OversizedChunkSpan,
    RawDiffBasis, ValidatedRepoPath, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::{CancellationToken, ProcessRunner};
use crate::git::state;
use crate::ipc::AppError;
use crate::ipc::FileChangeStatus;
use crate::ipc::HeadKind;
use crate::ipc::RepoSnapshot;
use std::ffi::OsString;
use std::path::PathBuf;

/// 已跟踪单文件结构化 Diff 读取上下文
pub(super) struct TrackedDiffFetchCtx<'a> {
    pub(super) runner: &'a ProcessRunner,
    pub(super) paths: &'a state::RepoGitPaths,
    pub(super) binding: &'a GitRepoBinding,
    pub(super) snapshot: &'a RepoSnapshot,
    pub(super) validated: &'a ValidatedRepoPath,
    pub(super) canonical_repo_path: &'a str,
    pub(super) cancel: Option<&'a CancellationToken>,
}

/// `git diff --raw -z` 解析出的单条原始字节元数据记录（不含正文，完整保留非 UTF-8 路径字节与原始 OID）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TrackedRawDiffEntry {
    pub(super) old_mode: Option<String>,
    pub(super) new_mode: Option<String>,
    pub(super) old_oid: Option<String>,
    pub(super) new_oid: Option<String>,
    pub(super) status_code: u8,
    status_score: Option<u8>,
    pub(super) old_path_bytes: Vec<u8>,
    pub(super) new_path_bytes: Vec<u8>,
    pub(super) old_encoded_path: String,
    pub(super) new_encoded_path: String,
}

impl TrackedRawDiffEntry {
    /// 判断当前原始差异条目是否为文件类型变更（例如普通文件 `100644` 与符号链接 `120000` 互转）
    pub(super) fn is_type_change(&self) -> bool {
        self.status_code == b'T'
    }

    pub(super) fn fingerprint_seed(&self) -> Vec<u8> {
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

pub(super) fn is_all_zero_oid(raw: &str) -> bool {
    !raw.is_empty() && raw.bytes().all(|b| b == b'0')
}

pub(super) fn normalize_raw_mode(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().all(|b| b == b'0') {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(super) fn normalize_raw_oid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_all_zero_oid(trimmed) {
        None
    } else {
        Some(trimmed.to_ascii_lowercase())
    }
}

/// 构造已跟踪单文件查询所需的原始 pathspec 列表与是否开启 `-C` 复制检测
pub(super) fn collect_tracked_path_specs(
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
pub(super) fn parse_git_diff_raw_z(stdout: &[u8]) -> Vec<TrackedRawDiffEntry> {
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
pub(super) async fn fetch_tracked_raw_diff_entries(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
) -> Result<Vec<TrackedRawDiffEntry>, AppError> {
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
        ctx.cancel,
        READONLY_GIT_TIMEOUT,
        "git diff --raw",
    )
    .await?;

    Ok(parse_git_diff_raw_z(&recovered.output.stdout))
}

/// 通过极轻量无 `-w` 的 `git diff --numstat -z` 判定已跟踪目标的真实内容是否发生变化（绝不受忽略空白影响）
pub(super) async fn check_tracked_numstat_changed_unfiltered(
    ctx: &TrackedDiffFetchCtx<'_>,
    basis: RawDiffBasis,
) -> Result<bool, AppError> {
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
        ctx.cancel,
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
pub(super) async fn check_raw_entry_content_changed_unfiltered(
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
pub(super) enum UntrackedDirectOutcome {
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
