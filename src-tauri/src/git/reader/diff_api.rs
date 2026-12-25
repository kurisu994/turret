//! 文件 Diff 只读入口与请求版本校验。

use super::{make_stale_state_error, read_file_diff_with_env_internal};
use crate::env_fix::EnvFixState;
use crate::ipc::AppError;
use crate::ipc::DiffRequest;
use crate::ipc::DiffResponse;
use crate::ipc::RepoSnapshot;
use crate::repo_manager::RepoHandle;

/// 纯只读读取单文件结构化 Diff（默认使用进程级共享 `EnvFixState`）
pub async fn read_file_diff(
    handle: &RepoHandle,
    request: DiffRequest,
) -> Result<DiffResponse, AppError> {
    read_file_diff_with_env(handle, request, EnvFixState::shared()).await
}

/// 纯只读读取单文件结构化 Diff（支持 Staged / Unstaged 双基准、忽略空白、二进制摘要、三维阈值与按 Hunk/Chunk 切片）
pub async fn read_file_diff_with_env(
    handle: &RepoHandle,
    request: DiffRequest,
    env_state: &EnvFixState,
) -> Result<DiffResponse, AppError> {
    read_file_diff_with_env_internal(handle, request, env_state, None).await
}

/// 统一校验 Diff 请求携带的 `(state_version, index_version)` 是否与当前权威快照一致（Staged / Unstaged / Commit 共用）
pub(super) fn validate_diff_request_versions(
    handle: &RepoHandle,
    snapshot: &RepoSnapshot,
    cur_state: u64,
    cur_index: u64,
    request: &DiffRequest,
) -> Result<(), AppError> {
    if request.state_version != snapshot.state_version
        || request.index_version != snapshot.index_version
        || cur_state != snapshot.state_version
        || cur_index != snapshot.index_version
    {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Stale diff request for '{}': requested (state={}, index={}), current (state={}, index={})",
                request.repo_path,
                request.state_version,
                request.index_version,
                cur_state,
                cur_index,
            ),
        ));
    }
    Ok(())
}
