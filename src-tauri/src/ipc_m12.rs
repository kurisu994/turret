//! M1.2（Wave 2A & Wave 3A）前后端冻结 IPC 契约数据结构与参数校验入口

use serde::{Deserialize, Serialize};

use crate::ipc::{
    AppError, DiffBasis, DiffTruncatedReason, FileChangeStatus, RepoSnapshot, SyncAuthMode,
};
use crate::ipc_m11::{MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION};

mod contract;
mod contract_history;
mod contract_stash;
mod validation;
mod validation_wave3a;

pub use contract::AppendGitignoreRequest;
pub use contract::AppendGitignoreResponse;
pub use contract::ApplyHunkRequest;
pub use contract::DiscardExpectedTarget;
pub use contract::DiscardFileOutcomeKind;
pub use contract::DiscardFileResult;
pub use contract::DiscardFilesRequest;
pub use contract::DiscardFilesResponse;
pub use contract::DiscardPendingItem;
pub use contract::DiscardTargetKind;
pub use contract::HunkAction;
pub use contract::IgnoreRuleMode;
pub use contract::PrepareDiscardFilesRequest;
pub use contract::PrepareDiscardFilesResponse;
pub use contract_history::ForcePushWithLeaseRequest;
pub use contract_history::ResetCommitRequest;
pub use contract_history::ResetCommitResponse;
pub use contract_history::ResetMode;
pub use contract_history::RevertAbortRequest;
pub use contract_history::RevertCommitRequest;
pub use contract_history::RevertCommitResponse;
pub use contract_history::RevertContinueRequest;
pub use contract_stash::StashApplyRequest;
pub use contract_stash::StashDetailRequest;
pub use contract_stash::StashDetailResponse;
pub use contract_stash::StashDropRequest;
pub use contract_stash::StashDropStatus;
pub use contract_stash::StashEntry;
pub use contract_stash::StashFileDiffPreview;
pub use contract_stash::StashFileEntry;
pub use contract_stash::StashFileSource;
pub use contract_stash::StashListRequest;
pub use contract_stash::StashListResponse;
pub use contract_stash::StashMutationResponse;
pub use contract_stash::StashPopRequest;
pub use contract_stash::StashSaveRequest;
pub use contract_stash::StashSaveResponse;
pub use validation::check_no_overlapping_repo_paths;
pub use validation::validate_append_gitignore_request;
pub use validation::validate_apply_hunk_request;
pub use validation::validate_discard_files_request;
pub use validation::validate_hunk_basis_action;
pub use validation::validate_prepare_discard_files_request;
pub use validation_wave3a::push_url_contains_embedded_credentials;
pub(crate) use validation_wave3a::redact_push_url_for_error;
pub use validation_wave3a::validate_canonical_remote_head_ref;
pub use validation_wave3a::validate_force_push_with_lease_request;
pub use validation_wave3a::validate_required_commit_oid;
pub use validation_wave3a::validate_required_push_url;
pub use validation_wave3a::validate_reset_commit_request;
pub use validation_wave3a::validate_revert_abort_request;
pub use validation_wave3a::validate_revert_commit_request;
pub use validation_wave3a::validate_revert_continue_request;
pub use validation_wave3a::validate_stash_apply_request;
pub use validation_wave3a::validate_stash_detail_request;
pub use validation_wave3a::validate_stash_drop_request;
pub use validation_wave3a::validate_stash_list_request;
pub use validation_wave3a::validate_stash_pop_request;
pub use validation_wave3a::validate_stash_save_request;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_wave3a;
