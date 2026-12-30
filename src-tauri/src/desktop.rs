use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager};

use crate::{
    commands, git, ipc, repo_manager, tauri_commands, RepoSnapshotUpdatedEvent,
    REGISTERED_IPC_COMMANDS, REPO_SNAPSHOT_UPDATED_EVENT,
};

use crate::{
    cancel_ai_generations_for_repo, cancel_ai_generations_for_repo_session,
    cancel_ai_generations_for_window, cancel_operations_for_repo,
    cancel_operations_for_repo_session, register_shared_tauri_app_handle,
    shared_tauri_app_handle_lock,
};
mod action_dispatch;
mod commit_hook;
mod focus_open;
mod isolation;
#[cfg(test)]
pub(crate) use isolation::ScopedTestIsolatedRuntimeGuard;
mod isolation_fs;
mod layout;
mod layout_io;
mod menu_app;
mod menu_spec;
mod preview;
mod smoke;
mod smoke_report;
mod startup;
mod state;
mod window;
mod window_menu;

pub use action_dispatch::{
    build_action_dispatch_envelope, dispatch_action_envelope_to_targets,
    dispatch_native_menu_action_to_targets, handle_native_menu_event_to_targets,
    register_action_dispatch_listener, unregister_action_dispatch_listener, ActionDispatchDelivery,
    ActionDispatchEventPayload, ActionTargetWindow, ACTION_DISPATCH_EVENT,
};
pub(super) use action_dispatch::{
    collect_sorted_action_targets, dispatch_native_menu_action_with_app,
    emit_action_dispatch_event, is_dispatchable_native_menu_action,
};
pub use commit_hook::{
    attach_repo_version_bridge, install_commit_hook_bridge, install_repo_version_bridge,
    register_commit_hook_listener, resolve_commit_hook_target_window,
    unregister_commit_hook_listener, CommitHookOutputEvent, REPO_COMMIT_HOOK_OUTPUT_EVENT,
};
pub(super) use commit_hook::{build_commit_hook_sink, lock_mutex};
#[cfg(test)]
pub(super) use focus_open::focus_or_open_repo_in_state_with_activation_hooks;
pub use focus_open::{
    focus_or_open_repo_in_state, focus_or_open_repo_in_state_with_window_creator,
};
pub(crate) use isolation::expected_isolated_app_data_dir_identity_for_file;
#[cfg(test)]
pub(crate) use isolation::mount_isolated_runtime_to_services;
pub(super) use isolation::mount_isolated_runtime_to_shared_services;
pub use isolation::{
    apply_isolation_to_tauri_config, apply_isolation_to_window_configs,
    get_initialized_isolated_runtime, init_process_isolated_runtime_once,
    is_isolated_data_dir_env_set, parse_isolated_data_dir_value,
    prepare_isolated_runtime_from_value, resolve_isolated_runtime_from_env,
    should_enable_webview_incognito_from_env, should_enable_webview_incognito_from_value,
    IsolatedRuntimeConfig, TURRET_ISOLATED_DATA_DIR_ENV,
};
pub(crate) use isolation_fs::{
    normalize_lexical_path_for_nofollow, validate_isolated_dir_git_boundary,
};
#[cfg(test)]
pub(super) use layout::resolve_trusted_app_data_dir_with_fallback;
pub(super) use layout::{
    atomic_write_layout_store, default_layout_for, layout_storage_key, normalize_layout_repo_id,
    normalize_path_lexical_and_canonical, read_layout_store_file, resolve_trusted_app_data_dir,
    shared_layout_store_lock, LayoutStoreFile, ReadLayoutStoreOutcome, LAYOUT_STORE_FILE_NAME,
    LAYOUT_STORE_SCHEMA_VERSION,
};
pub use layout::{
    sanitize_loaded_layout, validate_layout_app_data_dir, validate_layout_ownership,
    validate_layout_snapshot_for_save,
};
#[cfg(test)]
pub(super) use layout_io::layout_save_in_dir_with_writer;
pub use layout_io::{layout_load_in_dir, layout_save_in_dir};
pub use menu_app::build_native_app_menu;
pub use menu_spec::{
    build_native_menu_spec, NativeMenuEntry, NativeMenuEntryKind, NativeMenuGroup, NativeMenuSpec,
};
pub(super) use preview::handle_turret_preview_protocol_request;
pub use preview::{resolve_turret_preview_uri, PreviewProtocolResponse, TURRET_PREVIEW_SCHEME};
#[cfg(test)]
pub(super) use smoke::resolve_or_create_smoke_app_state;
pub use smoke::{dispatch_ipc_smoke, dispatch_ipc_smoke_in_state};
pub(super) use smoke_report::run_real_tauri_ipc_smoke;
pub use smoke_report::{execute_ipc_smoke_report, IpcSmokeReport};
pub use startup::{create_tauri_builder, run};
pub use state::AppState;
pub(crate) use state::{
    ensure_isolated_trash_dir_ready, freeze_explicit_isolated_trash_dir, freeze_isolated_trash_dir,
};
pub(super) use window::{
    begin_release_window_resources_session, derive_window_title_for_repo,
    ensure_watcher_started_for_handle, finalize_closed_repo_session, focus_existing_tauri_window,
    resolve_active_window_label_from_app, take_window_clone_operations, WindowCloneOperationGuard,
};
pub use window::{
    handle_window_close_lifecycle, release_window_resources, WindowCloseLifecyclePhase,
};
pub(super) use window_menu::{
    apply_window_menu_state_to_app, resolve_window_label_for_repo, DEFAULT_MAIN_WINDOW_LABEL,
};
pub use window_menu::{
    clear_window_menu_context, get_window_menu_context, sync_window_menu_context_json,
    MenuItemSyncState, WindowMenuContext,
};
