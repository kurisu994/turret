//! Index 指纹、固定快照标识与工作区指纹计算。

use super::{
    check_cancelled, probe_worktree_target_fingerprint, validate_and_resolve_repo_path,
    FixedIndexEntry, IndexFingerprint, Sha256, WorktreeTargetFingerprint,
    MAX_SCAN_WORKTREE_TRACKED_FILES,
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
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;
use std::time::UNIX_EPOCH;

/// 计算 `worktree_fingerprint` 时单文件全量哈希阈值（4 MiB）与超大文件头尾采样窗口（64 KiB）
pub(super) const MAX_WORKTREE_FINGERPRINT_FULL_BYTES: u64 = 4 * 1024 * 1024;

pub(super) const WORKTREE_FINGERPRINT_SAMPLE_BYTES: usize = 64 * 1024;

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
    let mut per_file: HashMap<String, WorktreeTargetFingerprint> = HashMap::new();
    for entry in files {
        if entry.worktree_status == FileChangeStatus::Deleted
            && per_file.len() < MAX_SCAN_WORKTREE_TRACKED_FILES
        {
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

        let target_fp =
            probe_worktree_target_fingerprint(canonical_worktree_root, &validated.rel_path);
        if per_file.len() < MAX_SCAN_WORKTREE_TRACKED_FILES {
            per_file.insert(entry.repo_path.clone(), target_fp.clone());
        }

        match target_fp {
            WorktreeTargetFingerprint::Symlink { target_bytes } => {
                hasher.update(b"L");
                if let Some(bytes) = target_bytes {
                    hasher.update(&(bytes.len() as u64).to_be_bytes());
                    hasher.update(&bytes);
                }
            }
            WorktreeTargetFingerprint::Regular {
                len,
                modified_nanos,
                content_digest,
            } => {
                hasher.update(b"F");
                hasher.update(&len.to_be_bytes());
                hasher.update(&modified_nanos.unwrap_or(0u128).to_be_bytes());
                if let Some(digest) = content_digest {
                    hasher.update(&digest);
                } else {
                    hasher.update(b"R");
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

/// 受体积上限保护地计算普通文件内容 SHA-256（超过 4 MiB 采样头尾 64 KiB + 精确长度）
pub(super) fn hash_regular_file_bounded(
    path: &Path,
    expected_len: u64,
) -> std::io::Result<[u8; 32]> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];

    if expected_len <= MAX_WORKTREE_FINGERPRINT_FULL_BYTES {
        let mut remaining = MAX_WORKTREE_FINGERPRINT_FULL_BYTES;
        while remaining > 0 {
            let chunk_limit = (buf.len() as u64).min(remaining) as usize;
            match file.read(&mut buf[..chunk_limit]) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&buf[..n]);
                    remaining = remaining.saturating_sub(n as u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    } else {
        hasher.update(b"SAMPLED:");
        hasher.update(&expected_len.to_be_bytes());
        let mut head = vec![0u8; WORKTREE_FINGERPRINT_SAMPLE_BYTES];
        let head_n = read_up_to(&mut file, &mut head)?;
        hasher.update(&head[..head_n]);

        let tail_offset = -(WORKTREE_FINGERPRINT_SAMPLE_BYTES as i64);
        if file.seek(SeekFrom::End(tail_offset)).is_ok() {
            let mut tail = vec![0u8; WORKTREE_FINGERPRINT_SAMPLE_BYTES];
            let tail_n = read_up_to(&mut file, &mut tail)?;
            hasher.update(&tail[..tail_n]);
        }
    }

    Ok(hasher.finalize())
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
