//! 图片预览句柄、租约与进程级缓存存储。

use super::{
    lock_std_mutex, CachedFileDiff, CachedFileDiffPayload, MAX_IMAGE_PREVIEW_BYTES,
    MAX_IMAGE_PREVIEW_CACHE_BYTES, MAX_IMAGE_PREVIEW_ENTRIES, MAX_IMAGE_PREVIEW_LEASES,
    NEXT_CACHE_ACCESS_SEQ,
};
use crate::ipc::DiffBasis;
use crate::ipc::DiffResponse;
use crate::ipc::RepoSnapshot;
use crate::repo_manager::RepoHandle;
use crate::repo_manager::RepoSessionToken;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;
use tokio::sync::watch;

/// 共享不可变图片预览数据块（多个独立租约句柄通过 `Arc` 零拷贝共享字节，互不影响释放生命周期）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ImagePreviewBlob {
    pub(super) repo_id: String,
    pub(super) basis: DiffBasis,
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) fingerprint: String,
    pub(super) format: String,
    pub(super) mime_type: String,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) byte_size: u64,
    pub(super) bytes: Vec<u8>,
}

/// 通过安全 `preview_handle` 解析得到的有界图片预览数据载荷
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePreviewPayload {
    pub repo_id: String,
    pub state_version: u64,
    pub index_version: u64,
    pub fingerprint: String,
    pub format: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub byte_size: u64,
    pub bytes: Vec<u8>,
}

impl ImagePreviewPayload {
    pub(super) fn from_blob(blob: &ImagePreviewBlob) -> Self {
        Self {
            repo_id: blob.repo_id.clone(),
            state_version: blob.state_version,
            index_version: blob.index_version,
            fingerprint: blob.fingerprint.clone(),
            format: blob.format.clone(),
            mime_type: blob.mime_type.clone(),
            width: blob.width,
            height: blob.height,
            byte_size: blob.byte_size,
            bytes: blob.bytes.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct ImagePreviewBlobKey {
    repo_id: String,
    session_generation: u64,
    basis: DiffBasis,
    state_version: u64,
    index_version: u64,
    fingerprint: String,
}

pub(super) struct ImagePreviewBlobSlot {
    blob: Arc<ImagePreviewBlob>,
    ref_count: usize,
    pub(super) last_access_seq: u64,
}

pub(super) struct ImagePreviewLease {
    pub(super) blob_key: ImagePreviewBlobKey,
    pub(super) repo_id: String,
    pub(super) session_generation: u64,
    pub(super) session_token: Arc<RepoSessionToken>,
    pub(super) basis: DiffBasis,
    pub(super) side: String,
    pub(super) state_version: u64,
    pub(super) index_version: u64,
    pub(super) blob: Arc<ImagePreviewBlob>,
    pub(super) live_snapshot_rx: watch::Receiver<RepoSnapshot>,
    pub(super) access_seq: u64,
}

/// 进程级有界图片预览租约与共享数据缓存表（P1-07 / P1-08）：
/// - `blobs` 按去重内容共享图片字节并严守 32 MiB / 64 对象上限；
/// - `leases` 为每次消费签发独立句柄，单个消费方释放仅递减引用计数，绝不影响其他消费方；
/// - 每条租约绑定仓库实时 `watch::Receiver<RepoSnapshot>`，版本升级或关仓后旧句柄立即失效。
#[derive(Default)]
pub(super) struct ImagePreviewStore {
    pub(super) blobs: HashMap<ImagePreviewBlobKey, ImagePreviewBlobSlot>,
    pub(super) leases: HashMap<String, ImagePreviewLease>,
    total_bytes: usize,
}

impl ImagePreviewStore {
    fn decrement_blob_ref(&mut self, key: &ImagePreviewBlobKey) {
        let remove_blob = if let Some(slot) = self.blobs.get_mut(key) {
            slot.ref_count = slot.ref_count.saturating_sub(1);
            slot.ref_count == 0
        } else {
            false
        };
        if remove_blob {
            if let Some(removed) = self.blobs.remove(key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.blob.bytes.len());
            }
        }
    }

    pub(super) fn remove_lease(&mut self, handle: &str) -> bool {
        if let Some(lease) = self.leases.remove(handle) {
            self.decrement_blob_ref(&lease.blob_key);
            true
        } else {
            false
        }
    }

    pub(super) fn remove_repo_leases_matching<F>(
        &mut self,
        repo_id: &str,
        mut should_remove: F,
    ) -> usize
    where
        F: FnMut(&ImagePreviewLease) -> bool,
    {
        let victim_handles: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.repo_id == repo_id && should_remove(lease))
            .map(|(k, _)| k.clone())
            .collect();
        let count = victim_handles.len();
        for handle in victim_handles {
            let _ = self.remove_lease(&handle);
        }
        count
    }

    fn evict_oldest_blob(&mut self) -> bool {
        let Some(oldest_blob_key) = self
            .blobs
            .iter()
            .min_by_key(|(_, slot)| slot.last_access_seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        let attached_leases: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.blob_key == oldest_blob_key)
            .map(|(k, _)| k.clone())
            .collect();
        for handle in attached_leases {
            let _ = self.leases.remove(&handle);
        }
        if let Some(removed) = self.blobs.remove(&oldest_blob_key) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.blob.bytes.len());
            true
        } else {
            false
        }
    }

    fn evict_oldest_lease(&mut self) -> bool {
        let Some(oldest_handle) = self
            .leases
            .iter()
            .min_by_key(|(_, lease)| lease.access_seq)
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        self.remove_lease(&oldest_handle)
    }
}

