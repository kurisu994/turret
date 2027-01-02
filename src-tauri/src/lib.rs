//! Turret Tauri v2 后端库入口与 IPC 命令注册中心

pub mod ai;
pub mod env_fix;
pub mod git;
pub mod ipc;
pub mod ipc_m11;
pub mod ipc_m12;
pub mod ipc_m2;
pub mod platform;
pub mod repo_manager;
pub mod thresholds;
pub mod undo_stack;
pub mod watcher;

macro_rules! with_ipc_commands {
    ($callback:ident) => {
        $callback! {
            commands::ping => ping,
            commands::app_bootstrap => app_bootstrap,
            tauri_commands::repo_open => repo_open,
            commands::repo_get_snapshot => repo_get_snapshot,
            commands::repo_stage_paths => repo_stage_paths,
            commands::repo_unstage_paths => repo_unstage_paths,
            commands::repo_commit => repo_commit,
            commands::repo_get_diff => repo_get_diff,
            commands::ai_generate_commit_message => ai_generate_commit_message,
            commands::ai_cancel_generation => ai_cancel_generation,
            commands::layout_save => layout_save,
            commands::layout_load => layout_load,
            tauri_commands::action_dispatch => action_dispatch,
            commands::repo_close => repo_close,
            commands::bookmarks_list => bookmarks_list,
            commands::bookmarks_mutate => bookmarks_mutate,
            tauri_commands::window_focus_or_open_repo => window_focus_or_open_repo,
            commands::repo_list_refs => repo_list_refs,
            commands::repo_list_history => repo_list_history,
            commands::repo_get_commit_detail => repo_get_commit_detail,
            commands::repo_get_amend_baseline => repo_get_amend_baseline,
            commands::repo_init => repo_init,
            commands::repo_clone => repo_clone,
            commands::repo_clone_cancel => repo_clone_cancel,
            commands::repo_fetch => repo_fetch,
            commands::repo_pull => repo_pull,
            commands::repo_push => repo_push,
            commands::repo_branch_create => repo_branch_create,
            commands::repo_branch_rename => repo_branch_rename,
            commands::repo_branch_delete => repo_branch_delete,
            commands::repo_checkout_ref => repo_checkout_ref,
            commands::repo_merge_branch => repo_merge_branch,
            commands::repo_rebase_branch => repo_rebase_branch,
            commands::repo_get_identity => repo_get_identity,
            commands::repo_set_identity => repo_set_identity,
            commands::repo_open_in_editor => repo_open_in_editor,
            commands::repo_apply_hunk => repo_apply_hunk,
            commands::repo_prepare_discard_files => repo_prepare_discard_files,
            commands::repo_discard_files => repo_discard_files,
            commands::repo_append_gitignore => repo_append_gitignore,
            commands::repo_list_stashes => repo_list_stashes,
            commands::repo_get_stash_detail => repo_get_stash_detail,
            commands::repo_stash_save => repo_stash_save,
            commands::repo_stash_apply => repo_stash_apply,
            commands::repo_stash_pop => repo_stash_pop,
            commands::repo_stash_drop => repo_stash_drop,
            commands::repo_revert_commit => repo_revert_commit,
            commands::repo_revert_continue => repo_revert_continue,
            commands::repo_revert_abort => repo_revert_abort,
            commands::repo_reset_commit => repo_reset_commit,
            commands::repo_force_push_with_lease => repo_force_push_with_lease,
            commands::repo_list_remotes => repo_list_remotes,
            commands::repo_remote_add => repo_remote_add,
            commands::repo_remote_set_url => repo_remote_set_url,
            commands::repo_remote_rename => repo_remote_rename,
            commands::repo_remote_delete => repo_remote_delete,
            commands::repo_remote_prune => repo_remote_prune,
            commands::repo_list_tags => repo_list_tags,
            commands::repo_tag_create => repo_tag_create,
            commands::repo_tag_delete_local => repo_tag_delete_local,
            commands::repo_tag_push => repo_tag_push,
            commands::repo_prepare_tag_delete_remote => repo_prepare_tag_delete_remote,
            commands::repo_tag_delete_remote => repo_tag_delete_remote,
            commands::repo_get_undo_state => repo_get_undo_state,
            commands::repo_preview_undo => repo_preview_undo,
            commands::repo_execute_undo => repo_execute_undo
        }
    };
}

