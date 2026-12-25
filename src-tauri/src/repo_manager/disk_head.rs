use super::*;

/// 磁盘实际 HEAD 快速只读探测结果（用于写前队列内零子进程重验，遇非 files 引用后端回退完整扫描）
pub(super) enum DiskHeadProbe {
    Resolved(HeadKind, Option<String>, Option<String>),
    NeedsFullScan,
}

pub(super) fn trim_ascii_bytes(bytes: &[u8]) -> &[u8] {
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

pub(super) fn is_valid_oid_bytes(raw: &[u8]) -> bool {
    matches!(raw.len(), 40 | 64) && raw.iter().all(u8::is_ascii_hexdigit)
}

pub(super) fn is_safe_ref_name(target: &str) -> bool {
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

pub(super) fn parse_symbolic_ref_target_bytes(raw: &[u8]) -> Option<&[u8]> {
    let trimmed = trim_ascii_bytes(raw);
    let is_ref_prefix = trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"ref:"));
    if !is_ref_prefix {
        return None;
    }
    let target = trim_ascii_bytes(&trimmed[4..]);
    if target.is_empty() {
        None
    } else {
        Some(target)
    }
}

pub(super) fn config_uses_non_files_ref_storage(dir: &Path) -> bool {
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
                let without_comment = raw_val
                    .iter()
                    .position(|&b| b == b'#' || b == b';')
                    .map_or(raw_val, |idx| &raw_val[..idx]);
                let val = trim_ascii_bytes(without_comment);
                if !val.is_empty() && !val.eq_ignore_ascii_case(b"files") {
                    return true;
                }
            }
        }
    }
    false
}

pub(super) fn read_loose_ref_bytes_at(
    base_dir: &Path,
    ref_name: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    let mut candidate = base_dir.to_path_buf();
    for segment in ref_name.split('/') {
        candidate.push(segment);
    }
    match fs::read(&candidate) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(AppError::io_error(format!(
            "Failed to read loose ref {}: {err}",
            candidate.display()
        ))),
    }
}

pub(super) fn lookup_packed_ref_in_file(
    path: &Path,
    ref_name: &str,
) -> Result<Option<String>, AppError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to read packed-refs {}: {err}",
                path.display()
            )));
        }
    };
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() || line.starts_with(b"#") || line.starts_with(b"^") {
            continue;
        }
        if let Some(space_idx) = line.iter().position(|&b| b == b' ') {
            let oid_bytes = &line[..space_idx];
            let name_bytes = &line[space_idx + 1..];
            if name_bytes == ref_name.as_bytes() && is_valid_oid_bytes(oid_bytes) {
                if let Ok(oid) = std::str::from_utf8(oid_bytes) {
                    return Ok(Some(oid.to_ascii_lowercase()));
                }
            }
        }
    }
    Ok(None)
}