pub(super) static NEXT_IMAGE_PREVIEW_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) static IMAGE_PREVIEW_STORE: OnceLock<StdMutex<ImagePreviewStore>> = OnceLock::new();

pub(super) fn sanitize_preview_handle_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "repo".to_string()
    } else {
        cleaned
    }
}

pub(super) fn image_preview_store() -> &'static StdMutex<ImagePreviewStore> {
    IMAGE_PREVIEW_STORE.get_or_init(|| StdMutex::new(ImagePreviewStore::default()))
}

/// 为已通过全部来源、版本与活跃会话复核的单侧图片签发独立租约句柄（共享底层 `Arc<ImagePreviewBlob>` 并严格绑定实时打开会话代次）
pub(super) fn issue_image_preview_lease(
    handle: &RepoHandle,
    session_token: Arc<RepoSessionToken>,
    side_label: &str,
    blob: Arc<ImagePreviewBlob>,
    live_snapshot_rx: watch::Receiver<RepoSnapshot>,
) -> Option<String> {
    // P1-07：签发前必须验证会话仍处于活跃未关闭且未被新代次取代状态
    if !session_token.is_active()
        || !handle.is_session_token_current(&session_token)
        || session_token.repo_id() != blob.repo_id
    {
        return None;
    }

    let payload_len = blob.bytes.len();
    let exceeds_single = (payload_len as u64) > MAX_IMAGE_PREVIEW_BYTES;
    let exceeds_cache = payload_len > MAX_IMAGE_PREVIEW_CACHE_BYTES;
    if exceeds_single || exceeds_cache {
        return None;
    }

    let session_generation = session_token.session_generation();
    let blob_key = ImagePreviewBlobKey {
        repo_id: blob.repo_id.clone(),
        session_generation,
        basis: blob.basis,
        state_version: blob.state_version,
        index_version: blob.index_version,
        fingerprint: blob.fingerprint.clone(),
    };

    let store_lock = image_preview_store();
    let mut store = lock_std_mutex(store_lock);

    // 持锁期间二次复核会话未关闭、未被新代次取代且实时版本仍匹配，杜绝与 close_repo 竞态
    if !session_token.is_active() || !handle.is_session_token_current(&session_token) {
        return None;
    }
    let live_ver_matches = {
        let snap = live_snapshot_rx.borrow();
        snap.state_version == blob.state_version && snap.index_version == blob.index_version
    };
    if !live_ver_matches {
        return None;
    }

    // 清理同仓库已失效会话或同一会话旧状态/旧 Index 版本的租约，确保历史版本及时失效释放
    let target_state = blob.state_version;
    let target_index = blob.index_version;
    let _ = store.remove_repo_leases_matching(&blob.repo_id, |lease| {
        !lease.session_token.is_active()
            || (lease.session_generation == session_generation
                && (lease.state_version < target_state || lease.index_version < target_index))
    });

    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);

    if let Some(existing_slot) = store.blobs.get_mut(&blob_key) {
        existing_slot.ref_count = existing_slot.ref_count.saturating_add(1);
        existing_slot.last_access_seq = access_seq;
    } else {
        while store.blobs.len() >= MAX_IMAGE_PREVIEW_ENTRIES
            || store.total_bytes.saturating_add(payload_len) > MAX_IMAGE_PREVIEW_CACHE_BYTES
        {
            if !store.evict_oldest_blob() {
                break;
            }
        }
        store.total_bytes = store.total_bytes.saturating_add(payload_len);
        store.blobs.insert(
            blob_key.clone(),
            ImagePreviewBlobSlot {
                blob: Arc::clone(&blob),
                ref_count: 1,
                last_access_seq: access_seq,
            },
        );
    }

    while store.leases.len() >= MAX_IMAGE_PREVIEW_LEASES {
        if !store.evict_oldest_lease() {
            break;
        }
    }

    let handle_seq = NEXT_IMAGE_PREVIEW_SEQ.fetch_add(1, Ordering::SeqCst);
    let preview_handle = format!(
        "preview://{}/v{}-{}/{}/{}",
        sanitize_preview_handle_segment(&blob.repo_id),
        blob.state_version,
        blob.index_version,
        side_label,
        handle_seq,
    );

    store.leases.insert(
        preview_handle.clone(),
        ImagePreviewLease {
            blob_key,
            repo_id: blob.repo_id.clone(),
            session_generation,
            session_token,
            basis: blob.basis,
            side: side_label.to_string(),
            state_version: blob.state_version,
            index_version: blob.index_version,
            blob,
            live_snapshot_rx,
            access_seq,
        },
    );
    Some(preview_handle)
}

