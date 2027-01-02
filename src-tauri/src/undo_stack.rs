//! 仓库级进程内存撤销栈（Milestone 2 · 20A.2 / 20B.1）：
//! - 按规范化仓库路径（`canonical_git_dir`）与物理目录节点身份（`RepoPhysicalIdentity`）双重隔离维护进程内存中的有界撤销栈，绝不跨应用重启持久化；
//! - 写操作失败或取消绝不入栈；预览与取消绝不消耗或破坏任何恢复备份；
//! - 撤销前实时重验 `revalidation_token`、外部二次修改（工作区文件/权限/Index 扩展标志/HEAD/独立目标分支引用/分支配置/Stash 顺序）与安全边界，
//!   未明确确认、令牌过期或命中硬阻断条件一律拒绝，绝不静默覆盖；
//! - 仅执行本地离线精确恢复，禁用外部 Hook 与隐式远端拉取，绝不触碰任何远端或发起 push / force-push。

pub(crate) mod capture;
pub(crate) mod checkout_plan;
pub(crate) mod filter_guard;
pub(crate) mod fs_safe;
pub(crate) mod git_exec;
pub(crate) mod index_io;
pub(crate) mod probe;
pub(crate) mod restore;
pub(crate) mod stash_restore;
mod store;
pub(crate) mod types;
pub(crate) mod worktree_plan;

pub use store::{
    UndoStackConfig, UndoStackStore, DEFAULT_MAX_UNDO_ENTRIES_PER_REPO,
    DEFAULT_MAX_UNDO_ENTRY_TOTAL_BYTES, DEFAULT_MAX_UNDO_FILE_BYTES,
    DEFAULT_MAX_UNDO_REPO_TOTAL_BYTES,
};

pub(crate) use capture::{
    capture_checkout_pre_state, capture_commit_pre_state, capture_delete_branch_pre_state,
    capture_file_discard_pre_state, capture_hunk_discard_pre_state, capture_merge_pre_state,
    capture_reset_pre_state, finalize_checkout_undo_record, finalize_commit_undo_record,
    finalize_delete_branch_undo_record, finalize_drop_stash_undo_record_verified,
    finalize_file_discard_undo_record, finalize_hunk_discard_undo_record,
    finalize_merge_undo_record, finalize_reset_undo_record,
};
/// Wave 3A Line Discard 预留统一捕获钩子（供后续行级操作波次直接接入）
#[allow(unused_imports)]
pub(crate) use capture::{capture_line_discard_pre_state, finalize_line_discard_undo_record};
pub(crate) use probe::preview_repo_undo;
pub(crate) use restore::execute_repo_undo;

#[cfg(test)]
mod tests;
