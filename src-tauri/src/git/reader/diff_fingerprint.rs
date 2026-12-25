//! Diff 源指纹计算与二进制摘要文本。

use super::Sha256;
use crate::ipc::DiffBasis;
use crate::ipc::DiffKind;
use crate::ipc::DiffRequest;
use crate::ipc::RepoSnapshot;

/// 来源指纹输入载荷（区分已跟踪原始 diff 字节、未跟踪文件直接内容哈希与双侧图片元数据）
pub(super) enum DiffFingerprintPayload {
    RawDiffBytes(Vec<u8>),
    UntrackedContentHash {
        mode: u32,
        byte_len: u64,
        sha256_hex: String,
    },
    ImagePair {
        old_fingerprint: Option<String>,
        old_byte_size: u64,
        new_fingerprint: Option<String>,
        new_byte_size: u64,
    },
}

/// 来源指纹元数据视图
pub(super) struct DiffFingerprintMeta<'a> {
    pub(super) kind: DiffKind,
    pub(super) old_mode: Option<&'a str>,
    pub(super) new_mode: Option<&'a str>,
    pub(super) old_path: Option<&'a str>,
    pub(super) new_path: Option<&'a str>,
}

/// 计算单文件 Diff 的确定性来源指纹（绑定基准、忽略空白、路径、版本、元数据与原始内容）
pub(super) fn compute_diff_source_fingerprint(
    snapshot: &RepoSnapshot,
    request: &DiffRequest,
    canonical_repo_path: &str,
    meta: &DiffFingerprintMeta<'_>,
    payload: &DiffFingerprintPayload,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"turret-file-diff-v2\0");

    let basis_tag: &[u8] = match request.basis {
        DiffBasis::Staged => b"staged",
        DiffBasis::Unstaged => b"unstaged",
        DiffBasis::Commit => b"commit",
    };
    hasher.update(basis_tag);
    hasher.update(b"\0");
    if request.basis == DiffBasis::Commit {
        for opt in [request.commit_oid.as_deref(), request.parent_oid.as_deref()] {
            match opt {
                Some(val) => {
                    hasher.update(b"1");
                    hasher.update(&(val.len() as u64).to_be_bytes());
                    hasher.update(val.as_bytes());
                }
                None => hasher.update(b"0"),
            }
            hasher.update(b"\0");
        }
    }
    hasher.update(if request.ignore_whitespace {
        b"1\0"
    } else {
        b"0\0"
    });
    hasher.update(&(canonical_repo_path.len() as u64).to_be_bytes());
    hasher.update(canonical_repo_path.as_bytes());
    hasher.update(b"\0");
    hasher.update(&snapshot.state_version.to_be_bytes());
    hasher.update(&snapshot.index_version.to_be_bytes());

    let kind_tag: &[u8] = match meta.kind {
        DiffKind::Text => b"text",
        DiffKind::Image => b"image",
        DiffKind::ModeOnly => b"mode",
        DiffKind::RenameOnly => b"rename",
        DiffKind::Binary => b"binary",
    };
    hasher.update(kind_tag);
    hasher.update(b"\0");

    for opt in [meta.old_mode, meta.new_mode, meta.old_path, meta.new_path] {
        match opt {
            Some(val) => {
                hasher.update(b"1");
                hasher.update(&(val.len() as u64).to_be_bytes());
                hasher.update(val.as_bytes());
            }
            None => hasher.update(b"0"),
        }
        hasher.update(b"\0");
    }

    match payload {
        DiffFingerprintPayload::RawDiffBytes(raw_bytes) => {
            hasher.update(b"raw\0");
            hasher.update(&(raw_bytes.len() as u64).to_be_bytes());
            hasher.update(raw_bytes);
        }
        DiffFingerprintPayload::UntrackedContentHash {
            mode,
            byte_len,
            sha256_hex,
        } => {
            hasher.update(b"untracked\0");
            hasher.update(&mode.to_be_bytes());
            hasher.update(&byte_len.to_be_bytes());
            hasher.update(&(sha256_hex.len() as u64).to_be_bytes());
            hasher.update(sha256_hex.as_bytes());
        }
        DiffFingerprintPayload::ImagePair {
            old_fingerprint,
            old_byte_size,
            new_fingerprint,
            new_byte_size,
        } => {
            hasher.update(b"image\0");
            match old_fingerprint {
                Some(fp) => {
                    hasher.update(b"1");
                    hasher.update(&(fp.len() as u64).to_be_bytes());
                    hasher.update(fp.as_bytes());
                }
                None => hasher.update(b"0"),
            }
            hasher.update(&old_byte_size.to_be_bytes());
            match new_fingerprint {
                Some(fp) => {
                    hasher.update(b"1");
                    hasher.update(&(fp.len() as u64).to_be_bytes());
                    hasher.update(fp.as_bytes());
                }
                None => hasher.update(b"0"),
            }
            hasher.update(&new_byte_size.to_be_bytes());
        }
    }

    format!("sha256:{}", hasher.finalize_hex())
}

/// 组装二进制文件摘要文案（P2-01：明确区分已知真实字节数与未知大小，绝不误用补丁头长度）
pub(super) fn format_binary_summary_text(
    display_path: &str,
    known_binary_bytes: Option<usize>,
    binary_notice: Option<&str>,
) -> String {
    let size_label = match known_binary_bytes {
        Some(bytes) => format!("{bytes} bytes"),
        None => "unknown size".to_string(),
    };
    match binary_notice {
        Some(notice) => format!("Binary file '{display_path}' ({size_label}): {notice}"),
        None => format!(
            "Binary file '{display_path}' ({size_label}); binary content is omitted from text diff"
        ),
    }
}