/// 在读前/读后来源、版本与活跃会话复核全部通过后，为图片 Diff 响应签发本次消费专属的独立预览租约句柄（P1-07 / P1-08）
pub(super) fn attach_fresh_image_preview_leases(
    cached: &CachedFileDiff,
    handle: &RepoHandle,
    session_token: &Arc<RepoSessionToken>,
    snapshot: &RepoSnapshot,
    response: &mut DiffResponse,
) {
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return;
    }
    let CachedFileDiffPayload::Image {
        old_side, new_side, ..
    } = &cached.payload
    else {
        return;
    };
    let Some(img_meta) = response.image_diff.as_mut() else {
        return;
    };

    if let (Some(cached_old), Some(resp_old)) = (old_side.as_ref(), img_meta.old_side.as_mut()) {
        if let Some(blob) = cached_old.preview_blob.as_ref() {
            let rx = handle.subscribe();
            let live_ver = rx.borrow();
            let version_ok = live_ver.state_version == snapshot.state_version
                && live_ver.index_version == snapshot.index_version;
            drop(live_ver);
            if version_ok
                && session_token.is_active()
                && handle.is_session_token_current(session_token)
            {
                resp_old.preview_handle = issue_image_preview_lease(
                    handle,
                    Arc::clone(session_token),
                    "old",
                    Arc::clone(blob),
                    rx,
                );
            }
        }
    }

    if let (Some(cached_new), Some(resp_new)) = (new_side.as_ref(), img_meta.new_side.as_mut()) {
        if let Some(blob) = cached_new.preview_blob.as_ref() {
            let rx = handle.subscribe();
            let live_ver = rx.borrow();
            let version_ok = live_ver.state_version == snapshot.state_version
                && live_ver.index_version == snapshot.index_version;
            drop(live_ver);
            if version_ok
                && session_token.is_active()
                && handle.is_session_token_current(session_token)
            {
                resp_new.preview_handle = issue_image_preview_lease(
                    handle,
                    Arc::clone(session_token),
                    "new",
                    Arc::clone(blob),
                    rx,
                );
            }
        }
    }
}

/// 锁外核验指定图片预览租约绑定会话是否与全局共享管理器中同代次句柄保持一致（不嵌套持有预览锁）
pub(super) fn inspect_shared_session_for_lease(
    bound_repo_id: &str,
    bound_gen: u64,
    bound_token: &RepoSessionToken,
) -> (bool, Option<(u64, u64)>) {
    match crate::repo_manager::RepoManager::shared().get_handle(bound_repo_id) {
        Ok(shared_handle) if shared_handle.session_generation() == bound_gen => {
            let still_current = shared_handle.is_session_active()
                && shared_handle.is_session_token_current(bound_token);
            (still_current, Some(shared_handle.current_versions()))
        }
        _ => (bound_token.is_active(), None),
    }
}
