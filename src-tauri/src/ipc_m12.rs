//! M1.2（Wave 2A）前后端冻结 IPC 契约数据结构与参数校验入口

use serde::{Deserialize, Serialize};

use crate::ipc::{AppError, DiffBasis, RepoSnapshot};
use crate::ipc_m11::{MAX_JS_SAFE_INT, MIN_EXPECTED_STATE_VERSION};

mod contract;
mod validation;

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
pub use validation::check_no_overlapping_repo_paths;
pub use validation::validate_append_gitignore_request;
pub use validation::validate_apply_hunk_request;
pub use validation::validate_discard_files_request;
pub use validation::validate_hunk_basis_action;
pub use validation::validate_prepare_discard_files_request;

#[cfg(test)]
mod tests;
