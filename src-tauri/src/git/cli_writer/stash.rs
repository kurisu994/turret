//! M1.2（Wave 3A）Stash 串行写引擎公开门面（Save / Apply / Pop / Drop）
//!
//! 实现按单一职责拆分为：
//! - `stash_reflog.rs`：reflog 枚举、唯一 OID 身份匹配、写后保留态实测与标准 Git 原语防误删删除；
//! - `stash_apply_guard.rs`：Apply / Pop 写前未跟踪/忽略与嵌套仓边界守卫、写后第二父独有暂存恢复验证；
//! - `stash_save.rs`：可贮藏检查、未跟踪/被忽略覆盖保护、唯一归属判定与单条摘要读取；
//! - `stash_apply.rs`：Apply / Pop / Drop 写队列编排、结构化错误分类与 Pop Drop 诊断保留。

use crate::env_fix::CancellationToken;
use crate::ipc::{
    AppError, StashApplyRequest, StashDropRequest, StashMutationResponse, StashPopRequest,
    StashSaveRequest, StashSaveResponse,
};
use crate::repo_manager::RepoHandle;

pub use super::stash_apply::{
    stash_apply_for_session, stash_drop_for_session, stash_pop_for_session,
};
#[cfg(test)]
pub(super) use super::stash_apply::{
    stash_apply_with_hooks, stash_drop_with_before_lock_hook, stash_drop_with_hooks,
    stash_pop_with_before_drop_lock_hook, stash_pop_with_hooks, StashApplyPopTestHooks,
    StashDropTestHooks,
};
pub use super::stash_save::stash_save_for_session;
#[cfg(test)]
pub(super) use super::stash_save::{
    stash_save_with_after_push_hook, stash_save_with_hooks, StashSaveTestHooks,
};

/// 在单仓串行写队列内创建 Stash（默认使用当前活跃会话令牌）
pub async fn stash_save(
    handle: &RepoHandle,
    request: StashSaveRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashSaveResponse, AppError> {
    let session_token = handle.session_token();
    stash_save_for_session(handle, &session_token, request, cancel).await
}

/// 在单仓串行写队列内应用指定 OID 对应的 Stash（成功后保留原条目）
pub async fn stash_apply(
    handle: &RepoHandle,
    request: StashApplyRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashMutationResponse, AppError> {
    let session_token = handle.session_token();
    stash_apply_for_session(handle, &session_token, request, cancel).await
}

/// 在单仓串行写队列内弹出指定 OID 对应的 Stash（仅干净无冲突成功后原子删除该精确条目）
pub async fn stash_pop(
    handle: &RepoHandle,
    request: StashPopRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashMutationResponse, AppError> {
    let session_token = handle.session_token();
    stash_pop_for_session(handle, &session_token, request, cancel).await
}

/// 在单仓串行写队列内按稳定 `expectedStashOid` 跨进程原子精确删除对应 Stash 条目
pub async fn stash_drop(
    handle: &RepoHandle,
    request: StashDropRequest,
    cancel: Option<&CancellationToken>,
) -> Result<StashMutationResponse, AppError> {
    let session_token = handle.session_token();
    stash_drop_for_session(handle, &session_token, request, cancel).await
}
