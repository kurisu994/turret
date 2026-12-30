//! Index 指纹、固定快照标识与工作区指纹计算。

use super::{
    check_cancelled, effective_scan_worktree_tracked_files_cap,
    probe_worktree_target_fingerprint_cancellable, validate_and_resolve_repo_path, FixedIndexEntry,
    IndexFingerprint, Sha256, WorktreeTargetFingerprint,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use crate::ipc::FileChangeStatus;
use crate::ipc::FileStatusEntry;
use crate::ipc::HeadKind;
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// 纯只读计算 `<git_dir>/index` 指纹（不存在时 exists=false, byte_len=0, modified_nanos=None, content_hash="absent"）
pub fn compute_index_fingerprint(git_dir: &Path) -> Result<IndexFingerprint, AppError> {
    let index_path = git_dir.join("index");
    let mut file = match fs::File::open(&index_path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(IndexFingerprint {
                exists: false,
                byte_len: 0,
                modified_nanos: None,
                content_hash: "absent".to_string(),
            });
        }
        Err(err) => {
            return Err(AppError::io_error(format!(
                "Failed to open git index file {}: {err}",
                index_path.display()
            )));
        }
    };

    let metadata = file.metadata().map_err(|err| {
        AppError::io_error(format!(
            "Failed to read git index metadata {}: {err}",
            index_path.display()
        ))
    })?;
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_nanos());

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut byte_len: u64 = 0;

    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                byte_len = byte_len.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed to read git index bytes {}: {err}",
                    index_path.display()
                )));
            }
        }
    }

    Ok(IndexFingerprint {
        exists: true,
        byte_len,
        modified_nanos,
        content_hash: hasher.finalize_hex(),
    })
}

/// 生成确定性固定快照 ID（绑定 `head_kind`、`head_oid`、`index_fingerprint` 内容与全部 `FixedIndexEntry`）
pub(super) fn compute_fixed_snapshot_id(
    head_kind: HeadKind,
    head_oid: Option<&str>,
    index_fp: &IndexFingerprint,
    entries: &[FixedIndexEntry],
) -> String {
    let mut hasher = Sha256::new();
    let kind_tag: &[u8] = match head_kind {
        HeadKind::Normal => b"N",
        HeadKind::Unborn => b"U",
        HeadKind::Detached => b"D",
    };
    hasher.update(kind_tag);
    hasher.update(b"\0");
    hasher.update(head_oid.unwrap_or("").as_bytes());
    hasher.update(b"\0");
    hasher.update(if index_fp.exists { b"1" } else { b"0" });
    hasher.update(&index_fp.byte_len.to_be_bytes());
    hasher.update(index_fp.content_hash.as_bytes());
    hasher.update(b"\0");
    hasher.update(&(entries.len() as u64).to_be_bytes());
    for entry in entries {
        hasher.update(&(entry.repo_path.len() as u64).to_be_bytes());
        hasher.update(entry.repo_path.as_bytes());
        hasher.update(&[entry.stage]);
        hasher.update(&entry.mode.to_be_bytes());
        hasher.update(entry.blob_oid.as_bytes());
        hasher.update(b"\0");
    }
    format!("snap-{}", hasher.finalize_hex())
}

