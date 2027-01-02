use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use serde::Deserialize;

use crate::ai;
use crate::git;
use crate::ipc;
use crate::ipc::{
    AiCommitMode, AiGenerateCommitRequest, AppBootstrapResponse, AppError, CommitRequest,
    DiffRequest, DiffResponse, HeadKind, IpcStreamFrame, LayoutSnapshot, PingRequest, PingResponse,
    RepoSnapshot, StagePathsRequest, UnstagePathsRequest, WindowKind,
};
use crate::lock_mutex;

pub(super) mod ai_config;
mod ai_generation;
pub(super) mod ai_secret;
pub(super) mod ai_sessions;
mod branches;
mod clone;
mod editor;
mod editor_path;
mod folder_dialog;
mod history;
mod m12;
mod m12_remotes_tags;
mod m2_undo;
mod network;
pub(super) mod operations;
mod repo;
pub(super) mod runtime_state;
mod window;

pub(super) use ai_config::{
    attach_confirmed_config_version_to_error, build_ai_config_watermark_response,
    build_stale_ai_config_error, get_ai_config_watermarks, get_configured_ai_runtime_config,
    parse_optional_expected_base_config_version, shared_active_operation_registry,
    shared_ai_runtime_config_lock, shared_ai_session_coordinator, shared_ai_session_registry,
};
pub(crate) use ai_generation::ActiveOperationGuard;
pub use ai_generation::{
    ai_generate_commit_message_impl, ai_generate_commit_message_production_with_keychain,
    ai_generate_commit_message_production_with_keychain_and_window,
    ai_generate_commit_message_with_fallible_sink, ai_generate_commit_message_with_sink,
};
pub use branches::{
    repo_branch_create_in_state, repo_branch_delete_in_state, repo_branch_rename_in_state,
    repo_checkout_ref_in_state, repo_get_identity_in_state, repo_merge_branch_in_state,
    repo_rebase_branch_in_state, repo_set_identity_in_state,
};
#[cfg(test)]
pub(crate) use clone::dispatch_clone_disconnect_cancel_with_ack;
pub use clone::{
    repo_clone_for_window_in_state, repo_clone_in_state, repo_clone_with_sink,
    repo_clone_with_sink_for_window_in_state, repo_clone_with_sink_in_state,
    repo_clone_with_test_hooks_for_window_in_state, repo_clone_with_test_hooks_in_state,
};
pub use editor::{
    launch_editor_with_spec, repo_open_in_editor_in_state, repo_open_in_editor_with_launcher,
    resolve_safe_editor_target_path, validate_open_in_editor_request_path, EditorLaunchOutcome,
    EDITOR_LAUNCH_TIMEOUT,
};
pub use history::{
    repo_get_amend_baseline_in_state, repo_get_commit_detail_in_state, repo_init_in_state,
    repo_list_history_in_state, repo_list_refs_in_state,
};
pub use m12::{
    repo_append_gitignore_in_state, repo_apply_hunk_in_state, repo_discard_files_in_state,
    repo_force_push_with_lease_in_state, repo_force_push_with_lease_with_sink,
    repo_force_push_with_lease_with_sink_in_state, repo_get_stash_detail_in_state,
    repo_list_stashes_in_state, repo_prepare_discard_files_in_state, repo_reset_commit_in_state,
    repo_revert_abort_in_state, repo_revert_commit_in_state, repo_revert_continue_in_state,
    repo_stash_apply_in_state, repo_stash_drop_in_state, repo_stash_pop_in_state,
    repo_stash_save_in_state,
};
#[cfg(test)]
pub(crate) use m12_remotes_tags::repo_prepare_tag_delete_remote_in_state_with_hooks;
pub use m12_remotes_tags::{
    repo_list_remotes_in_state, repo_list_tags_in_state,
    repo_prepare_tag_delete_remote_in_state, repo_remote_add_in_state,
    repo_remote_delete_in_state, repo_remote_prune_in_state, repo_remote_prune_with_sink,
    repo_remote_prune_with_sink_in_state, repo_remote_rename_in_state,
    repo_remote_set_url_in_state, repo_tag_create_in_state, repo_tag_delete_local_in_state,
    repo_tag_delete_remote_in_state, repo_tag_delete_remote_with_sink,
    repo_tag_delete_remote_with_sink_in_state, repo_tag_push_in_state, repo_tag_push_with_sink,
    repo_tag_push_with_sink_in_state,
};
pub use m2_undo::{
    repo_execute_undo_in_state, repo_get_undo_state_in_state, repo_preview_undo_in_state,
};
pub use network::{
    repo_fetch_in_state, repo_fetch_with_sink, repo_fetch_with_sink_in_state, repo_pull_in_state,
    repo_pull_with_sink, repo_pull_with_sink_in_state, repo_push_in_state, repo_push_with_sink,
    repo_push_with_sink_in_state,
};
pub(crate) use repo::notify_watcher_after_sync;
pub use repo::{
    repo_close_in_state, repo_commit_in_state, repo_commit_with_hook_sink,
    repo_commit_with_hook_sink_in_state, repo_get_diff_in_state, repo_get_snapshot_in_state,
    repo_open, repo_open_in_state, repo_stage_paths_in_state, repo_unstage_paths_in_state,
};
pub(super) use runtime_state::{
    insert_bounded_id, ActiveAiSession, ActiveOperationEntry, ActiveOperationRegistryState,
    AiCancelStatus, AiConfigSyncPayload, AiRuntimeConfig, AiRuntimeConfigState, AiSecretSetPayload,
    AiSessionCoordinatorState, FinishedOperationKey, OperationCancelStatus,
    PreCancelledOperationKey, FIXED_AI_KEYCHAIN_ACCOUNT,
};
pub use window::{
    action_dispatch, action_dispatch_in_state, bookmarks_list_in_state, bookmarks_mutate_in_state,
    window_focus_or_open_repo, window_focus_or_open_repo_in_state,
};

