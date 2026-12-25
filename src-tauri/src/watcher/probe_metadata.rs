use super::*;

pub(super) fn probe_metadata_file_into(
    hasher: &mut Fnv1a64,
    allowed_root: &Path,
    path: &Path,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<(), ProbeError> {
    if ctx.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            hash_portable_file_meta(hasher, path, &meta, false);
            if meta.file_type().is_symlink() {
                hasher.update(b"L");
                if let Ok(target) = fs::read_link(path) {
                    let bytes = target.as_os_str().as_encoded_bytes();
                    hasher.update_u64(bytes.len() as u64);
                    hasher.update(bytes);
                }
            } else if meta.is_file() {
                let len = meta.len();
                hasher.update(b"F");
                hasher.update_u64(len);
                hasher.update_u128(metadata_mtime_nanos(&meta));
                let budget = FileHashBudget {
                    full_hash_limit: ctx.limits.max_metadata_full_hash_bytes,
                    sample_bytes: ctx.limits.metadata_sample_bytes,
                };
                match hash_regular_file_content(hasher, allowed_root, path, len, budget, ctx) {
                    Ok(true) => {}
                    Ok(false) => {
                        ctx.incomplete = true;
                    }
                    Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                    Err(ProbeIoError::IdentityDrifted(msg)) => {
                        return Err(ProbeError::IdentityDrifted(msg));
                    }
                    Err(ProbeIoError::NotRegularOrSymlink) => {
                        hasher.update(b"S");
                        ctx.incomplete = true;
                    }
                    Err(ProbeIoError::Io) => {
                        hasher.update(b"R");
                        ctx.incomplete = true;
                    }
                }
            } else if meta.is_dir() {
                hasher.update(b"D");
            } else {
                hasher.update(b"O");
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {
            hasher.update(b"M");
        }
        Err(_) => {
            hasher.update(b"E");
            ctx.incomplete = true;
        }
    }
    hasher.update(b"\0");
    Ok(())
}

pub(super) fn probe_metadata_dir_into(
    hasher: &mut Fnv1a64,
    allowed_root: &Path,
    dir_path: &Path,
    ctx: &mut ProbeRunCtx<'_>,
) -> Result<(), ProbeError> {
    if ctx.is_cancelled() {
        return Err(ProbeError::Cancelled);
    }
    let Ok(root_meta) = fs::symlink_metadata(dir_path) else {
        hasher.update(b"ABSENT\0");
        return Ok(());
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        hasher.update(b"NONDIR\0");
        return Ok(());
    }

    hasher.update(b"DIR\0");
    let mut queue: VecDeque<(PathBuf, PathBuf, usize)> = VecDeque::new();
    queue.push_back((dir_path.to_path_buf(), PathBuf::new(), 0));
    let mut visited = 0usize;

    while let Some((abs_dir, rel_dir, depth)) = queue.pop_front() {
        if ctx.is_cancelled() {
            return Err(ProbeError::Cancelled);
        }
        let Ok(read_dir) = fs::read_dir(&abs_dir) else {
            hasher.update(b"ERRDIR\0");
            ctx.incomplete = true;
            continue;
        };

        let remaining_entries = ctx.limits.max_metadata_dir_entries.saturating_sub(visited);
        let mut children: Vec<(OsString, PathBuf)> = Vec::new();
        let mut dir_truncated = false;
        for entry_res in read_dir {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            let Ok(entry) = entry_res else {
                ctx.incomplete = true;
                continue;
            };
            if children.len() >= remaining_entries {
                dir_truncated = true;
                ctx.incomplete = true;
                break;
            }
            children.push((entry.file_name(), entry.path()));
        }
        children.sort_by(|a, b| a.0.as_encoded_bytes().cmp(b.0.as_encoded_bytes()));

        for (file_name, entry_path) in children {
            if ctx.is_cancelled() {
                return Err(ProbeError::Cancelled);
            }
            visited += 1;

            let child_rel = rel_dir.join(&file_name);
            let rel_bytes = child_rel.as_os_str().as_encoded_bytes();
            hasher.update_u64(rel_bytes.len() as u64);
            hasher.update(rel_bytes);

            match fs::symlink_metadata(&entry_path) {
                Ok(meta) => {
                    hash_portable_file_meta(hasher, &entry_path, &meta, false);
                    if meta.file_type().is_symlink() {
                        hasher.update(b"L");
                        if let Ok(target) = fs::read_link(&entry_path) {
                            let bytes = target.as_os_str().as_encoded_bytes();
                            hasher.update_u64(bytes.len() as u64);
                            hasher.update(bytes);
                        }
                    } else if meta.is_dir() {
                        hasher.update(b"D");
                        if depth < ctx.limits.max_metadata_dir_depth {
                            queue.push_back((entry_path, child_rel, depth + 1));
                        } else {
                            hasher.update(b"MDEPTH\0");
                            ctx.incomplete = true;
                        }
                    } else if meta.is_file() {
                        let len = meta.len();
                        hasher.update(b"F");
                        hasher.update_u64(len);
                        hasher.update_u128(metadata_mtime_nanos(&meta));
                        let budget = FileHashBudget {
                            full_hash_limit: ctx.limits.max_metadata_full_hash_bytes,
                            sample_bytes: ctx.limits.metadata_sample_bytes,
                        };
                        match hash_regular_file_content(
                            hasher,
                            allowed_root,
                            &entry_path,
                            len,
                            budget,
                            ctx,
                        ) {
                            Ok(true) => {}
                            Ok(false) => {
                                ctx.incomplete = true;
                            }
                            Err(ProbeIoError::Cancelled) => return Err(ProbeError::Cancelled),
                            Err(ProbeIoError::IdentityDrifted(msg)) => {
                                return Err(ProbeError::IdentityDrifted(msg));
                            }
                            Err(ProbeIoError::NotRegularOrSymlink) => {
                                hasher.update(b"S");
                                ctx.incomplete = true;
                            }
                            Err(ProbeIoError::Io) => {
                                hasher.update(b"R");
                                ctx.incomplete = true;
                            }
                        }
                    } else {
                        hasher.update(b"O");
                    }
                }
                Err(_) => {
                    hasher.update(b"E");
                    ctx.incomplete = true;
                }
            }
            hasher.update(b"\0");
        }

        if dir_truncated {
            hasher.update(b"TRUNC\0");
            return Ok(());
        }
    }

    Ok(())
}

/// 纯只读探测精准白名单内的 Git 元数据路径（绝不扫描、遍历或 stat `objects/`）
pub(super) fn probe_git_metadata_digest(
    identity: &WatcherIdentity,
    limits: ProbeLimits,
    cancel_flag: &AtomicBool,
) -> Result<(u64, bool), ProbeError> {
    let mut hasher = Fnv1a64::new();
    let mut remaining_io = limits.max_metadata_total_io_bytes;
    let mut ctx = ProbeRunCtx {
        limits,
        remaining_io_bytes: &mut remaining_io,
        cancel_flag,
        incomplete: false,
    };

    for &file_name in WATCHED_GIT_DIR_FILES {
        hasher.update(b"GF:");
        hasher.update(file_name.as_bytes());
        hasher.update(b":");
        probe_metadata_file_into(
            &mut hasher,
            &identity.git_dir,
            &identity.git_dir.join(file_name),
            &mut ctx,
        )?;
    }

    for &dir_name in WATCHED_GIT_DIR_DIRS {
        hasher.update(b"GD:");
        hasher.update(dir_name.as_bytes());
        hasher.update(b":");
        probe_metadata_dir_into(
            &mut hasher,
            &identity.git_dir,
            &identity.git_dir.join(dir_name),
            &mut ctx,
        )?;
    }

    for &file_name in WATCHED_COMMON_DIR_FILES {
        hasher.update(b"CF:");
        hasher.update(file_name.as_bytes());
        hasher.update(b":");
        probe_metadata_file_into(
            &mut hasher,
            &identity.common_dir,
            &identity.common_dir.join(file_name),
            &mut ctx,
        )?;
    }

    for &dir_name in WATCHED_COMMON_DIR_DIRS {
        hasher.update(b"CD:");
        hasher.update(dir_name.as_bytes());
        hasher.update(b":");
        probe_metadata_dir_into(
            &mut hasher,
            &identity.common_dir,
            &identity.common_dir.join(dir_name),
            &mut ctx,
        )?;
    }

    if identity.git_dir != identity.common_dir {
        for &file_name in WATCHED_COMMON_DIR_FILES {
            hasher.update(b"LF:");
            hasher.update(file_name.as_bytes());
            hasher.update(b":");
            probe_metadata_file_into(
                &mut hasher,
                &identity.git_dir,
                &identity.git_dir.join(file_name),
                &mut ctx,
            )?;
        }
        for &dir_name in WATCHED_COMMON_DIR_DIRS {
            hasher.update(b"LD:");
            hasher.update(dir_name.as_bytes());
            hasher.update(b":");
            probe_metadata_dir_into(
                &mut hasher,
                &identity.git_dir,
                &identity.git_dir.join(dir_name),
                &mut ctx,
            )?;
        }
    }

    Ok((hasher.finish(), ctx.incomplete))
}
