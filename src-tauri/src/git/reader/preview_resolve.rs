//! 图片预览句柄解析、释放与版本失效。

use super::{
    evict_history_cursor_anchors_for_repo, inspect_shared_session_for_lease, lock_std_mutex,
    ImagePreviewPayload, IMAGE_PREVIEW_STORE, MAX_IMAGE_PREVIEW_BYTES, NEXT_CACHE_ACCESS_SEQ,
};
use crate::ipc::AppError;
use crate::ipc::DiffBasis;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 按仓库实时打开会话代次、关闭标记、当前版本与预期版本校验并解析已签发的 `preview_handle`
/// （畸形句柄返回 `InvalidInput`，已过期/仓库已关闭或会话代次失配/仓库已升版/已释放/版本错配返回 `StaleState` 并撤销旧条目）
pub fn resolve_image_preview_handle(
    preview_handle: &str,
    expected_repo_id: &str,
    expected_state_version: u64,
    expected_index_version: u64,
) -> Result<ImagePreviewPayload, AppError> {
    if preview_handle.trim().is_empty()
        || !preview_handle.starts_with("preview://")
        || preview_handle.contains("..")
        || preview_handle.contains('\0')
    {
        return Err(AppError::invalid_input(
            "Malformed or unsupported image preview handle",
        ));
    }
    if expected_repo_id.trim().is_empty() {
        return Err(AppError::invalid_input(
            "Expected repository id cannot be empty when resolving preview handle",
        ));
    }

    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return Err(AppError::stale_state(
            "Image preview handle is unavailable or has expired",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        ));
    };

    // 先以短锁取出租约绑定的会话令牌，释放锁后再检查共享管理器，严防任何锁嵌套
    let bound_meta = {
        let store = lock_std_mutex(store_lock);
        store.leases.get(preview_handle).map(|lease| {
            (
                lease.repo_id.clone(),
                lease.session_generation,
                Arc::clone(&lease.session_token),
            )
        })
    };
    let (shared_session_ok, shared_live_versions) = match bound_meta.as_ref() {
        Some((bound_id, bound_gen, bound_token)) => {
            inspect_shared_session_for_lease(bound_id, *bound_gen, bound_token)
        }
        None => (false, None),
    };

    let mut store = lock_std_mutex(store_lock);
    let Some((
        lease_repo_id,
        lease_session_gen,
        lease_state,
        lease_index,
        blob_key,
        live_state,
        live_index,
        session_alive,
    )) = store.leases.get(preview_handle).map(|lease| {
        let snap = lease.live_snapshot_rx.borrow();
        let ls = snap.state_version;
        let li = snap.index_version;
        drop(snap);
        let token_active = lease.session_token.is_active();
        let watch_alive = lease.live_snapshot_rx.has_changed().is_ok();
        let same_gen = bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
            id == &lease.repo_id && *session_gen == lease.session_generation
        });
        let alive = token_active && watch_alive && (!same_gen || shared_session_ok);
        (
            lease.repo_id.clone(),
            lease.session_generation,
            lease.state_version,
            lease.index_version,
            lease.blob_key.clone(),
            ls,
            li,
            alive,
        )
    })
    else {
        return Err(AppError::stale_state(
            "Image preview handle has expired or been released",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        ));
    };

    // P1-07：严格核对打开会话代次与关闭标记，绝不在关闭或会话失配时退回旧 watch 版本
    if !session_alive {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active() || l.session_generation == lease_session_gen
        });
        return Err(AppError::stale_state(
            format!(
                "Repository session '{lease_repo_id}' (generation={lease_session_gen}) has been closed or superseded; preview handle revoked"
            ),
            None,
            Some(live_state),
            Some(live_index),
        ));
    }

    let (authoritative_state, authoritative_index) = match shared_live_versions {
        Some((ss, si))
            if bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
                id == &lease_repo_id && *session_gen == lease_session_gen
            }) =>
        {
            (live_state.max(ss), live_index.max(si))
        }
        _ => (live_state, live_index),
    };

    if authoritative_state != lease_state || authoritative_index != lease_index {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active()
                || (l.session_generation == lease_session_gen
                    && (l.state_version != authoritative_state
                        || l.index_version != authoritative_index))
        });
        return Err(AppError::stale_state(
            format!(
                "Image preview handle invalidated by newer repository version: handle bound to (state={lease_state}, index={lease_index}), current repository is (state={authoritative_state}, index={authoritative_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        ));
    }

    if lease_repo_id != expected_repo_id
        || lease_state != expected_state_version
        || lease_index != expected_index_version
    {
        return Err(AppError::stale_state(
            format!(
                "Image preview handle version mismatch: expected ({expected_repo_id}, state={expected_state_version}, index={expected_index_version}), handle bound to ({lease_repo_id}, state={lease_state}, index={lease_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        ));
    }

    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(slot) = store.blobs.get_mut(&blob_key) {
        slot.last_access_seq = access_seq;
    }
    let lease = store
        .leases
        .get_mut(preview_handle)
        .expect("lease presence verified above");
    lease.access_seq = access_seq;
    Ok(ImagePreviewPayload::from_blob(&lease.blob))
}

/// 按仓库实时打开会话代次、关闭标记、当前版本、Diff 基准、侧别与指纹严格校验并解析已签发的 `preview_handle`（供 `turret-preview` 协议与验收测试共用）：
/// - 畸形参数返回 `InvalidInput`（`details.reason = "invalid_preview_params"`）；
/// - 句柄缺失、已释放、仓库已关闭/会话代次失效或仓库已升版返回 `StaleState`（`details.reason = "preview_not_found_or_expired"`）；
/// - 请求版本与句柄版本不匹配返回 `StaleState`（`details.reason = "preview_version_mismatch"`）；
/// - 跨仓、跨基准、跨侧或指纹错配返回 `InvalidInput`（`details.reason = "preview_forbidden_mismatch"`）；
/// - 单图字节超过上限返回 `InvalidInput`（`details.reason = "preview_size_exceeded"`）。
pub fn resolve_image_preview_handle_strict(
    preview_handle: &str,
    expected_repo_id: &str,
    expected_basis: DiffBasis,
    expected_state_version: u64,
    expected_index_version: u64,
    expected_side: &str,
    expected_fingerprint: &str,
) -> Result<ImagePreviewPayload, AppError> {
    if preview_handle.trim().is_empty()
        || !preview_handle.starts_with("preview://")
        || preview_handle.contains("..")
        || preview_handle.contains('\0')
    {
        return Err(AppError::invalid_input("图片预览句柄格式非法或不受支持")
            .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })));
    }
    if expected_repo_id.trim().is_empty() {
        return Err(
            AppError::invalid_input("解析图片预览句柄时 repoId 不能为空")
                .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })),
        );
    }
    if !matches!(expected_side, "old" | "new") {
        return Err(AppError::invalid_input(format!(
            "解析图片预览句柄时侧别非法（仅支持 old/new）: {expected_side}"
        ))
        .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })));
    }
    if expected_fingerprint.trim().is_empty() {
        return Err(
            AppError::invalid_input("解析图片预览句柄时 fingerprint 不能为空")
                .with_sanitized_details(serde_json::json!({ "reason": "invalid_preview_params" })),
        );
    }

    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return Err(AppError::stale_state(
            "图片预览句柄不存在或已过期",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    };

    // 先以短锁查询句柄归属的 (repo_id, session_generation, session_token)，随即释放锁并在锁外核验共享管理器，严防任何锁嵌套
    let bound_meta = {
        let store = lock_std_mutex(store_lock);
        store.leases.get(preview_handle).map(|lease| {
            (
                lease.repo_id.clone(),
                lease.session_generation,
                Arc::clone(&lease.session_token),
            )
        })
    };
    let (shared_session_ok, shared_live_versions) = match bound_meta.as_ref() {
        Some((bound_id, bound_gen, bound_token)) => {
            inspect_shared_session_for_lease(bound_id, *bound_gen, bound_token)
        }
        None => (false, None),
    };

    let mut store = lock_std_mutex(store_lock);
    let Some((
        lease_repo_id,
        lease_session_gen,
        lease_basis,
        lease_side,
        lease_fingerprint,
        lease_state,
        lease_index,
        lease_byte_len,
        blob_key,
        live_state,
        live_index,
        session_alive,
    )) = store.leases.get(preview_handle).map(|lease| {
        let snap = lease.live_snapshot_rx.borrow();
        let ls = snap.state_version;
        let li = snap.index_version;
        drop(snap);
        let token_active = lease.session_token.is_active();
        let watch_alive = lease.live_snapshot_rx.has_changed().is_ok();
        let same_gen = bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
            id == &lease.repo_id && *session_gen == lease.session_generation
        });
        let alive = token_active && watch_alive && (!same_gen || shared_session_ok);
        (
            lease.repo_id.clone(),
            lease.session_generation,
            lease.basis,
            lease.side.clone(),
            lease.blob.fingerprint.clone(),
            lease.state_version,
            lease.index_version,
            lease.blob.bytes.len(),
            lease.blob_key.clone(),
            ls,
            li,
            alive,
        )
    })
    else {
        return Err(AppError::stale_state(
            "图片预览句柄已过期或已被释放",
            None,
            Some(expected_state_version),
            Some(expected_index_version),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    };

    if !session_alive {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active() || l.session_generation == lease_session_gen
        });
        return Err(AppError::stale_state(
            format!(
                "仓库会话 '{lease_repo_id}'（generation={lease_session_gen}）已关闭或被取代，图片预览句柄已吊销"
            ),
            None,
            Some(live_state),
            Some(live_index),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    }

    let (authoritative_state, authoritative_index) = match shared_live_versions {
        Some((ss, si))
            if bound_meta.as_ref().is_some_and(|(id, session_gen, _)| {
                id == &lease_repo_id && *session_gen == lease_session_gen
            }) =>
        {
            (live_state.max(ss), live_index.max(si))
        }
        _ => (live_state, live_index),
    };

    if authoritative_state != lease_state || authoritative_index != lease_index {
        let _ = store.remove_repo_leases_matching(&lease_repo_id, |l| {
            !l.session_token.is_active()
                || (l.session_generation == lease_session_gen
                    && (l.state_version != authoritative_state
                        || l.index_version != authoritative_index))
        });
        return Err(AppError::stale_state(
            format!(
                "仓库版本已推进，图片预览句柄失效：句柄版本=({lease_state}, {lease_index})，当前权威版本=({authoritative_state}, {authoritative_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_not_found_or_expired" })));
    }

    if lease_repo_id != expected_repo_id
        || lease_basis != expected_basis
        || lease_side != expected_side
        || lease_fingerprint != expected_fingerprint
    {
        return Err(AppError::invalid_input(
            "图片预览句柄身份校验失败：请求与句柄绑定的仓库、基准、侧别或指纹不一致",
        )
        .with_sanitized_details(serde_json::json!({
            "reason": "preview_forbidden_mismatch",
            "expectedRepoId": expected_repo_id,
            "expectedSide": expected_side,
        })));
    }

    if lease_state != expected_state_version || lease_index != expected_index_version {
        return Err(AppError::stale_state(
            format!(
                "图片预览句柄版本不匹配：请求版本=({expected_state_version}, {expected_index_version})，句柄版本=({lease_state}, {lease_index})"
            ),
            None,
            Some(authoritative_state),
            Some(authoritative_index),
        )
        .with_sanitized_details(serde_json::json!({ "reason": "preview_version_mismatch" })));
    }

    if (lease_byte_len as u64) > MAX_IMAGE_PREVIEW_BYTES {
        return Err(AppError::invalid_input(format!(
            "图片预览字节体积（{lease_byte_len}）超出安全上限（{MAX_IMAGE_PREVIEW_BYTES}）"
        ))
        .with_sanitized_details(serde_json::json!({ "reason": "preview_size_exceeded" })));
    }

    let access_seq = NEXT_CACHE_ACCESS_SEQ.fetch_add(1, Ordering::Relaxed);
    if let Some(slot) = store.blobs.get_mut(&blob_key) {
        slot.last_access_seq = access_seq;
    }
    let lease = store
        .leases
        .get_mut(preview_handle)
        .expect("lease presence verified above");
    lease.access_seq = access_seq;
    Ok(ImagePreviewPayload::from_blob(&lease.blob))
}

