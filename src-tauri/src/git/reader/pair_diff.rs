//! 固定对象对 Diff 与空树选择。

use super::{
    build_added_bytes_diff, build_deleted_bytes_diff, contains_subslice, format_git_diff_path,
    read_git_blob_by_oid_for_fixed_snapshot, run_readonly_git_no_repo, short_oid, trim_ascii_bytes,
    GitRepoBinding, TreeBlobEntry, EMPTY_TREE_OID, EMPTY_TREE_OID_SHA256, LFS_HEAD_PEEK_BYTES,
    LFS_POINTER_VERSION_PREFIX, READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::ipc::AppError;
use crate::platform::ExclusiveTempDir;
use std::ffi::OsString;
use std::fs;
use std::path::Path;

/// 为一对不可变对象条目生成精确 unified diff 与 LFS 指针判断（支持新增/删除/修改/mode 变更/gitlink）
pub(super) async fn build_fixed_pair_diff(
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
pub(super) async fn diff_two_byte_slices_with_git_no_index(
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
pub(super) fn strip_diff_headers_keep_body(raw: &[u8]) -> &[u8] {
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
pub(super) fn select_empty_tree_oid(git_dir: &Path, common_dir: &Path) -> &'static str {
    if config_uses_sha256_objects(common_dir)
        || (git_dir != common_dir && config_uses_sha256_objects(git_dir))
    {
        EMPTY_TREE_OID_SHA256
    } else {
        EMPTY_TREE_OID
    }
}

pub(super) fn config_uses_sha256_objects(dir: &Path) -> bool {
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