/// 对当前存在工作区侧变更（非 `Unmodified` 且非 `Deleted`）的条目计算确定性内容指纹，
/// 并同步产出供 P1-05 实时来源一致性校验使用的单文件工作区磁盘指纹表（含 `Deleted` -> `Missing`）
pub(super) fn compute_worktree_fingerprint_with_targets(
    canonical_worktree_root: &Path,
    files: &[FileStatusEntry],
    cancel: Option<&CancellationToken>,
) -> Result<(String, HashMap<String, WorktreeTargetFingerprint>), AppError> {
    let scan_cap = effective_scan_worktree_tracked_files_cap(canonical_worktree_root);
    let mut per_file: HashMap<String, WorktreeTargetFingerprint> = HashMap::new();
    for entry in files {
        if entry.worktree_status == FileChangeStatus::Deleted && per_file.len() < scan_cap {
            per_file.insert(entry.repo_path.clone(), WorktreeTargetFingerprint::Missing);
        }
    }

    let mut targets: Vec<&FileStatusEntry> = files
        .iter()
        .filter(|e| {
            !matches!(
                e.worktree_status,
                FileChangeStatus::Unmodified | FileChangeStatus::Deleted
            )
        })
        .collect();

    if targets.is_empty() {
        return Ok((String::new(), per_file));
    }

    targets.sort_by(|a, b| a.repo_path.cmp(&b.repo_path));

    let mut hasher = Sha256::new();
    for entry in targets {
        check_cancelled(cancel, "Worktree fingerprint calculation cancelled")?;

        hasher.update(&(entry.repo_path.len() as u64).to_be_bytes());
        hasher.update(entry.repo_path.as_bytes());
        hasher.update(&[worktree_status_tag(entry.worktree_status)]);

        let Ok(validated) =
            validate_and_resolve_repo_path(canonical_worktree_root, &entry.repo_path)
        else {
            hasher.update(b"I");
            continue;
        };

        let target_fp = probe_worktree_target_fingerprint_cancellable(
            canonical_worktree_root,
            &validated.rel_path,
            cancel,
        )?;
        if per_file.len() < scan_cap {
            per_file.insert(entry.repo_path.clone(), target_fp.clone());
        }

        match target_fp {
            WorktreeTargetFingerprint::Symlink {
                identity,
                target_bytes,
                xattrs_digest,
            } => {
                hasher.update(b"L");
                if let Some(id) = identity {
                    hasher.update(&id.volume_id.to_be_bytes());
                    hasher.update(&id.file_id_high.to_be_bytes());
                    hasher.update(&id.file_id_low.to_be_bytes());
                }
                if let Some(bytes) = target_bytes {
                    hasher.update(&(bytes.len() as u64).to_be_bytes());
                    hasher.update(&bytes);
                }
                if let Some(xd) = xattrs_digest {
                    hasher.update(b"X");
                    hasher.update(&xd);
                } else {
                    hasher.update(b"x");
                }
            }
            WorktreeTargetFingerprint::Regular {
                len,
                modified_nanos,
                executable,
                identity,
                content_digest,
                xattrs_digest,
            } => {
                hasher.update(b"F");
                hasher.update(&len.to_be_bytes());
                hasher.update(&modified_nanos.unwrap_or(0u128).to_be_bytes());
                hasher.update(if executable { b"1" } else { b"0" });
                if let Some(id) = identity {
                    hasher.update(&id.volume_id.to_be_bytes());
                    hasher.update(&id.file_id_high.to_be_bytes());
                    hasher.update(&id.file_id_low.to_be_bytes());
                }
                if let Some(digest) = content_digest {
                    hasher.update(&digest);
                } else {
                    hasher.update(b"R");
                }
                if let Some(xdigest) = xattrs_digest {
                    hasher.update(b"X");
                    hasher.update(&xdigest);
                } else {
                    hasher.update(b"x");
                }
            }
            WorktreeTargetFingerprint::Dir => {
                hasher.update(b"D");
            }
            WorktreeTargetFingerprint::Other => {
                hasher.update(b"O");
            }
            WorktreeTargetFingerprint::Missing => {
                hasher.update(b"M");
            }
            WorktreeTargetFingerprint::Escaped => {
                hasher.update(b"X");
            }
            WorktreeTargetFingerprint::IoError => {
                hasher.update(b"E");
            }
        }
        hasher.update(b"\0");
    }

    Ok((hasher.finalize_hex(), per_file))
}

pub(super) fn worktree_status_tag(status: FileChangeStatus) -> u8 {
    match status {
        FileChangeStatus::Unmodified => b' ',
        FileChangeStatus::Untracked => b'?',
        FileChangeStatus::Added => b'A',
        FileChangeStatus::Modified => b'M',
        FileChangeStatus::Deleted => b'D',
        FileChangeStatus::Renamed => b'R',
        FileChangeStatus::Copied => b'C',
        FileChangeStatus::TypeChanged => b'T',
        FileChangeStatus::Conflicted => b'U',
    }
}

/// 流式全量计算已打开常规文件的精确 SHA-256（绝不退回首尾采样，块间检查取消并核对总长度与 `expected_len` 一致，P0-04 / P1-02）
pub(crate) fn hash_open_file_full_cancellable(
    file: &mut fs::File,
    expected_len: u64,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> Result<[u8; 32], AppError> {
    hash_open_file_full_cancellable_inner(file, expected_len, cancel, label, None)
}

/// 测试专用：允许在每次分块读取后触发可控回调，用于确定性验证读取进行中取消（P2-R4-02）
#[cfg(test)]
pub(crate) fn hash_open_file_full_cancellable_with_chunk_hook(
    file: &mut fs::File,
    expected_len: u64,
    cancel: Option<&CancellationToken>,
    label: &str,
    on_chunk: &mut dyn FnMut(usize),
) -> Result<[u8; 32], AppError> {
    hash_open_file_full_cancellable_inner(file, expected_len, cancel, label, Some(on_chunk))
}

fn hash_open_file_full_cancellable_inner(
    file: &mut fs::File,
    expected_len: u64,
    cancel: Option<&CancellationToken>,
    label: &str,
    mut on_chunk: Option<&mut dyn FnMut(usize)>,
) -> Result<[u8; 32], AppError> {
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    let mut chunks_read = 0usize;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("计算文件 '{label}' 全量内容哈希已取消"),
                None,
                None,
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total = total.saturating_add(n as u64);
                chunks_read = chunks_read.saturating_add(1);
                if let Some(ref mut cb) = on_chunk {
                    cb(chunks_read);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "读取文件 '{label}' 内容计算全量哈希失败: {err}"
                )));
            }
        }
    }

    if total != expected_len {
        return Err(AppError::stale_state(
            format!("文件 '{label}' 在计算全量内容哈希期间长度发生变化（预期 {expected_len} 字节，实际 {total} 字节），请刷新后重试"),
            None,
            None,
            None,
        ));
    }

    Ok(hasher.finalize())
}