pub(super) fn probe_disk_head_fast(
    git_dir: &Path,
    common_dir: &Path,
) -> Result<DiskHeadProbe, AppError> {
    if git_dir.join("reftable").is_dir()
        || common_dir.join("reftable").is_dir()
        || config_uses_non_files_ref_storage(common_dir)
        || (git_dir != common_dir && config_uses_non_files_ref_storage(git_dir))
    {
        return Ok(DiskHeadProbe::NeedsFullScan);
    }

    let head_path = git_dir.join("HEAD");
    let raw_head = match fs::read(&head_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(DiskHeadProbe::NeedsFullScan),
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to read HEAD file {}: {err}",
                head_path.display()
            )));
        }
    };
    let trimmed_head = trim_ascii_bytes(&raw_head);
    if trimmed_head.is_empty() {
        return Ok(DiskHeadProbe::NeedsFullScan);
    }

    if let Some(target_bytes) = parse_symbolic_ref_target_bytes(trimmed_head) {
        if target_bytes == b"refs/heads/.invalid" || target_bytes.ends_with(b"/.invalid") {
            return Ok(DiskHeadProbe::NeedsFullScan);
        }
        let Ok(target_str) = std::str::from_utf8(target_bytes) else {
            return Ok(DiskHeadProbe::NeedsFullScan);
        };
        let head_branch = target_str
            .strip_prefix("refs/heads/")
            .filter(|branch| !branch.is_empty())
            .map(ToString::to_string);

        let mut current = target_str.to_string();
        for _ in 0..MAX_SYMBOLIC_REF_DEPTH {
            if !is_safe_ref_name(&current) {
                return Ok(DiskHeadProbe::NeedsFullScan);
            }

            let loose = match read_loose_ref_bytes_at(git_dir, &current)? {
                Some(bytes) => Some(bytes),
                None if common_dir != git_dir => read_loose_ref_bytes_at(common_dir, &current)?,
                None => None,
            };

            if let Some(loose_bytes) = loose {
                let trimmed = trim_ascii_bytes(&loose_bytes);
                if let Some(next_bytes) = parse_symbolic_ref_target_bytes(trimmed) {
                    let Ok(next_str) = std::str::from_utf8(next_bytes) else {
                        return Ok(DiskHeadProbe::NeedsFullScan);
                    };
                    current = next_str.to_string();
                    continue;
                }
                if is_valid_oid_bytes(trimmed) {
                    if let Ok(oid) = std::str::from_utf8(trimmed) {
                        return Ok(DiskHeadProbe::Resolved(
                            HeadKind::Normal,
                            head_branch,
                            Some(oid.to_ascii_lowercase()),
                        ));
                    }
                }
                return Ok(DiskHeadProbe::NeedsFullScan);
            }

            if let Some(oid) = lookup_packed_ref_in_file(&git_dir.join("packed-refs"), &current)? {
                return Ok(DiskHeadProbe::Resolved(
                    HeadKind::Normal,
                    head_branch,
                    Some(oid),
                ));
            }
            if common_dir != git_dir {
                if let Some(oid) =
                    lookup_packed_ref_in_file(&common_dir.join("packed-refs"), &current)?
                {
                    return Ok(DiskHeadProbe::Resolved(
                        HeadKind::Normal,
                        head_branch,
                        Some(oid),
                    ));
                }
            }

            return Ok(DiskHeadProbe::Resolved(HeadKind::Unborn, head_branch, None));
        }

        return Ok(DiskHeadProbe::NeedsFullScan);
    }

    if is_valid_oid_bytes(trimmed_head) {
        if let Ok(oid) = std::str::from_utf8(trimmed_head) {
            return Ok(DiskHeadProbe::Resolved(
                HeadKind::Detached,
                None,
                Some(oid.to_ascii_lowercase()),
            ));
        }
    }

    Ok(DiskHeadProbe::NeedsFullScan)
}

/// 校验规范化的 `git_dir` 与 `common_dir` 是否具备真实 Git 元数据目录基本结构（拒绝空 `.git` 目录等伪仓库）
pub(super) fn has_valid_git_dir_layout(git_dir: &Path, common_dir: &Path) -> bool {
    git_dir.join("HEAD").is_file()
        && common_dir.join("objects").is_dir()
        && (common_dir.join("refs").is_dir()
            || common_dir.join("reftable").is_dir()
            || git_dir.join("reftable").is_dir())
}

/// 验证指定文件是否为合法的 Git `.git` 指针文件（内容形如 `gitdir: <non-empty-path>`，保留尾随空格）
pub(super) fn is_valid_dot_git_pointer_file(dot_git_file: &Path) -> Result<bool, AppError> {
    let raw = fs::read(dot_git_file).map_err(|err| {
        AppError::io_error(format!(
            "Failed to read .git pointer file '{}': {err}",
            dot_git_file.display()
        ))
    })?;
    let stripped_bom = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    let mut line = stripped_bom;
    while let Some(&last) = line.last() {
        if last == b'\n' || last == b'\r' {
            line = &line[..line.len() - 1];
        } else {
            break;
        }
    }
    let Some(prefix) = line.get(..7) else {
        return Ok(false);
    };
    if !prefix.eq_ignore_ascii_case(b"gitdir:") {
        return Ok(false);
    }
    let mut target = &line[7..];
    while let Some(&first) = target.first() {
        if first == b' ' || first == b'\t' {
            target = &target[1..];
        } else {
            break;
        }
    }
    Ok(!target.is_empty() && !target.contains(&0))
}
