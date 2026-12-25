//! M1.1 冻结跨边界契约总入口（保留全部边界常量与 63 项领域 DTO 精确显式重导出）

use super::{AppError, Deserialize, FileChangeStatus, RepoSnapshot, Serialize};

mod bookmarks_window;
mod clone_sync;
mod identity;
mod refs_history;

/// JavaScript 安全整数最大正上界（`Number.MAX_SAFE_INTEGER = 2^53 - 1`）
pub const MAX_JS_SAFE_INT: u64 = 9_007_199_254_740_991;

/// 历史分页单次查询条数硬上限（防止单次请求拉取过量提交阻塞前端与 IPC）
pub const MAX_HISTORY_PAGE_LIMIT: u32 = 1_000;

/// 历史分页单次查询条数上限历史别名（统一指向 `MAX_HISTORY_PAGE_LIMIT`）
pub const MAX_COMMIT_HISTORY_LIMIT: u32 = MAX_HISTORY_PAGE_LIMIT;

/// 乐观并发 `expectedStateVersion` 最小合法下界
pub const MIN_EXPECTED_STATE_VERSION: u64 = 1;

/// 单仓身份配置严格白名单 Git 键集合（仅允许读写此三项，严禁扩散到其余 Git 配置）
pub const ALLOWED_REPO_IDENTITY_GIT_KEYS: [&str; 3] = ["user.name", "user.email", "commit.gpgSign"];

pub use bookmarks_window::{
    BookmarkEntry, BookmarkFolder, BookmarkMutationRequest, BookmarkRepoSummary,
    BookmarkStoreSnapshot, RecentRepoEntry, WindowFocusOutcome, WindowFocusRequest,
    WindowFocusResponse,
};
pub use clone_sync::{
    CloneCancelRequest, CloneCancelResponse, CloneCleanupStatus, ClonePhase, CloneRepoRequest,
    CloneRepoResponse, CloneStreamFrame, CloneTerminalKind, FetchRequest, InitRepoRequest,
    InitRepoResponse, PullRequest, PullStrategy, PushRequest, SyncAuthMode, SyncOperationResponse,
    SyncStreamFrame,
};
pub use identity::{
    GpgSignFieldPatch, GpgSignSetting, IdentityValueOrigin, RepoIdentityField,
    RepoIdentityFieldWriteResult, RepoIdentityGitConfigKey, RepoIdentityGpgSignField,
    RepoIdentityPatchOp, RepoIdentityRequest, RepoIdentitySnapshot, RepoIdentityStringField,
    RepoIdentityUpdateRequest, RepoIdentityUpdateResponse, StringFieldPatch,
};
pub use refs_history::{
    AmendBaselineRequest, AmendBaselineResponse, BranchCreateRequest, BranchDeleteRequest,
    BranchOperationResponse, BranchRenameRequest, CheckoutRefRequest, CommitDetailRequest,
    CommitDetailResponse, CommitFileEntry, CommitHistoryCursor, CommitHistoryPage,
    CommitHistoryRequest, CommitParentSummary, CommitSummaryEntry, ListRefsRequest,
    MergeBranchRequest, RebaseBranchRequest, RefAheadBehind, RefEntry, RefKind, RefSelectionIntent,
    RefTreeSnapshot,
};
