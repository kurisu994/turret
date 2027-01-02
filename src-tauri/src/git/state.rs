//! 只读 Git 仓库路径解析、状态机探测与允许操作校验模块

mod command;
mod fingerprints;
mod paths;
mod porcelain;
mod probe;
mod process;
mod refs;
mod types;

#[cfg(test)]
use command::run_std_command_with_timeout;
pub(crate) use command::run_std_command_with_timeout_cancellable;
use fingerprints::{canonicalize_repo_identity, sample_repo_state_fingerprint};
pub use paths::resolve_git_paths;
use paths::{
    is_invalid_ref_placeholder, is_safe_ref_name, is_valid_oid_bytes,
    parse_symbolic_ref_target_bytes, trim_ascii_bytes,
};
use porcelain::run_readonly_porcelain_status;
pub use probe::{
    compute_allowed_actions, probe_repo_state, probe_repo_state_with_env,
    probe_repo_state_with_env_and_overrides, probe_repo_state_with_env_overrides_and_cancel,
    validate_state_action,
};
use process::{
    build_isolated_readonly_git_command, reap_supervised_child_bounded, spawn_pipe_reader,
    wait_stream_until_deadline, wait_stream_until_deadline_cancellable, PipeStreamKind,
};
pub(crate) use refs::find_in_packed_refs_bytes;
pub(crate) use refs::probe_operation_state as probe_operation_state_fs_readonly;
use refs::{
    probe_head_state_with_env_overrides_and_cancel, probe_operation_state, read_loose_ref_bytes_at,
};
pub(crate) use types::PorcelainStatusSummary;
pub use types::{
    full_local_branch_ref, OperationExitAction, RepoGitPaths, RepoStateProbe, StateAction,
};
use types::{GIT_READONLY_PROBE_TIMEOUT, MAX_STATE_PROBE_RETRIES, MAX_SYMBOLIC_REF_DEPTH};

#[cfg(test)]
use command::build_unified_timeout_error;
#[cfg(test)]
use paths::clean_lexical_path;
#[cfg(test)]
use paths::parse_gitdir_pointer_bytes;
#[cfg(test)]
use paths::strip_utf8_bom;
#[cfg(test)]
use probe::probe_repo_state_with_hook;
#[cfg(test)]
use process::build_timeout_termination_error;
#[cfg(test)]
use process::terminate_process_tree_on_timeout_with;
#[cfg(test)]
use refs::probe_head_state;

/// 解析 `git status --porcelain=v1 -z` 原始字节流（保留原始字节排序与去重，正确消费 `R`/`C` 双 NUL 原路径）
pub(crate) fn parse_porcelain_z(
    stdout: &[u8],
) -> Result<PorcelainStatusSummary, crate::ipc::AppError> {
    porcelain::parse_porcelain_z_impl(stdout)
}

#[cfg(test)]
mod tests;
