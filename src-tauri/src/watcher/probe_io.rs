use super::*;

/// 将无碰撞编码的 `repo_path` 解码并拆分为安全的仓内相对路径与路径段（拒绝 `..`、绝对路径与 NUL）
pub(super) fn decode_safe_repo_rel_segments(
    encoded_repo_path: &str,
) -> Option<(PathBuf, Vec<OsString>)> {
    if encoded_repo_path.is_empty() {
        return None;
    }
    let raw_bytes = decode_repo_path_bytes(encoded_repo_path).ok()?;
    if raw_bytes.is_empty() || raw_bytes.contains(&0) {
        return None;
    }
    if raw_bytes[0] == b'/' || raw_bytes.starts_with(b"\\\\") {
        return None;
    }
    if raw_bytes.len() >= 2 && raw_bytes[0].is_ascii_alphabetic() && raw_bytes[1] == b':' {
        return None;
    }

    let mut rel_path = PathBuf::new();
    let mut segments = Vec::new();
    for seg_bytes in raw_bytes.split(|&b| b == b'/') {
        if seg_bytes.is_empty() || seg_bytes == b"." || seg_bytes == b".." {
            return None;
        }
        if seg_bytes.contains(&b'\\') && seg_bytes.split(|&b| b == b'\\').any(|p| p == b"..") {
            return None;
        }
        let seg_path = platform::path_buf_from_raw_bytes(seg_bytes).ok()?;
        let mut comp_iter = seg_path.components();
        let Component::Normal(normal_seg) = comp_iter.next()? else {
            return None;
        };
        if comp_iter.next().is_some() {
            return None;
        }
        rel_path.push(normal_seg);
        segments.push(normal_seg.to_os_string());
    }

    if segments.is_empty() {
        None
    } else {
        Some((rel_path, segments))
    }
}

pub(super) fn verify_no_symlink_components_under(
    root: &Path,
    target: &Path,
) -> Result<bool, SafeOpenError> {
    let Ok(rel) = target.strip_prefix(root) else {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Target path '{}' escaped canonical root '{}'",
            target.display(),
            root.display()
        )));
    };
    let mut cursor = root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                cursor.push(seg);
                let meta = fs::symlink_metadata(&cursor).map_err(|_| SafeOpenError::Io)?;
                if meta.file_type().is_symlink() {
                    return Ok(false);
                }
            }
            Component::CurDir => {}
            _ => {
                return Err(SafeOpenError::IdentityDrifted(format!(
                    "Unsafe path component while probing '{}'",
                    target.display()
                )));
            }
        }
    }
    Ok(true)
}

/// 跨平台安全打开允许根目录子树内的常规文件：
/// 开前逐段拒绝符号链接并验证规范路径归属，开后基于已打开句柄与路径做二次身份核验，防止根目录替换或符号链接越界读取。
pub(super) fn open_safe_regular_file_within_root(
    allowed_root: &Path,
    target: &Path,
) -> Result<fs::File, SafeOpenError> {
    let root_meta = fs::symlink_metadata(allowed_root).map_err(|err| {
        SafeOpenError::IdentityDrifted(format!(
            "Watched canonical root '{}' became unavailable: {err}",
            allowed_root.display()
        ))
    })?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Watched canonical root '{}' was replaced by symlink or non-directory",
            allowed_root.display()
        )));
    }
    let canon_root = fs::canonicalize(allowed_root).map_err(|err| {
        SafeOpenError::IdentityDrifted(format!(
            "Failed to canonicalize watched root '{}': {err}",
            allowed_root.display()
        ))
    })?;
    if canon_root != allowed_root {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Watched root '{}' drifted to '{}'",
            allowed_root.display(),
            canon_root.display()
        )));
    }

    if !verify_no_symlink_components_under(allowed_root, target)? {
        return Err(SafeOpenError::NotRegularOrSymlink);
    }

    let canon_target = fs::canonicalize(target).map_err(|_| SafeOpenError::Io)?;
    if !canon_target.starts_with(&canon_root) {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Probed file '{}' resolved outside watched root '{}'",
            target.display(),
            canon_root.display()
        )));
    }

    let file = fs::File::open(&canon_target).map_err(|_| SafeOpenError::Io)?;
    let opened_meta = file.metadata().map_err(|_| SafeOpenError::Io)?;
    if !opened_meta.is_file() {
        return Err(SafeOpenError::NotRegularOrSymlink);
    }

    // 开后二次核验：若根目录或目标文件在打开瞬间被替换/改为符号链接，立即丢弃句柄并拒读
    let post_root_canon = fs::canonicalize(allowed_root).map_err(|err| {
        SafeOpenError::IdentityDrifted(format!(
            "Watched root '{}' became unavailable after open: {err}",
            allowed_root.display()
        ))
    })?;
    if post_root_canon != allowed_root {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Watched root '{}' drifted during file open",
            allowed_root.display()
        )));
    }
    let post_target_meta = fs::symlink_metadata(target).map_err(|_| SafeOpenError::Io)?;
    if post_target_meta.file_type().is_symlink() || !post_target_meta.is_file() {
        return Err(SafeOpenError::NotRegularOrSymlink);
    }
    let post_target_canon = fs::canonicalize(target).map_err(|_| SafeOpenError::Io)?;
    if post_target_canon != canon_target || !post_target_canon.starts_with(&post_root_canon) {
        return Err(SafeOpenError::IdentityDrifted(format!(
            "Probed file '{}' drifted during file open",
            target.display()
        )));
    }

    Ok(file)
}