/// 显式释放单个安全图片预览租约句柄（幂等；仅撤销该消费方租约，不影响共享同图数据的其他租约）
pub fn release_image_preview_handle(preview_handle: &str) -> bool {
    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return false;
    };
    let mut store = lock_std_mutex(store_lock);
    store.remove_lease(preview_handle)
}

/// 释放指定仓库下所有已缓存的图片预览租约句柄（用于切仓/关仓清理），同时清理该仓库关联的历史游标提交图锚点，返回释放预览条目数
pub fn release_image_previews_for_repo(repo_id: &str) -> usize {
    evict_history_cursor_anchors_for_repo(repo_id);
    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return 0;
    };
    let mut store = lock_std_mutex(store_lock);
    store.remove_repo_leases_matching(repo_id, |_| true)
}

/// 当仓库版本推进时主动撤销该仓库低于当前版本的旧预览租约（P1-07），返回撤销数量
pub fn invalidate_image_previews_for_version(
    repo_id: &str,
    current_state_version: u64,
    current_index_version: u64,
) -> usize {
    let Some(store_lock) = IMAGE_PREVIEW_STORE.get() else {
        return 0;
    };
    let mut store = lock_std_mutex(store_lock);
    store.remove_repo_leases_matching(repo_id, |lease| {
        lease.state_version != current_state_version || lease.index_version != current_index_version
    })
}