/// 发起 AI 流式生成 Commit Message 请求（实时通过 Tauri Channel `onEvent` 推送有序 `IpcStreamFrame`，P1-06 注入真实 `WebviewWindow` 标签支持关窗取消，断连立即中止底层流）
#[tauri::command]
pub async fn ai_generate_commit_message(
    window: tauri::WebviewWindow,
    request: AiGenerateCommitRequest,
    on_event: tauri::ipc::Channel<IpcStreamFrame>,
) -> Result<(), AppError> {
    let label = window.label().trim();
    let window_label = (!label.is_empty()).then(|| label.to_string());
    ai_generate_commit_message_production_with_keychain_and_window(
        request,
        ai::keychain::KeychainManager::shared(),
        window_label,
        move |frame| on_event.send(frame).map_err(|err| err.to_string()),
    )
    .await
    .map(|_| ())
}

/// 取消进行中的 AI Commit Message 生成请求（10E P0-06：未命中活跃会话/注册表或底层取消失败时返回明确错误，绝不静默成功）
#[tauri::command]
pub fn ai_cancel_generation(request_id: String) -> Result<(), AppError> {
    crate::cancel_active_ai_generation_confirmed(&request_id)
}

/// IPC 基础连通性探测命令
#[tauri::command]
pub fn ping(request: PingRequest) -> Result<PingResponse, AppError> {
    crate::ipc::ping(request)
}

/// 应用冷启动基础环境与默认配置引导命令（隔离模式下复用已冻结 `<root>/app-data` 且 fail-closed，未设置隔离变量时 100% 保持原逻辑）
#[tauri::command]
pub async fn app_bootstrap(app: tauri::AppHandle) -> Result<AppBootstrapResponse, AppError> {
    if let Some(iso) = crate::get_initialized_isolated_runtime()? {
        return crate::ipc::app_bootstrap_with_data_dir(Ok(iso.app_data_dir.clone())).await;
    }
    crate::ipc::app_bootstrap(app).await
}