/// 将纯可移植文件元数据纳入指纹：文件类型位、`permissions().readonly()` 及经 `crate::platform` 抽象的可执行位
pub(super) fn hash_portable_file_meta(
    hasher: &mut Fnv1a64,
    path: &Path,
    meta: &fs::Metadata,
    include_exec_probe: bool,
) {
    let ft = meta.file_type();
    let type_bits =
        u8::from(ft.is_file()) | (u8::from(ft.is_dir()) << 1) | (u8::from(ft.is_symlink()) << 2);
    let readonly_bit = u8::from(meta.permissions().readonly());
    hasher.update(&[type_bits, readonly_bit]);
    if include_exec_probe && ft.is_file() && !ft.is_symlink() {
        hasher.update(&[u8::from(platform::is_executable_file(path))]);
    }
}

pub(super) fn read_up_to(
    file: &mut fs::File,
    dst: &mut [u8],
    cancel_flag: &AtomicBool,
) -> Result<usize, ProbeIoError> {
    let mut filled = 0usize;
    while filled < dst.len() {
        if cancel_flag.load(Ordering::Acquire) {
            return Err(ProbeIoError::Cancelled);
        }
        match file.read(&mut dst[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return Err(ProbeIoError::Io),
        }
    }
    Ok(filled)
}

/// 在单轮 I/O 预算与防符号链接越界保护下哈希常规文件内容；返回 `Ok(true)` 表示完整覆盖，`Ok(false)` 表示因采样或预算上限未完整覆盖
pub(super) fn hash_regular_file_content(
    hasher: &mut Fnv1a64,
    allowed_root: &Path,
    path: &Path,
    file_len: u64,
    budget: FileHashBudget,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<bool, ProbeIoError> {
    if ctx.is_cancelled() {
        return Err(ProbeIoError::Cancelled);
    }

    if file_len <= budget.full_hash_limit {
        if *ctx.remaining_io_bytes < file_len {
            hasher.update(b"BUDGET:");
            hasher.update_u64(file_len);
            return Ok(false);
        }
    } else {
        let min_sample_budget = (budget.sample_bytes as u64).saturating_mul(2);
        if *ctx.remaining_io_bytes < min_sample_budget {
            hasher.update(b"BUDGET:");
            hasher.update_u64(file_len);
            return Ok(false);
        }
    }

    let mut file =
        open_safe_regular_file_within_root(allowed_root, path).map_err(|err| match err {
            SafeOpenError::IdentityDrifted(msg) => ProbeIoError::IdentityDrifted(msg),
            SafeOpenError::NotRegularOrSymlink => ProbeIoError::NotRegularOrSymlink,
            SafeOpenError::Io => ProbeIoError::Io,
        })?;
    let mut buf = [0u8; 8 * 1024];

    if file_len <= budget.full_hash_limit {
        let mut remaining = budget.full_hash_limit.min(*ctx.remaining_io_bytes);
        let mut fully_read = false;
        while remaining > 0 {
            if ctx.is_cancelled() {
                return Err(ProbeIoError::Cancelled);
            }
            let chunk_limit = usize::try_from(remaining)
                .unwrap_or(buf.len())
                .min(buf.len());
            match file.read(&mut buf[..chunk_limit]) {
                Ok(0) => {
                    fully_read = true;
                    break;
                }
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    let read_u64 = n as u64;
                    remaining = remaining.saturating_sub(read_u64);
                    *ctx.remaining_io_bytes = ctx.remaining_io_bytes.saturating_sub(read_u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(ProbeIoError::Io),
            }
        }
        // 恰好读满剩余配额时确认是否已到 EOF（防止文件并发增长超过上限被静默截断）
        if !fully_read {
            let mut probe_one = [0u8; 1];
            match file.read(&mut probe_one) {
                Ok(0) => fully_read = true,
                Ok(_) => {
                    hasher.update(b"OVERFLOW:");
                    fully_read = false;
                }
                Err(_) => return Err(ProbeIoError::Io),
            }
        }
        Ok(fully_read)
    } else {
        hasher.update(b"SAMPLED:");
        hasher.update_u64(file_len);
        let mut head = vec![0u8; budget.sample_bytes];
        let head_n = read_up_to(&mut file, &mut head, ctx.cancel_flag)?;
        hasher.update(&head[..head_n]);
        *ctx.remaining_io_bytes = ctx.remaining_io_bytes.saturating_sub(head_n as u64);

        let tail_offset = -i64::try_from(budget.sample_bytes).unwrap_or(16 * 1024);
        if file.seek(SeekFrom::End(tail_offset)).is_ok() {
            let mut tail = vec![0u8; budget.sample_bytes];
            let tail_n = read_up_to(&mut file, &mut tail, ctx.cancel_flag)?;
            hasher.update(&tail[..tail_n]);
            *ctx.remaining_io_bytes = ctx.remaining_io_bytes.saturating_sub(tail_n as u64);
        }
        Ok(false)
    }
}

pub(super) fn metadata_mtime_nanos(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map_or(0u128, |dur| dur.as_nanos())
}