macro_rules! define_registered_ipc_commands {
    ($($module:ident :: $cmd:ident => $name:ident),* $(,)?) => {
        /// 与 `tauri::generate_handler!` 及 `tests/fixtures/contracts/ipc-commands.json` 严格对齐的单一权威命令全集
        pub const REGISTERED_IPC_COMMANDS: &[&str] = &[$(stringify!($name)),*];
    };
}

macro_rules! build_tauri_invoke_handler {
    ($($module:ident :: $cmd:ident => $name:ident),* $(,)?) => {
        tauri::generate_handler![$($module::$cmd),*]
    };
}

with_ipc_commands!(define_registered_ipc_commands);

pub mod commands;
mod desktop;
mod tauri_commands;

// 按函数名显式重导出全部 66 个已注册命令及测试辅助入口以保持 crate root 调用兼容，避免通配重导出命令宏引发冲突
pub use commands::{
    action_dispatch, ai_cancel_generation, ai_generate_commit_message,
    ai_generate_commit_message_production_with_keychain,
    ai_generate_commit_message_production_with_keychain_and_window,
    ai_generate_commit_message_with_fallible_sink, ai_generate_commit_message_with_sink,
    app_bootstrap, bookmarks_list, bookmarks_mutate, layout_load, layout_save, ping,
    repo_append_gitignore, repo_apply_hunk, repo_branch_create, repo_branch_delete,
    repo_branch_rename, repo_checkout_ref, repo_clone, repo_clone_cancel, repo_clone_with_sink,
    repo_close, repo_commit, repo_commit_with_hook_sink, repo_discard_files, repo_execute_undo,
    repo_fetch, repo_fetch_with_sink, repo_force_push_with_lease,
    repo_force_push_with_lease_with_sink, repo_get_amend_baseline, repo_get_commit_detail,
    repo_get_diff, repo_get_identity, repo_get_snapshot, repo_get_stash_detail,
    repo_get_undo_state, repo_init, repo_list_history, repo_list_refs, repo_list_remotes,
    repo_list_stashes, repo_list_tags, repo_merge_branch, repo_open, repo_open_in_editor,
    repo_open_in_editor_in_state, repo_open_in_editor_with_launcher, repo_prepare_discard_files,
    repo_prepare_tag_delete_remote, repo_preview_undo, repo_pull, repo_pull_with_sink, repo_push,
    repo_push_with_sink, repo_rebase_branch, repo_remote_add, repo_remote_delete,
    repo_remote_prune, repo_remote_prune_with_sink, repo_remote_rename, repo_remote_set_url,
    repo_reset_commit, repo_revert_abort, repo_revert_commit, repo_revert_continue,
    repo_set_identity, repo_stage_paths, repo_stash_apply, repo_stash_drop, repo_stash_pop,
    repo_stash_save, repo_tag_create, repo_tag_delete_local, repo_tag_delete_remote,
    repo_tag_delete_remote_with_sink, repo_tag_push, repo_tag_push_with_sink, repo_unstage_paths,
    window_focus_or_open_repo, EditorLaunchOutcome,
};
pub use repo_manager::{RepoSnapshotUpdatedEvent, REPO_SNAPSHOT_UPDATED_EVENT};
pub use watcher::RepoWatcherRegistry;

