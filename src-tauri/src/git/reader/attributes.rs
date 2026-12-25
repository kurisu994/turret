//! Git 属性过滤器发现与解析。

use super::{
    check_cancelled, decode_repo_path_bytes, is_valid_filter_name, parse_ls_files_stage_z,
    read_git_object_size, run_readonly_git, trim_ascii_bytes, GitRepoBinding, RawDiffBasis,
    READONLY_GIT_TIMEOUT,
};
use crate::env_fix::CancellationToken;
use crate::env_fix::ProcessRunner;
use crate::git::state;
use crate::ipc::AppError;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

/// 扫描仓库内 `.gitattributes` 的安全上限（单文件 256 KiB、最大深度 8、最多遍历 4096 项）
pub(super) const MAX_GITATTRIBUTES_FILE_BYTES: u64 = 256 * 1024;

pub(super) const MAX_ATTRIBUTES_WALK_DEPTH: usize = 8;

pub(super) const MAX_ATTRIBUTES_WALK_ENTRIES: usize = 4_096;

/// 按 Staged / Unstaged 分离语义发现生效的 filter 驱动名（优先 `git check-attr`，安全受限文件兜底并响应取消）
pub(super) async fn discover_attributes_filters(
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
pub(super) async fn collect_staged_index_gitattributes_filters(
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
pub(super) fn parse_check_attr_z_filters(stdout: &[u8]) -> Vec<String> {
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
pub(super) fn read_regular_file_bounded_within_root(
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

pub(super) fn collect_info_attributes_filters(
    git_dir: &Path,
    common_dir: &Path,
) -> BTreeSet<String> {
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
pub(super) fn collect_attributes_filters_from_files_safe(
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

pub(super) fn read_gitattributes_safe_into(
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

pub(super) fn walk_worktree_gitattributes_safe(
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
pub(super) fn parse_attributes_filters(content: &[u8]) -> Vec<String> {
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
pub(super) fn skip_attributes_pattern(line: &[u8]) -> Option<&[u8]> {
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
