//! 克隆流式帧有序发射器与终态互斥控制。

use super::clone_registry::lock_std_mutex;
use crate::ipc::{
    sanitize_diagnostic, validate_clone_stream_frame, AppError, CloneCleanupStatus, ClonePhase,
    CloneStreamFrame, MAX_JS_SAFE_INT,
};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

/// 克隆流式帧有序发射器（保证 `seq` 严格递增、每帧通过契约校验、终态严格互斥且终态后零晚到帧）
pub(super) struct CloneFrameEmitterState {
    pub(super) next_seq: u64,
    pub(super) terminal_emitted: bool,
}

/// 对保留的临时暂存目录路径执行脱敏与控制字符清洗，确保满足 `validate_clone_stream_frame` 约束
pub(super) fn sanitize_retained_temp_path(path: Option<String>) -> Option<String> {
    path.map(|raw| {
        sanitize_diagnostic(&raw)
            .chars()
            .filter(|ch| !ch.is_control())
            .collect::<String>()
    })
    .filter(|clean| !clean.trim().is_empty())
}

pub(super) struct CloneFrameEmitter {
    pub(super) operation_id: String,
    pub(super) on_frame: Arc<dyn Fn(CloneStreamFrame) + Send + Sync + 'static>,
    pub(super) state: StdMutex<CloneFrameEmitterState>,
}

impl CloneFrameEmitter {
    pub(super) fn new<F>(operation_id: String, on_frame: F) -> Self
    where
        F: Fn(CloneStreamFrame) + Send + Sync + 'static,
    {
        Self {
            operation_id,
            on_frame: Arc::new(on_frame),
            state: StdMutex::new(CloneFrameEmitterState {
                next_seq: 1,
                terminal_emitted: false,
            }),
        }
    }

    pub(super) fn emit_progress(
        &self,
        phase: ClonePhase,
        percent: Option<u8>,
        received: Option<u64>,
        total: Option<u64>,
        message: Option<String>,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted || guard.next_seq >= MAX_JS_SAFE_INT {
            return;
        }
        let seq = guard.next_seq;
        let frame = CloneStreamFrame::Progress {
            operation_id: self.operation_id.clone(),
            seq,
            phase,
            percent,
            received,
            total,
            message: message.map(|m| sanitize_diagnostic(&m)),
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            (self.on_frame)(frame);
        }
    }

    pub(super) fn emit_completed(
        &self,
        repo_id: String,
        worktree_path: String,
        canonical_git_dir_path: String,
        state_version: u64,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let frame = CloneStreamFrame::Completed {
            operation_id: self.operation_id.clone(),
            seq,
            repo_id,
            worktree_path,
            canonical_git_dir_path,
            state_version: state_version.max(1),
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }

    pub(super) fn emit_failed(
        &self,
        error: AppError,
        cleanup_status: CloneCleanupStatus,
        retained_temp_path: Option<String>,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let mut clean_error = error.sanitize();
        if clean_error.message.trim().is_empty() {
            clean_error.message = "Clone operation failed".to_string();
        }
        let clean_retained = sanitize_retained_temp_path(retained_temp_path);
        let frame = CloneStreamFrame::Failed {
            operation_id: self.operation_id.clone(),
            seq,
            error: clean_error,
            cleanup_status,
            retained_temp_path: clean_retained,
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }

    pub(super) fn emit_cancelled(
        &self,
        cleanup_status: CloneCleanupStatus,
        retained_temp_path: Option<String>,
    ) {
        let mut guard = lock_std_mutex(&self.state);
        if guard.terminal_emitted {
            return;
        }
        let seq = guard.next_seq.min(MAX_JS_SAFE_INT);
        let clean_retained = sanitize_retained_temp_path(retained_temp_path);
        let frame = CloneStreamFrame::Cancelled {
            operation_id: self.operation_id.clone(),
            seq,
            cleanup_status,
            retained_temp_path: clean_retained,
        };
        if validate_clone_stream_frame(&frame).is_ok() {
            guard.next_seq = seq.saturating_add(1);
            guard.terminal_emitted = true;
            (self.on_frame)(frame);
        }
    }
}