#[cfg(test)]
use commands::ai_config::reset_ai_runtime_config_state_for_test;
#[cfg(test)]
use commands::ai_config::shared_active_operation_registry;
pub use commands::ai_config::{
    clear_ai_runtime_config, clear_ai_runtime_config_versioned,
    clear_ai_runtime_config_versioned_with_status, get_active_ai_config_version,
    get_ai_runtime_config, get_configured_ai_runtime_config, get_confirmed_ai_config_version,
    is_ai_runtime_configured, set_ai_runtime_config, set_ai_runtime_config_with_credential_state,
    shared_ai_session_registry,
};
use commands::ai_config::{register_shared_tauri_app_handle, shared_tauri_app_handle_lock};
pub use commands::ai_secret::{
    handle_ai_secret_clear_with_keychain, handle_ai_secret_set_with_keychain,
    handle_ai_secret_status_with_keychain, sync_ai_runtime_config_json,
    sync_ai_runtime_config_json_with_status,
};
#[cfg(test)]
use commands::ai_sessions::register_ai_session_or_consume_pre_cancel;
pub use commands::ai_sessions::{
    active_ai_generation_count, cancel_active_ai_generation_confirmed,
    cancel_ai_generation_with_status, cancel_ai_generations_for_repo,
    cancel_ai_generations_for_repo_session, cancel_ai_generations_for_window,
    pre_cancelled_ai_request_count,
};
use commands::ai_sessions::{
    finish_ai_session, register_ai_session_or_consume_pre_cancel_for_session,
    resolve_production_ai_runtime_config,
};
pub use commands::operations::{
    active_operation_count, cancel_operations_for_repo, cancel_operations_for_repo_session,
    cancel_repo_operation, cancel_repo_operation_for_session, pre_cancelled_operation_count,
};
use commands::operations::{
    finish_active_operation, register_active_operation_token_for_session,
    register_active_sync_operation_token_for_session,
};
pub use commands::runtime_state::{AiCancelStatus, AiRuntimeConfig, OperationCancelStatus};
pub use desktop::{
    apply_isolation_to_tauri_config, apply_isolation_to_window_configs, attach_repo_version_bridge,
    build_action_dispatch_envelope, build_native_app_menu, build_native_menu_spec,
    clear_window_menu_context, create_tauri_builder, dispatch_action_envelope_to_targets,
    dispatch_ipc_smoke, dispatch_ipc_smoke_in_state, dispatch_native_menu_action_to_targets,
    execute_ipc_smoke_report, focus_or_open_repo_in_state,
    focus_or_open_repo_in_state_with_window_creator, get_initialized_isolated_runtime,
    get_window_menu_context, handle_native_menu_event_to_targets, handle_window_close_lifecycle,
    init_process_isolated_runtime_once, install_commit_hook_bridge, install_repo_version_bridge,
    is_isolated_data_dir_env_set, layout_load_in_dir, layout_save_in_dir,
    parse_isolated_data_dir_value, prepare_isolated_runtime_from_value,
    register_action_dispatch_listener, register_commit_hook_listener, release_window_resources,
    resolve_commit_hook_target_window, resolve_isolated_runtime_from_env,
    resolve_turret_preview_uri, run, sanitize_loaded_layout,
    should_enable_webview_incognito_from_env, should_enable_webview_incognito_from_value,
    sync_window_menu_context_json, unregister_action_dispatch_listener,
    unregister_commit_hook_listener, validate_layout_app_data_dir, validate_layout_ownership,
    validate_layout_snapshot_for_save, ActionDispatchDelivery, ActionDispatchEventPayload,
    ActionTargetWindow, AppState, CommitHookOutputEvent, IpcSmokeReport, IsolatedRuntimeConfig,
    MenuItemSyncState, NativeMenuEntry, NativeMenuEntryKind, NativeMenuGroup, NativeMenuSpec,
    PreviewProtocolResponse, WindowCloseLifecyclePhase, WindowMenuContext, ACTION_DISPATCH_EVENT,
    REPO_COMMIT_HOOK_OUTPUT_EVENT, TURRET_ISOLATED_DATA_DIR_ENV, TURRET_PREVIEW_SCHEME,
};
use desktop::{
    apply_window_menu_state_to_app, build_commit_hook_sink, emit_action_dispatch_event,
    ensure_watcher_started_for_handle, lock_mutex, resolve_trusted_app_data_dir,
    WindowCloneOperationGuard, DEFAULT_MAIN_WINDOW_LABEL,
};
#[cfg(test)]
use desktop::{
    finalize_closed_repo_session, focus_or_open_repo_in_state_with_activation_hooks,
    is_dispatchable_native_menu_action, layout_save_in_dir_with_writer,
    resolve_or_create_smoke_app_state, LAYOUT_STORE_FILE_NAME,
};

#[cfg(test)]
mod tests;