/// 有界分块读取已打开常规文件的全部字节，块间检查取消信号并强制执行体积上限与预期长度（P1-R3-06）
pub(crate) fn read_open_file_bounded_cancellable(
    file: &mut fs::File,
    expected_len: Option<u64>,
    max_bytes: u64,
    cancel: Option<&CancellationToken>,
    label: &str,
) -> Result<Vec<u8>, AppError> {
    read_open_file_bounded_cancellable_inner(file, expected_len, max_bytes, cancel, label, None)
}

/// 测试专用：允许在每次分块读取后触发可控回调，用于确定性验证分块读取进行中取消（P2-R4-02）
#[cfg(test)]
pub(crate) fn read_open_file_bounded_cancellable_with_chunk_hook(
    file: &mut fs::File,
    expected_len: Option<u64>,
    max_bytes: u64,
    cancel: Option<&CancellationToken>,
    label: &str,
    on_chunk: &mut dyn FnMut(usize),
) -> Result<Vec<u8>, AppError> {
    read_open_file_bounded_cancellable_inner(
        file,
        expected_len,
        max_bytes,
        cancel,
        label,
        Some(on_chunk),
    )
}

fn read_open_file_bounded_cancellable_inner(
    file: &mut fs::File,
    expected_len: Option<u64>,
    max_bytes: u64,
    cancel: Option<&CancellationToken>,
    label: &str,
    mut on_chunk: Option<&mut dyn FnMut(usize)>,
) -> Result<Vec<u8>, AppError> {
    if let Some(exp) = expected_len {
        if exp > max_bytes {
            return Err(AppError::invalid_input(format!(
                "文件 '{label}' 体积（{exp} 字节）超过允许上限（{max_bytes} 字节），已拒绝读取"
            )));
        }
    }
    let init_cap = expected_len
        .unwrap_or(0)
        .min(max_bytes)
        .min(64 * 1024) as usize;
    let mut out = Vec::with_capacity(init_cap);
    let mut buf = [0u8; 64 * 1024];
    let mut chunks_read = 0usize;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("分块读取文件 '{label}' 已取消"),
                None,
                None,
            ));
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let next_len = (out.len() as u64).saturating_add(n as u64);
                if next_len > max_bytes {
                    return Err(AppError::invalid_input(format!(
                        "文件 '{label}' 读取期间体积超过允许上限（{max_bytes} 字节），已中止读取"
                    )));
                }
                out.extend_from_slice(&buf[..n]);
                chunks_read = chunks_read.saturating_add(1);
                if let Some(ref mut cb) = on_chunk {
                    cb(chunks_read);
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "分块读取文件 '{label}' 失败: {err}"
                )));
            }
        }
    }

    if let Some(exp) = expected_len {
        if (out.len() as u64) != exp {
            return Err(AppError::stale_state(
                format!(
                    "文件 '{label}' 在分块读取期间长度发生变化（预期 {exp} 字节，实际 {} 字节），请刷新后重试",
                    out.len()
                ),
                None,
                None,
                None,
            ));
        }
    }

    Ok(out)
}

/// 流式全量计算指定常规文件路径的精确 SHA-256（不再使用 4 MiB 首尾采样，支持取消，P0-04 / P1-02 / P1-R3-06）
pub(super) fn hash_regular_file_full_cancellable(
    path: &Path,
    expected_len: u64,
    cancel: Option<&CancellationToken>,
) -> Result<[u8; 32], AppError> {
    let mut file = fs::File::open(path).map_err(|err| {
        AppError::io_error(format!(
            "打开文件 '{}' 计算全量哈希失败: {err}",
            path.display()
        ))
    })?;
    let label = path.to_string_lossy();
    hash_open_file_full_cancellable(&mut file, expected_len, cancel, &label)
}

pub(super) fn read_up_to(file: &mut fs::File, dst: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < dst.len() {
        match file.read(&mut dst[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}
