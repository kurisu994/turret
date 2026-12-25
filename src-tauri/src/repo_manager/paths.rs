use super::*;

/// 将任意用户输入路径（工作区根、子目录、相对路径、含 `..`、符号链接别名、普通 `.git` 目录或 linked worktree `.git` 指针文件）
/// 解析为规范的仓库路径集合（P1-09 / P2-09）
pub fn resolve_canonical_repo_paths(input_path: &Path) -> Result<CanonicalRepoPaths, AppError> {
    if input_path.as_os_str().is_empty() {
        return Err(AppError::invalid_input("Repository path must not be empty"));
    }

    let abs_input = if input_path.is_absolute() {
        input_path.to_path_buf()
    } else {
        let cwd = std::env::current_dir().map_err(|err| {
            AppError::io_error(format!(
                "Failed to resolve current working directory for '{}': {err}",
                input_path.display()
            ))
        })?;
        cwd.join(input_path)
    };

    let canonical_input = fs::canonicalize(&abs_input).map_err(|err| match err.kind() {
        ErrorKind::NotFound => AppError::invalid_input(format!(
            "Repository path does not exist: {}",
            input_path.display()
        )),
        _ => AppError::io_error(format!(
            "Failed to canonicalize repository path '{}': {err}",
            input_path.display()
        )),
    })?;

    let worktree_candidate = if canonical_input.is_dir() {
        find_nearest_git_worktree_root(&canonical_input).ok_or_else(|| {
            AppError::invalid_input(format!(
                "No Git repository (.git) found at or above: {}",
                canonical_input.display()
            ))
        })?
    } else if canonical_input.is_file() && canonical_input.file_name() == Some(OsStr::new(".git")) {
        // P2-09：允许明确指向 linked worktree / separate-git-dir 的 `<worktree>/.git` 指针文件别名
        if !is_valid_dot_git_pointer_file(&canonical_input)? {
            return Err(AppError::invalid_input(format!(
                "Invalid .git pointer file format: {}",
                canonical_input.display()
            )));
        }
        let parent = canonical_input.parent().ok_or_else(|| {
            AppError::invalid_input(format!(
                "Cannot resolve parent worktree directory for .git pointer file: {}",
                canonical_input.display()
            ))
        })?;
        if !parent.is_dir() {
            return Err(AppError::invalid_input(format!(
                "Parent of .git pointer file is not a directory: {}",
                parent.display()
            )));
        }
        parent.to_path_buf()
    } else {
        return Err(AppError::invalid_input(format!(
            "Repository path is not a directory: {}",
            canonical_input.display()
        )));
    };

    let resolved = resolve_git_paths(&worktree_candidate)?;
    let worktree_root = fs::canonicalize(&resolved.worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize worktree root '{}': {err}",
            resolved.worktree_root.display()
        ))
    })?;
    let git_dir = fs::canonicalize(&resolved.git_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize git_dir '{}': {err}",
            resolved.git_dir.display()
        ))
    })?;
    let common_dir = fs::canonicalize(&resolved.common_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize common_dir '{}': {err}",
            resolved.common_dir.display()
        ))
    })?;

    if !has_valid_git_dir_layout(&git_dir, &common_dir) {
        return Err(AppError::invalid_input(format!(
            "Invalid Git metadata directory (missing HEAD/objects/refs): {}",
            git_dir.display()
        )));
    }

    let worktree_identity = platform::symlink_file_identity(&worktree_root).map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect worktree identity '{}': {err}",
            worktree_root.display()
        ))
    })?;
    let git_dir_identity = platform::symlink_file_identity(&git_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect git_dir identity '{}': {err}",
            git_dir.display()
        ))
    })?;
    let common_dir_identity = platform::symlink_file_identity(&common_dir).map_err(|err| {
        AppError::io_error(format!(
            "Failed to inspect common_dir identity '{}': {err}",
            common_dir.display()
        ))
    })?;

    Ok(CanonicalRepoPaths {
        worktree_root,
        git_dir,
        common_dir,
        worktree_identity,
        git_dir_identity,
        common_dir_identity,
        is_linked_worktree: resolved.is_linked_worktree,
    })
}

/// 从规范化目录向上查找最近的包含 `.git` 条目的工作区根目录
pub(super) fn find_nearest_git_worktree_root(start_dir: &Path) -> Option<PathBuf> {
    let mut cursor = Some(start_dir);
    while let Some(dir) = cursor {
        let dot_git = dir.join(".git");
        if fs::symlink_metadata(&dot_git).is_ok() {
            return Some(dir.to_path_buf());
        }
        cursor = dir.parent();
    }
    None
}

/// 基于规范 `canonical_git_dir` 生成稳定确定性的仓库唯一标识（`repo-<sha256前32位>`）
pub fn derive_repo_id(canonical_git_dir: &Path) -> String {
    let digest = sha256_hex(canonical_git_dir.as_os_str().as_encoded_bytes());
    format!("repo-{}", &digest[..32])
}

/// 比较两份快照除版本号外的全部业务内容是否完全一致
pub(super) fn snapshot_content_equals(a: &RepoSnapshot, b: &RepoSnapshot) -> bool {
    a.worktree_path == b.worktree_path
        && a.git_dir_path == b.git_dir_path
        && a.head_kind == b.head_kind
        && a.head_branch == b.head_branch
        && a.head_oid == b.head_oid
        && a.operation_kind == b.operation_kind
        && a.operation_step == b.operation_step
        && a.operation_total == b.operation_total
        && a.conflict_count == b.conflict_count
        && a.conflicted_paths == b.conflicted_paths
        && a.files == b.files
        && a.allowed_actions == b.allowed_actions
}

/// 纯 Rust 标准库实现的 FIPS 180-4 SHA-256 哈希（输出 64 位小写十六进制字符串）
pub(super) fn sha256_hex(data: &[u8]) -> String {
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

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (idx, b) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[idx] = u32::from_be_bytes(*b);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for (&k_i, &w_i) in K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}