/// 关闭指定已打开仓库：取消在途 AI 与写操作、原子摘除并等待具体代次 `RepoWatcher` 停机，再清理图片预览并注销句柄
#[tauri::command]
pub async fn repo_close(repo_id: String) -> Result<bool, AppError> {
    repo_close_in_state(&crate::AppState::shared(), repo_id).await
}

/// 获取指定仓库的最新只读状态快照（实时只读刷新以感知外部变更）
#[tauri::command]
pub async fn repo_get_snapshot(repo_id: String) -> Result<RepoSnapshot, AppError> {
    repo_get_snapshot_in_state(&crate::AppState::shared(), repo_id).await
}

/// 暂存指定相对路径列表并返回最新仓库快照（注册真实 `CancellationToken` 支持按 `operation_id` 取消）
#[tauri::command]
pub async fn repo_stage_paths(request: StagePathsRequest) -> Result<RepoSnapshot, AppError> {
    repo_stage_paths_in_state(&crate::AppState::shared(), request).await
}

/// 取消暂存指定相对路径列表并返回最新仓库快照（注册真实 `CancellationToken` 支持按 `operation_id` 取消）
#[tauri::command]
pub async fn repo_unstage_paths(request: UnstagePathsRequest) -> Result<RepoSnapshot, AppError> {
    repo_unstage_paths_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内执行 Git 提交操作，实时通过共享 Hook 输出桥接转发脱敏日志并支持按 `operation_id` 真实取消
#[tauri::command]
pub async fn repo_commit(request: CommitRequest) -> Result<RepoSnapshot, AppError> {
    repo_commit_with_hook_sink(request, None).await
}

/// 获取指定文件或 Hunk 的结构化 Diff（支持 Text / Image / ModeOnly / RenameOnly / Binary）
#[tauri::command]
pub async fn repo_get_diff(request: DiffRequest) -> Result<DiffResponse, AppError> {
    repo_get_diff_in_state(&crate::AppState::shared(), request).await
}

/// 持久化窗口及分栏布局快照到可信应用数据目录（直接由 `AppHandle` 解析，失败直接返回错误）
#[tauri::command]
pub fn layout_save(app: tauri::AppHandle, layout: LayoutSnapshot) -> Result<(), AppError> {
    let app_data_dir = crate::resolve_trusted_app_data_dir(&app)?;
    crate::layout_save_in_dir(&app_data_dir, layout)
}

/// 从可信应用数据目录读取窗口或仓库级持久化布局快照（目录解析或 I/O 失败直接报错；条目缺失、损坏、归属错配或越界时回退默认布局）
#[tauri::command]
pub fn layout_load(
    app: tauri::AppHandle,
    repo_id: Option<String>,
    window_kind: WindowKind,
) -> Result<LayoutSnapshot, AppError> {
    let app_data_dir = crate::resolve_trusted_app_data_dir(&app)?;
    crate::layout_load_in_dir(&app_data_dir, repo_id, window_kind)
}

/// 查询书签、分组文件夹与最近打开仓库列表（11A.1 真实异步实现，避免阻塞 Tokio 工作线程）
#[tauri::command]
pub async fn bookmarks_list() -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
    bookmarks_list_in_state(&crate::AppState::shared()).await
}

/// 变更书签、分组文件夹与排序并原子持久化（11A.1 真实异步实现，避免阻塞 Tokio 工作线程）
#[tauri::command]
pub async fn bookmarks_mutate(
    request: ipc::BookmarkMutationRequest,
) -> Result<ipc::BookmarkStoreSnapshot, ipc::AppError> {
    bookmarks_mutate_in_state(&crate::AppState::shared(), request).await
}

/// 列出指定仓库的本地分支、远端分支与标签引用树（11A.2 真实实现）
#[tauri::command]
pub async fn repo_list_refs(
    request: ipc::ListRefsRequest,
) -> Result<ipc::RefTreeSnapshot, ipc::AppError> {
    repo_list_refs_in_state(&crate::AppState::shared(), request).await
}

