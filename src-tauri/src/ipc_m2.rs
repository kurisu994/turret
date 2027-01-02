//! Milestone 2（Wave 1A / 20P）前后端冻结 IPC 契约数据结构与参数校验入口
//!
//! 本模块独立承载 Milestone 2 新增契约（首波覆盖仓库级本地撤销栈查询、预览与执行），
//! 严格保持既有 63 条 IPC 命令与冻结的 M1.1 / M1.2 契约原封不动，并预留 Wave 3A `LineDiscard` 变体。

use serde::{Deserialize, Serialize};

use crate::ipc::{AppError, RepoSnapshot};
use crate::ipc_m11::{MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION};

mod contract;
mod validation;

pub use contract::{
    ExecuteUndoRequest, ExecuteUndoResponse, UndoActionKind, UndoEntrySummary,
    UndoExternalChangeItem, UndoExternalChangeKind, UndoPreviewRequest, UndoPreviewResponse,
    UndoPreviewScopeItem, UndoScopeItemKind, UndoStateRequest, UndoStateResponse,
    UNDO_REVALIDATION_TOKEN_PREFIX,
};
pub use validation::{
    validate_execute_undo_request, validate_undo_preview_request, validate_undo_state_request,
};

#[cfg(test)]
mod tests;
