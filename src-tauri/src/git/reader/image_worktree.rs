//! 工作区图片字节受控读取。

use super::{
    open_regular_worktree_file_safely, verify_opened_worktree_file_identity, RawImageSource,
    Sha256, IMAGE_HEADER_SNIFF_BYTES, MAX_IMAGE_PREVIEW_BYTES, MAX_OVERSIZED_IMAGE_HASH_BYTES,
};
use crate::env_fix::CancellationToken;
use crate::ipc::AppError;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;

/// 纯只读安全读取工作区图片文件（<=10 MiB 分块可取消加载；>10 MiB 恒定内存流式可取消哈希并仅保留 64 KiB 头部；P1-01 / P1-R4-08）
pub(super) fn read_worktree_image_source(
    canonical_worktree_root: &Path,
    rel_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<Option<(u32, RawImageSource)>, AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(
            None,
            format!("读取工作区图片文件 '{}' 已取消", rel_path.display()),
            None,
            None,
        ));
    }
    let Some(mut opened) =
        open_regular_worktree_file_safely(canonical_worktree_root, rel_path, false)?
    else {
        return Ok(None);
    };

    let mode = opened.mode;
    let initial_len = opened.opened_meta.len();
    let canonical_file = opened.canonical_path.clone();

    if initial_len <= MAX_IMAGE_PREVIEW_BYTES {
        let mut bytes = Vec::with_capacity(initial_len.min(64 * 1024) as usize);
        let mut buf = [0u8; 64 * 1024];
        let mut exceeded = false;
        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::cancelled(
                    None,
                    format!("读取工作区图片文件 '{}' 已取消", rel_path.display()),
                    None,
                    None,
                ));
            }
            match opened.file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let next_len = (bytes.len() as u64).saturating_add(n as u64);
                    if next_len > MAX_IMAGE_PREVIEW_BYTES {
                        bytes.extend_from_slice(&buf[..n]);
                        exceeded = true;
                        break;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed to read worktree image file {}: {err}",
                        canonical_file.display()
                    )));
                }
            }
        }
        if !exceeded && (bytes.len() as u64) <= MAX_IMAGE_PREVIEW_BYTES {
            verify_opened_worktree_file_identity(
                &opened.file,
                canonical_worktree_root,
                rel_path,
                &canonical_file,
                &opened.opened_meta,
            )?;
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let fingerprint = format!("sha256:{}", hasher.finalize_hex());
            let byte_size = bytes.len() as u64;
            return Ok(Some((
                mode,
                RawImageSource::InMemory {
                    bytes,
                    byte_size,
                    fingerprint,
                },
            )));
        }
        // 读取瞬间文件增长超过 10 MiB：将已读字节流式计入指纹并继续消费剩余字节，仅保留 64 KiB 头部
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let prefix = bytes[..bytes.len().min(IMAGE_HEADER_SNIFF_BYTES)].to_vec();
        let mut total_read = bytes.len() as u64;
        drop(bytes);
        let mut stream_buf = [0u8; 64 * 1024];
        while total_read < MAX_OVERSIZED_IMAGE_HASH_BYTES {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::cancelled(
                    None,
                    format!("流式读取超大工作区图片文件 '{}' 已取消", rel_path.display()),
                    None,
                    None,
                ));
            }
            match opened.file.read(&mut stream_buf) {
                Ok(0) => break,
                Ok(n) => {
                    hasher.update(&stream_buf[..n]);
                    total_read = total_read.saturating_add(n as u64);
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(AppError::io_error(format!(
                        "Failed streaming oversized image {}: {err}",
                        canonical_file.display()
                    )));
                }
            }
        }
        let fingerprint = format!("sha256:{}", hasher.finalize_hex());
        return Ok(Some((
            mode,
            RawImageSource::Oversized {
                prefix,
                byte_size: total_read.max(initial_len),
                fingerprint,
            },
        )));
    }

    // > 10 MiB：恒定 64 KiB 缓冲流式可取消计算精确指纹，并仅保留前 64 KiB 解析魔数与尺寸
    let mut prefix = Vec::with_capacity(IMAGE_HEADER_SNIFF_BYTES);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total_read = 0u64;
    while total_read < MAX_OVERSIZED_IMAGE_HASH_BYTES {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(AppError::cancelled(
                None,
                format!("流式读取超大工作区图片文件 '{}' 已取消", rel_path.display()),
                None,
                None,
            ));
        }
        match opened.file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if prefix.len() < IMAGE_HEADER_SNIFF_BYTES {
                    let take = (IMAGE_HEADER_SNIFF_BYTES - prefix.len()).min(n);
                    prefix.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(AppError::io_error(format!(
                    "Failed streaming oversized worktree image {}: {err}",
                    canonical_file.display()
                )));
            }
        }
    }
    verify_opened_worktree_file_identity(
        &opened.file,
        canonical_worktree_root,
        rel_path,
        &canonical_file,
        &opened.opened_meta,
    )?;
    let byte_size = total_read.max(initial_len);
    if total_read < byte_size {
        hasher.update(b"\0oversized-capped\0");
        hasher.update(&byte_size.to_be_bytes());
    }
    let fingerprint = format!("sha256:{}", hasher.finalize_hex());
    Ok(Some((
        mode,
        RawImageSource::Oversized {
            prefix,
            byte_size,
            fingerprint,
        },
    )))
}