/// 分页列出指定仓库或引用的提交历史（11A.2 真实实现）
#[tauri::command]
pub async fn repo_list_history(
    request: ipc::CommitHistoryRequest,
) -> Result<ipc::CommitHistoryPage, ipc::AppError> {
    repo_list_history_in_state(&crate::AppState::shared(), request).await
}

/// 获取指定提交的完整元数据与变更文件详情（11A.2 真实实现）
#[tauri::command]
pub async fn repo_get_commit_detail(
    request: ipc::CommitDetailRequest,
) -> Result<ipc::CommitDetailResponse, ipc::AppError> {
    repo_get_commit_detail_in_state(&crate::AppState::shared(), request).await
}

/// 获取 Amend 提交所需的 HEAD 基线元数据（11A.2 真实实现）
#[tauri::command]
pub async fn repo_get_amend_baseline(
    request: ipc::AmendBaselineRequest,
) -> Result<ipc::AmendBaselineResponse, ipc::AppError> {
    repo_get_amend_baseline_in_state(&crate::AppState::shared(), request).await
}

/// 初始化本地新 Git 仓库并自动挂载监听与最近仓库记录（11A.3 真实实现）
#[tauri::command]
pub async fn repo_init(
    request: ipc::InitRepoRequest,
) -> Result<ipc::InitRepoResponse, ipc::AppError> {
    repo_init_in_state(&crate::AppState::shared(), request).await
}

/// 克隆远端 Git 仓库并通过 Tauri Channel 实时转发进度与终态帧（11A.3 / 11D.1 真实实现，绑定发起窗口归属）
#[tauri::command]
pub async fn repo_clone(
    window: tauri::WebviewWindow,
    request: ipc::CloneRepoRequest,
    on_event: tauri::ipc::Channel<ipc::CloneStreamFrame>,
) -> Result<ipc::CloneRepoResponse, ipc::AppError> {
    repo_clone_for_window_in_state(
        &crate::AppState::shared(),
        Some(window.label()),
        request,
        on_event,
    )
    .await
}

/// 取消进行中的克隆操作并汇报临时目录清理结果（11A.3 真实实现）
#[tauri::command]
pub async fn repo_clone_cancel(
    request: ipc::CloneCancelRequest,
) -> Result<ipc::CloneCancelResponse, ipc::AppError> {
    git::cli_writer::cancel_clone(request).await
}

