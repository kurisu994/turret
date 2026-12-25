//! 仓库实时绑定校验、会话活性与路径身份复核。

use super::GitRepoBinding;
use crate::env_fix::CancellationToken;
use crate::git::state;
use crate::ipc::AppError;
use crate::repo_manager::RepoHandle;
use crate::repo_manager::RepoSessionToken;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

pub(super) fn resolve_stale_versions_for_repo_hint(
    repo_id_hint: Option<&str>,
    fallback_index_version: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    if let Some(repo_id) = repo_id_hint {
        if let Ok(handle) = crate::repo_manager::RepoManager::shared().get_handle(repo_id) {
            let (s, i) = handle.current_versions();
            return (Some(s), Some(i));
        }
    }
    (None, fallback_index_version)
}

/// 同步核验当前工作区 `.git` 解析得到的规范仓库身份是否仍与预期 `GitRepoBinding` 完全一致
pub(super) fn verify_live_binding_matches_sync(
    worktree_path: &Path,
    expected: &GitRepoBinding,
    repo_id_hint: Option<&str>,
    fallback_index_version: Option<u64>,
) -> Result<(), AppError> {
    let (latest_state, latest_index) =
        resolve_stale_versions_for_repo_hint(repo_id_hint, fallback_index_version);
    let make_drift =
        |detail: String| AppError::stale_state(detail, None, latest_state, latest_index);

    let paths = state::resolve_git_paths(worktree_path).map_err(|err| {
        make_drift(format!(
            "Repository identity drifted or became unavailable at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;
    let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root").map_err(|err| {
        make_drift(format!(
            "Worktree root identity drifted at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;
    let canon_git = canonicalize_path(&paths.git_dir, "git_dir").map_err(|err| {
        make_drift(format!(
            "Git dir identity drifted at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;
    let canon_common = canonicalize_path(&paths.common_dir, "common_dir").map_err(|err| {
        make_drift(format!(
            "Git common_dir identity drifted at '{}': {}",
            worktree_path.display(),
            err.message
        ))
    })?;

    if canon_wt != expected.worktree_root
        || canon_git != expected.git_dir
        || canon_common != expected.common_dir
        || paths.is_linked_worktree != expected.is_linked_worktree
    {
        return Err(make_drift(format!(
            "Repository identity drifted during readonly snapshot read at '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
            worktree_path.display(),
            expected.worktree_root.display(),
            expected.git_dir.display(),
            expected.common_dir.display(),
            expected.is_linked_worktree,
            canon_wt.display(),
            canon_git.display(),
            canon_common.display(),
            paths.is_linked_worktree,
        )));
    }

    Ok(())
}

pub(super) async fn verify_live_binding_matches_async(
    worktree_path: &Path,
    expected: &GitRepoBinding,
    repo_id_hint: Option<&str>,
    fallback_index_version: Option<u64>,
) -> Result<(), AppError> {
    let wt = worktree_path.to_path_buf();
    let exp = expected.clone();
    let repo_id = repo_id_hint.map(ToString::to_string);
    tokio::task::spawn_blocking(move || {
        verify_live_binding_matches_sync(&wt, &exp, repo_id.as_deref(), fallback_index_version)
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining post-read repository identity verification: {err}"
        ))
    })?
}

pub(super) fn check_cancelled(
    cancel: Option<&CancellationToken>,
    message: &str,
) -> Result<(), AppError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(AppError::cancelled(None, message, None, None));
    }
    Ok(())
}

pub(super) fn canonicalize_path(path: &Path, label: &str) -> Result<PathBuf, AppError> {
    fs::canonicalize(path).map_err(|err| {
        AppError::io_error(format!(
            "Failed to canonicalize {label} {}: {err}",
            path.display()
        ))
    })
}

/// 统一构造携带当前仓库最新版本号的 `StaleState` 错误
pub(super) fn make_stale_state_error(handle: &RepoHandle, message: impl Into<String>) -> AppError {
    let (latest_state, latest_index) = handle.current_versions();
    AppError::stale_state(message, None, None, None)
        .with_latest_versions(Some(latest_state), Some(latest_index))
}

/// 阻塞校验实时仓库规范路径身份是否仍与 `RepoHandle` 完全一致（漂移或不可用时明确返回 `StaleState`）
pub(super) fn verify_live_repo_paths_match_handle_sync(
    expected_worktree: &Path,
    expected_git_dir: &Path,
    expected_common_dir: &Path,
    expected_linked: bool,
    repo_id: &str,
    versions: (u64, u64),
) -> Result<(state::RepoGitPaths, PathBuf, PathBuf, PathBuf), AppError> {
    let make_drift = |detail: String| {
        AppError::stale_state(detail, None, None, None)
            .with_latest_versions(Some(versions.0), Some(versions.1))
    };

    let paths = state::resolve_git_paths(expected_worktree).map_err(|err| {
        make_drift(format!(
            "Repository identity drifted or became unavailable at '{}': {}",
            expected_worktree.display(),
            err.message
        ))
    })?;
    let canon_wt = canonicalize_path(&paths.worktree_root, "worktree root").map_err(|err| {
        make_drift(format!(
            "Worktree root identity drifted for '{}': {}",
            repo_id, err.message
        ))
    })?;
    let canon_git = canonicalize_path(&paths.git_dir, "git_dir").map_err(|err| {
        make_drift(format!(
            "Git dir identity drifted for '{}': {}",
            repo_id, err.message
        ))
    })?;
    let canon_common = canonicalize_path(&paths.common_dir, "common_dir").map_err(|err| {
        make_drift(format!(
            "Git common_dir identity drifted for '{}': {}",
            repo_id, err.message
        ))
    })?;

    if canon_wt != expected_worktree
        || canon_git != expected_git_dir
        || canon_common != expected_common_dir
        || paths.is_linked_worktree != expected_linked
    {
        return Err(make_drift(format!(
            "Repository identity drifted for '{}': expected (worktree={}, git_dir={}, common_dir={}, linked={}), actual (worktree={}, git_dir={}, common_dir={}, linked={})",
            repo_id,
            expected_worktree.display(),
            expected_git_dir.display(),
            expected_common_dir.display(),
            expected_linked,
            canon_wt.display(),
            canon_git.display(),
            canon_common.display(),
            paths.is_linked_worktree,
        )));
    }

    Ok((paths, canon_wt, canon_git, canon_common))
}

/// 异步复核实时工作区 `.git` 解析得到的规范仓库身份是否仍与 `RepoHandle` 完全一致（漂移时携带最新版本返回 `StaleState`）
pub(super) async fn verify_live_repo_paths_match_handle_async(
    handle: &RepoHandle,
    repo_id: &str,
) -> Result<(), AppError> {
    let expected_wt = handle.worktree_root().to_path_buf();
    let expected_git = handle.git_dir().to_path_buf();
    let expected_common = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let repo_id_owned = repo_id.to_string();
    let versions = handle.current_versions();
    tokio::task::spawn_blocking(move || {
        verify_live_repo_paths_match_handle_sync(
            &expected_wt,
            &expected_git,
            &expected_common,
            expected_linked,
            &repo_id_owned,
            versions,
        )
        .map(|_| ())
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining post-read handle repository identity check: {err}"
        ))
    })?
}

/// 统一校验 `RepoHandle` 当前打开会话令牌仍有效且未被关闭或被新会话代次取代（P1-07）
pub(super) fn verify_active_repo_session(
    handle: &RepoHandle,
    session_token: &RepoSessionToken,
    context_label: &str,
) -> Result<(), AppError> {
    if !session_token.is_active() || !handle.is_session_token_current(session_token) {
        return Err(make_stale_state_error(
            handle,
            format!(
                "Repository session '{}' (generation={}) has been closed or superseded during {context_label}",
                handle.repo_id(),
                session_token.session_generation(),
            ),
        ));
    }
    Ok(())
}

/// 异步复核实时仓库规范身份与 `RepoHandle` 一致并返回实时 `RepoGitPaths` 与 `GitRepoBinding`
pub(super) async fn verify_live_handle_paths_and_binding(
    handle: &RepoHandle,
) -> Result<(state::RepoGitPaths, GitRepoBinding), AppError> {
    let expected_wt = handle.worktree_root().to_path_buf();
    let expected_git = handle.git_dir().to_path_buf();
    let expected_common = handle.common_dir().to_path_buf();
    let expected_linked = handle.is_linked_worktree();
    let repo_id_owned = handle.repo_id().to_string();
    let versions = handle.current_versions();

    tokio::task::spawn_blocking(move || {
        let (paths, canon_wt, canon_git, canon_common) = verify_live_repo_paths_match_handle_sync(
            &expected_wt,
            &expected_git,
            &expected_common,
            expected_linked,
            &repo_id_owned,
            versions,
        )?;
        let binding = GitRepoBinding {
            worktree_root: canon_wt,
            git_dir: canon_git,
            common_dir: canon_common,
            is_linked_worktree: paths.is_linked_worktree,
        };
        Ok::<_, AppError>((paths, binding))
    })
    .await
    .map_err(|err| {
        AppError::internal_error(format!(
            "Failed joining live repository identity verification: {err}"
        ))
    })?
}
