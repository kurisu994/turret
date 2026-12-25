//! 独立于 UI Diff 分块的 AI Commit 上下文提取器（基于不可变 `FixedIndexSnapshot` 与临时 `GIT_INDEX_FILE`）

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncRead;

use crate::env_fix::{CancellationToken, CommandOutput, EnvFixState, ProcessRunner};
use crate::git::reader::{
    decode_repo_path_bytes, encode_repo_path_bytes, FixedIndexEntry, FixedIndexSnapshot,
};
use crate::git::state;
use crate::ipc::{AiCommitMode, AppError, FileChangeStatus, FileStatusEntry, HeadKind};
use crate::platform::{
    self, AuthMode, ExclusiveTempDir, PathResolutionMode, PipeEofMonitor, ProcessTreeHandle,
    TerminationOutcome,
};
use crate::repo_manager::RepoHandle;

/// Git SHA-1 空树对象 OID（精确 40 位十六进制：`4b825dc642cb6eb9a060e54bf8d69288fbee4904`）
pub use crate::git::reader::EMPTY_TREE_OID;

mod build;
mod command;
mod isolation;
mod materialize;
mod parse;
mod process;
mod prompt;
mod render;
mod scope;
mod types;

pub use build::build_ai_commit_context;
pub use build::build_ai_commit_context_with_env;
use command::build_empty_staged_scope_error;
use command::check_cancelled;
use command::ensure_git_success;
use command::fetch_recent_commit_titles;
use command::is_sha256_repo;
use command::validate_oid_str;
use isolation::AiGitIsolationEnv;
use materialize::materialize_and_verify_temp_index;
use materialize::read_tree_paths_readonly;
#[cfg(test)]
use materialize::verify_materialized_index_entries;
use parse::merge_file_summaries;
use parse::parse_name_status_z;
use parse::parse_numstat_z;
use parse::parse_unified_diff_sections;
use parse::trim_ascii_bytes;
use parse::ParsedFileDiff;
use process::run_isolated_git;
use process::run_isolated_git_with_stdin_file;
#[cfg(test)]
use process::run_supervised_std_command_with_stdin_file;
use prompt::build_budgeted_prompt;
use render::join_render_items_full;
use render::render_balanced_diff;
use render::render_full_text_section;
#[cfg(test)]
use render::render_single_file_within_budget;
use render::truncate_chars_exact;
use render::truncate_chars_with_ellipsis;
#[cfg(test)]
use render::water_fill_budgets;
use render::DiffRenderItem;
use scope::ensure_no_unmerged_conflicts;
use scope::filter_materializable_entries;
use scope::resolve_commit_base_scope;
pub use types::AiCommitContext;
pub use types::AiContextFileSummary;
pub use types::AiContextOptions;
pub use types::AiFileChangeKind;
use types::ResolvedBaseScope;
use types::AI_CONTEXT_GIT_TIMEOUT;
use types::AI_GIT_GLOBAL_ARGS;
pub use types::DEFAULT_AI_CONTEXT_CHAR_BUDGET;
pub use types::DEFAULT_RECENT_TITLE_LIMIT;
use types::EMPTY_BLOB_OID;
use types::EMPTY_BLOB_OID_SHA256;
use types::EMPTY_TREE_OID_SHA256;
use types::MIN_READABLE_HUNK_CHARS;
use types::PIPE_DRAIN_TIMEOUT;
use types::POST_KILL_CONFIRM_TIMEOUT;
use types::PROCESS_TERM_GRACE;

#[cfg(test)]
mod tests;