/// 执行远端 Fetch 并通过 Tauri Channel 实时推送进度与前台认证等待帧（11B.4 真实实现）
#[tauri::command]
pub async fn repo_fetch(
    request: ipc::FetchRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_fetch_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 执行远端 Pull 并通过 Tauri Channel 实时推送进度与前台认证等待帧（11B.4 真实实现）
#[tauri::command]
pub async fn repo_pull(
    request: ipc::PullRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_pull_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 执行远端 Push 并通过 Tauri Channel 实时推送进度与前台认证等待帧（11B.4 真实实现）
#[tauri::command]
pub async fn repo_push(
    request: ipc::PushRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_push_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 创建本地分支并可选立即检出（11C.1 真实实现）
#[tauri::command]
pub async fn repo_branch_create(
    request: ipc::BranchCreateRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    repo_branch_create_in_state(&crate::AppState::shared(), request).await
}

/// 重命名本地分支（11C.1 真实实现）
#[tauri::command]
pub async fn repo_branch_rename(
    request: ipc::BranchRenameRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    repo_branch_rename_in_state(&crate::AppState::shared(), request).await
}

/// 删除本地分支（11C.1 真实实现）
#[tauri::command]
pub async fn repo_branch_delete(
    request: ipc::BranchDeleteRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    repo_branch_delete_in_state(&crate::AppState::shared(), request).await
}

/// 检出目标引用（11C.1 真实实现）
#[tauri::command]
pub async fn repo_checkout_ref(
    request: ipc::CheckoutRefRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    repo_checkout_ref_in_state(&crate::AppState::shared(), request).await
}

/// 合并指定源分支到当前分支（11C.1 真实实现）
#[tauri::command]
pub async fn repo_merge_branch(
    request: ipc::MergeBranchRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    repo_merge_branch_in_state(&crate::AppState::shared(), request).await
}

/// 将当前分支变基至目标引用（11C.1 真实实现）
#[tauri::command]
pub async fn repo_rebase_branch(
    request: ipc::RebaseBranchRequest,
) -> Result<ipc::BranchOperationResponse, ipc::AppError> {
    repo_rebase_branch_in_state(&crate::AppState::shared(), request).await
}

/// 读取单仓身份配置快照（11D.3 真实实现）
#[tauri::command]
pub async fn repo_get_identity(
    request: ipc::RepoIdentityRequest,
) -> Result<ipc::RepoIdentitySnapshot, ipc::AppError> {
    repo_get_identity_in_state(&crate::AppState::shared(), request).await
}

/// 按白名单局部更新单仓 `--local` 身份配置（11D.3 真实实现）
#[tauri::command]
pub async fn repo_set_identity(
    request: ipc::RepoIdentityUpdateRequest,
) -> Result<ipc::RepoIdentityUpdateResponse, ipc::AppError> {
    repo_set_identity_in_state(&crate::AppState::shared(), request).await
}

/// 使用系统外部编辑器安全打开已打开仓库工作区内的普通文件（11B.2 冲突文件外部编辑器打开）
#[tauri::command]
pub async fn repo_open_in_editor(
    request: ipc::OpenInEditorRequest,
) -> Result<ipc::OpenInEditorResult, ipc::AppError> {
    repo_open_in_editor_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内对单个 Hunk 执行 Stage / Unstage / Discard 局部写入（12B.2 真实实现）
#[tauri::command]
pub async fn repo_apply_hunk(
    request: ipc::ApplyHunkRequest,
) -> Result<ipc::RepoSnapshot, ipc::AppError> {
    repo_apply_hunk_in_state(&crate::AppState::shared(), request).await
}

/// 只读按需采集文件 Discard 的必填确认锚点与已发布版本号（12A.2 / P1-R3-05 真实实现）
#[tauri::command]
pub async fn repo_prepare_discard_files(
    request: ipc::PrepareDiscardFilesRequest,
) -> Result<ipc::PrepareDiscardFilesResponse, ipc::AppError> {
    repo_prepare_discard_files_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内安全丢弃工作区文件变更（已跟踪恢复至 Index，未跟踪移入系统废纸篓，12A.2 真实实现）
#[tauri::command]
pub async fn repo_discard_files(
    request: ipc::DiscardFilesRequest,
) -> Result<ipc::DiscardFilesResponse, ipc::AppError> {
    repo_discard_files_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内向仓库根目录 `.gitignore` 安全追加忽略规则（12A.2 真实实现）
#[tauri::command]
pub async fn repo_append_gitignore(
    request: ipc::AppendGitignoreRequest,
) -> Result<ipc::AppendGitignoreResponse, ipc::AppError> {
    repo_append_gitignore_in_state(&crate::AppState::shared(), request).await
}

/// 纯只读列出当前仓库全部 Stash 条目（12A.1 真实实现）
#[tauri::command]
pub async fn repo_list_stashes(
    request: ipc::StashListRequest,
) -> Result<ipc::StashListResponse, ipc::AppError> {
    repo_list_stashes_in_state(&crate::AppState::shared(), request).await
}

/// 按稳定 `expectedStashOid` 纯只读获取指定 Stash 的元数据、变更文件列表与 Diff 预览（12A.1 真实实现）
#[tauri::command]
pub async fn repo_get_stash_detail(
    request: ipc::StashDetailRequest,
) -> Result<ipc::StashDetailResponse, ipc::AppError> {
    repo_get_stash_detail_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内创建 Stash（支持可选自定义备注、`-u` 与 `--keep-index`，12B.2 真实实现）
#[tauri::command]
pub async fn repo_stash_save(
    request: ipc::StashSaveRequest,
) -> Result<ipc::StashSaveResponse, ipc::AppError> {
    repo_stash_save_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内按稳定 `expectedStashOid` 应用 Stash 并保留原条目（12B.2 真实实现）
#[tauri::command]
pub async fn repo_stash_apply(
    request: ipc::StashApplyRequest,
) -> Result<ipc::StashMutationResponse, ipc::AppError> {
    repo_stash_apply_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内按稳定 `expectedStashOid` 弹出 Stash，仅在干净无冲突成功后删除该精确条目（12B.2 真实实现）
#[tauri::command]
pub async fn repo_stash_pop(
    request: ipc::StashPopRequest,
) -> Result<ipc::StashMutationResponse, ipc::AppError> {
    repo_stash_pop_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内按稳定 `expectedStashOid` 重新匹配当前 reflog 后精确删除对应 Stash（12B.2 真实实现）
#[tauri::command]
pub async fn repo_stash_drop(
    request: ipc::StashDropRequest,
) -> Result<ipc::StashMutationResponse, ipc::AppError> {
    repo_stash_drop_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内对指定历史提交执行 Revert（支持合并提交 mainline 与 noCommit，12C.1 真实实现）
#[tauri::command]
pub async fn repo_revert_commit(
    request: ipc::RevertCommitRequest,
) -> Result<ipc::RevertCommitResponse, ipc::AppError> {
    repo_revert_commit_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内继续进行中的 Revert（非交互 `GIT_EDITOR=true`，12C.1 真实实现）
#[tauri::command]
pub async fn repo_revert_continue(
    request: ipc::RevertContinueRequest,
) -> Result<ipc::RevertCommitResponse, ipc::AppError> {
    repo_revert_continue_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内中止进行中的 Revert 并恢复清晰状态（12C.1 真实实现）
#[tauri::command]
pub async fn repo_revert_abort(
    request: ipc::RevertAbortRequest,
) -> Result<ipc::RevertCommitResponse, ipc::AppError> {
    repo_revert_abort_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内按 Soft / Mixed / Hard 模式重置当前分支至目标提交（12C.1 真实实现）
#[tauri::command]
pub async fn repo_reset_commit(
    request: ipc::ResetCommitRequest,
) -> Result<ipc::ResetCommitResponse, ipc::AppError> {
    repo_reset_commit_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内执行显式预期 OID 租约安全强推（固定 `--force-with-lease=<ref>:<expected_oid>`）并通过 Channel 实时推送同步帧（12C.1 真实实现）
#[tauri::command]
pub async fn repo_force_push_with_lease(
    request: ipc::ForcePushWithLeaseRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::SyncOperationResponse, ipc::AppError> {
    repo_force_push_with_lease_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 纯只读列出当前仓库已配置的全部远端、Fetch/Push URL（继承与多值）及关联分支（12D.2 真实实现）
#[tauri::command]
pub async fn repo_list_remotes(
    request: ipc::RemoteListRequest,
) -> Result<ipc::RemoteListResponse, ipc::AppError> {
    repo_list_remotes_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内新增远端（支持可选显式初始 Push URL，拒绝重名覆盖，12D.1 真实实现）
#[tauri::command]
pub async fn repo_remote_add(
    request: ipc::RemoteAddRequest,
) -> Result<ipc::RemoteMutationResponse, ipc::AppError> {
    repo_remote_add_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内分别编辑远端 Fetch/Push URL 或恢复 Push URL 继承（12D.1 真实实现）
#[tauri::command]
pub async fn repo_remote_set_url(
    request: ipc::RemoteSetUrlRequest,
) -> Result<ipc::RemoteMutationResponse, ipc::AppError> {
    repo_remote_set_url_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内重命名远端并同步配置、`refs/remotes/*` 与本地 upstream（12D.1 真实实现）
#[tauri::command]
pub async fn repo_remote_rename(
    request: ipc::RemoteRenameRequest,
) -> Result<ipc::RemoteMutationResponse, ipc::AppError> {
    repo_remote_rename_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内删除本地远端配置与追踪引用（绝不触碰远端实体与其他远端，12D.1 真实实现）
#[tauri::command]
pub async fn repo_remote_delete(
    request: ipc::RemoteDeleteRequest,
) -> Result<ipc::RemoteMutationResponse, ipc::AppError> {
    repo_remote_delete_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内清理指定远端失效远端追踪分支并通过 Channel 实时推送同步帧（严禁删标签或碰其他远端，12D.1 / Q12 真实实现）
#[tauri::command]
pub async fn repo_remote_prune(
    request: ipc::RemotePruneRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::RemotePruneResponse, ipc::AppError> {
    repo_remote_prune_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 纯只读列出当前仓库 `refs/tags/*` 全部标签完整元数据与可选签名核验状态（12D.2 真实实现）
#[tauri::command]
pub async fn repo_list_tags(
    request: ipc::TagListRequest,
) -> Result<ipc::TagListResponse, ipc::AppError> {
    repo_list_tags_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内创建轻量、附注或 GPG/SSH 签名附注标签（支持目标变旧保护，严禁重名覆盖，12E.1 真实实现）
#[tauri::command]
pub async fn repo_tag_create(
    request: ipc::TagCreateRequest,
) -> Result<ipc::TagCreateResponse, ipc::AppError> {
    repo_tag_create_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内删除本地标签（支持可选对象 OID 原子比较删除，绝不碰远端或同名分支，12E.1 真实实现）
#[tauri::command]
pub async fn repo_tag_delete_local(
    request: ipc::TagDeleteLocalRequest,
) -> Result<ipc::TagDeleteLocalResponse, ipc::AppError> {
    repo_tag_delete_local_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内推送单个指定标签或全部本地标签到指定远端（逐 ref 汇报，绝不夹带分支或自动强推，12E.1 真实实现）
#[tauri::command]
pub async fn repo_tag_push(
    request: ipc::TagPushRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::TagPushResponse, ipc::AppError> {
    repo_tag_push_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 纯只读探测指定远端唯一推送端点与远端标签对象 OID（保持 `repo_list_tags` 离线，为远端删标签提供确认锚点，12E.1 / W4A-R2-P1-05）
#[tauri::command]
pub async fn repo_prepare_tag_delete_remote(
    request: ipc::PrepareTagDeleteRemoteRequest,
) -> Result<ipc::PrepareTagDeleteRemoteResponse, ipc::AppError> {
    repo_prepare_tag_delete_remote_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内删除指定远端上的指定标签（严格 `:refs/tags/<name>`，绝不删本地标签或误删同名分支，12E.1 真实实现）
#[tauri::command]
pub async fn repo_tag_delete_remote(
    request: ipc::TagDeleteRemoteRequest,
    on_event: tauri::ipc::Channel<ipc::SyncStreamFrame>,
) -> Result<ipc::TagDeleteRemoteResponse, ipc::AppError> {
    repo_tag_delete_remote_in_state(&crate::AppState::shared(), request, on_event).await
}

/// 纯只读查询指定仓库当前的进程内存撤销栈状态摘要（20A.2 真实实现）
#[tauri::command]
pub async fn repo_get_undo_state(
    request: ipc::UndoStateRequest,
) -> Result<ipc::UndoStateResponse, ipc::AppError> {
    repo_get_undo_state_in_state(&crate::AppState::shared(), request).await
}

/// 纯只读预览仓库栈顶撤销操作、检测外部二次修改并签发重验令牌（20A.2 真实实现，绝不消耗备份）
#[tauri::command]
pub async fn repo_preview_undo(
    request: ipc::UndoPreviewRequest,
) -> Result<ipc::UndoPreviewResponse, ipc::AppError> {
    repo_preview_undo_in_state(&crate::AppState::shared(), request).await
}

/// 在单仓串行写队列内重验实时状态与重验令牌并执行本地撤销恢复（20B.1 真实实现，绝不触碰远端）
#[tauri::command]
pub async fn repo_execute_undo(
    request: ipc::ExecuteUndoRequest,
) -> Result<ipc::ExecuteUndoResponse, ipc::AppError> {
    repo_execute_undo_in_state(&crate::AppState::shared(), request).await
}
