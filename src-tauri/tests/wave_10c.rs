//! 波次 10C 端到端集成测试：验证 10C.1 Git CLI 写引擎与暂存/撤暂存 IPC、10C.2 定向防抖监听器、10C.4 AI Commit 上下文提取器（覆盖 a02 / a03 / a04 / a05 / a06 / a09 / a10）

mod support;

use std::fs;
use std::path::PathBuf;
use std::process::Output;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::fixtures::{FixtureHookKind, FixtureRepo};
use turret_lib::ai::context::{
    build_ai_commit_context, AiContextOptions, AiFileChangeKind, DEFAULT_AI_CONTEXT_CHAR_BUDGET,
    DEFAULT_RECENT_TITLE_LIMIT, EMPTY_TREE_OID,
};
use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::{
    self, CreateBranchAtHeadRequest, HookOutputSink, OperationExitRequest,
};
use turret_lib::git::state::OperationExitAction;
use turret_lib::ipc::{
    AiCommitMode, AppErrorCode, CommitRequest, FileChangeStatus, FileStatusEntry, HeadKind,
    RepoOperationKind, RepoSnapshot, StagePathsRequest, UnstagePathsRequest,
};
use turret_lib::repo_manager::RepoManager;
use turret_lib::watcher::{
    classify_watched_path, RepoWatcher, WatchConfig, WatchEventKind, WatchedPathClass,
    WatcherManager,
};
use turret_lib::{commands, dispatch_ipc_smoke};

fn build_current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

fn run_fixture_git_raw(repo: &FixtureRepo, args: &[&str]) -> Output {
    repo.git_command(args)
        .output()
        .expect("execute fixture git command")
}

fn run_fixture_git_ok(repo: &FixtureRepo, args: &[&str]) -> Output {
    let output = run_fixture_git_raw(repo, args);
    assert!(
        output.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn run_fixture_git_stdout(repo: &FixtureRepo, args: &[&str]) -> String {
    let output = run_fixture_git_ok(repo, args);
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// 为普通夹具仓库锁定本地提交配置，隔离宿主机全局 `commit.gpgsign` / `core.hooksPath` 干扰
fn isolate_local_commit_config(repo: &FixtureRepo) {
    run_fixture_git_ok(repo, &["config", "--local", "commit.gpgsign", "false"]);
    run_fixture_git_ok(repo, &["config", "--local", "core.hooksPath", ".git/hooks"]);
}

fn find_file<'a>(snapshot: &'a RepoSnapshot, path: &str) -> Option<&'a FileStatusEntry> {
    snapshot.files.iter().find(|entry| entry.repo_path == path)
}

fn commit_parents(repo: &FixtureRepo, rev: &str) -> Vec<String> {
    let line = run_fixture_git_stdout(repo, &["rev-list", "--parents", "-n", "1", rev]);
    let mut parts = line.split_ascii_whitespace();
    let _self_oid = parts.next().expect("commit oid present");
    parts.map(ToString::to_string).collect()
}

async fn wait_until<F>(timeout: Duration, step: Duration, mut predicate: F) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        if predicate() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(step).await;
    }
}

#[test]
fn wave_10c_a02_open_states_unborn_stage_unstage_root_commit_and_detached_branch() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // 1. Normal / Unborn / Detached 三种 HEAD 状态打开与允许动作校验
        let normal_repo = FixtureRepo::normal_repo(10_301);
        let (_normal_handle, normal_snap) = manager
            .open_repo_handle(normal_repo.path(), None)
            .await
            .expect("open normal repo");
        assert_eq!(normal_snap.head_kind, HeadKind::Normal);
        assert_eq!(normal_snap.head_branch.as_deref(), Some("main"));
        assert!(normal_snap.head_oid.is_some());
        assert_eq!(normal_snap.operation_kind, RepoOperationKind::None);
        assert!(normal_snap.allowed_actions.can_create_branch_at_head);
        assert!(!normal_snap.allowed_actions.has_staged_changes);
        assert!(!normal_snap.allowed_actions.can_commit);

        let unborn_repo = FixtureRepo::empty_unborn(10_302);
        isolate_local_commit_config(&unborn_repo);
        let (unborn_handle, unborn_snap) = manager
            .open_repo_handle(unborn_repo.path(), None)
            .await
            .expect("open unborn repo");
        assert_eq!(unborn_snap.head_kind, HeadKind::Unborn);
        assert_eq!(unborn_snap.head_branch.as_deref(), Some("main"));
        assert!(unborn_snap.head_oid.is_none());
        assert!(!unborn_snap.allowed_actions.can_create_branch_at_head);
        assert!(!unborn_snap.allowed_actions.can_commit);

        // Unborn 仓禁止原地建分支与 --amend 提交
        let unborn_branch_err = cli_writer::create_branch_at_head(
            &unborn_handle,
            CreateBranchAtHeadRequest::new("cannot-create", "op-a02-unborn-branch")
                .with_expected_versions(
                    Some(unborn_snap.state_version),
                    Some(unborn_snap.index_version),
                ),
            None,
        )
        .await
        .expect_err("create_branch_at_head on unborn repo must fail");
        assert_eq!(unborn_branch_err.code, AppErrorCode::InvalidInput);

        // 2. 空仓暂存 -> 撤销暂存（绝不改写或删除工作区字节）-> 幂等重复撤暂存 -> 首提（根提交无父）
        let first_bytes = b"first root commit payload\nline 2\n";
        let unselected_bytes = b"unselected untouched payload\r\nkeep exact bytes";
        unborn_repo
            .try_write_repo_file("first.txt", first_bytes)
            .expect("write first.txt");
        unborn_repo
            .try_write_repo_file("unselected.txt", unselected_bytes)
            .expect("write unselected.txt");

        let refreshed_unborn = unborn_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh unborn repo");
        assert!(refreshed_unborn.allowed_actions.can_stage);
        assert!(!refreshed_unborn.allowed_actions.can_unstage);

        let staged_snap = cli_writer::stage_paths(
            &unborn_handle,
            StagePathsRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                paths: vec!["first.txt".to_string()],
                operation_id: "op-a02-unborn-stage".to_string(),
                expected_state_version: refreshed_unborn.state_version,
                expected_index_version: refreshed_unborn.index_version,
            },
            None,
        )
        .await
        .expect("stage first.txt on unborn repo");
        assert_eq!(staged_snap.head_kind, HeadKind::Unborn);
        assert!(staged_snap.allowed_actions.has_staged_changes);
        assert!(staged_snap.allowed_actions.can_commit);
        assert!(staged_snap.allowed_actions.can_unstage);
        let first_staged = find_file(&staged_snap, "first.txt").expect("first.txt entry");
        assert_eq!(first_staged.index_status, FileChangeStatus::Added);
        assert_eq!(first_staged.worktree_status, FileChangeStatus::Unmodified);
        let unselected_entry =
            find_file(&staged_snap, "unselected.txt").expect("unselected.txt entry");
        assert_eq!(unselected_entry.index_status, FileChangeStatus::Untracked);
        assert_eq!(
            fs::read(unborn_repo.path().join("unselected.txt")).expect("read unselected.txt"),
            unselected_bytes
        );

        // Unborn 仓禁止 --amend 提交
        let unborn_amend_err = cli_writer::commit(
            &unborn_handle,
            CommitRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                subject: "invalid amend on unborn".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-a02-unborn-amend".to_string(),
                expected_state_version: staged_snap.state_version,
                expected_index_version: staged_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("amend commit on unborn repo must fail");
        assert_eq!(unborn_amend_err.code, AppErrorCode::InvalidInput);
        let after_amend_err_snap = unborn_handle.latest_snapshot();

        // 空仓撤暂存：走 `git rm --cached`，工作区文件必须保持原样字节不丢失
        let unstaged_snap = cli_writer::unstage_paths(
            &unborn_handle,
            UnstagePathsRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                paths: vec!["first.txt".to_string()],
                operation_id: "op-a02-unborn-unstage".to_string(),
                expected_state_version: after_amend_err_snap.state_version,
                expected_index_version: after_amend_err_snap.index_version,
            },
            None,
        )
        .await
        .expect("unstage first.txt on unborn repo");
        assert_eq!(unstaged_snap.head_kind, HeadKind::Unborn);
        assert!(!unstaged_snap.allowed_actions.has_staged_changes);
        assert!(!unstaged_snap.allowed_actions.can_commit);
        assert!(!unstaged_snap.allowed_actions.can_unstage);
        let first_unstaged = find_file(&unstaged_snap, "first.txt").expect("first.txt untracked");
        assert_eq!(first_unstaged.index_status, FileChangeStatus::Untracked);
        assert_eq!(first_unstaged.worktree_status, FileChangeStatus::Untracked);
        assert_eq!(
            fs::read(unborn_repo.path().join("first.txt")).expect("first.txt bytes preserved"),
            first_bytes
        );
        assert_eq!(
            fs::read(unborn_repo.path().join("unselected.txt"))
                .expect("unselected.txt bytes preserved"),
            unselected_bytes
        );

        // 重新暂存 `first.txt`，并对未暂存路径 `unselected.txt` 触发撤暂存验证 `--ignore-unmatch` 不删工作区文件
        let restaged_snap = cli_writer::stage_paths(
            &unborn_handle,
            StagePathsRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                paths: vec!["first.txt".to_string()],
                operation_id: "op-a02-unborn-restage".to_string(),
                expected_state_version: unstaged_snap.state_version,
                expected_index_version: unstaged_snap.index_version,
            },
            None,
        )
        .await
        .expect("restage first.txt");

        let noop_unstage_snap = cli_writer::unstage_paths(
            &unborn_handle,
            UnstagePathsRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                paths: vec!["unselected.txt".to_string()],
                operation_id: "op-a02-unborn-idempotent-unstage".to_string(),
                expected_state_version: restaged_snap.state_version,
                expected_index_version: restaged_snap.index_version,
            },
            None,
        )
        .await
        .expect("unstage untracked path on unborn repo must remain safe");
        assert_eq!(
            fs::read(unborn_repo.path().join("unselected.txt"))
                .expect("unselected.txt must remain intact after unstage"),
            unselected_bytes
        );

        // 空仓首提：产生根提交（零父提交），HEAD 从 Unborn 转为 Normal
        let root_commit = cli_writer::commit(
            &unborn_handle,
            CommitRequest {
                repo_id: unborn_handle.repo_id().to_string(),
                subject: "feat: initial root commit from turret".to_string(),
                body: "First commit created in unborn repository.".to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-a02-root-commit".to_string(),
                expected_state_version: noop_unstage_snap.state_version,
                expected_index_version: noop_unstage_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect("root commit on unborn repo should succeed");
        assert_eq!(root_commit.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(root_commit.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(
            root_commit.snapshot.head_oid.as_deref(),
            Some(root_commit.commit_oid.as_str())
        );
        assert!(commit_parents(&unborn_repo, "HEAD").is_empty());
        assert!(find_file(&root_commit.snapshot, "first.txt").is_none());
        assert_eq!(
            fs::read(unborn_repo.path().join("unselected.txt"))
                .expect("unselected.txt untouched after root commit"),
            unselected_bytes
        );

        // 3. 分离头打开并原地建分支：新分支指向原 HEAD OID 且 HEAD 必须保持 Detached
        let detached_repo = FixtureRepo::detached_head(10_303);
        let (detached_handle, detached_snap) = manager
            .open_repo_handle(detached_repo.path(), None)
            .await
            .expect("open detached repo");
        assert_eq!(detached_snap.head_kind, HeadKind::Detached);
        assert!(detached_snap.head_branch.is_none());
        let orig_detached_oid = detached_snap
            .head_oid
            .clone()
            .expect("detached HEAD must have valid OID");
        assert!(detached_snap.allowed_actions.can_create_branch_at_head);

        // 非法分支名拒绝校验
        let bad_branch_err = cli_writer::create_branch_at_head(
            &detached_handle,
            CreateBranchAtHeadRequest::new("-invalid-leading-dash", "op-a02-bad-branch"),
            None,
        )
        .await
        .expect_err("leading dash branch name must be rejected");
        assert_eq!(bad_branch_err.code, AppErrorCode::InvalidInput);

        let created = cli_writer::create_branch_at_head(
            &detached_handle,
            CreateBranchAtHeadRequest::new("rescue/detached-point", "op-a02-create-branch")
                .with_expected_versions(
                    Some(detached_snap.state_version),
                    Some(detached_snap.index_version),
                ),
            None,
        )
        .await
        .expect("create_branch_at_head on detached repo should succeed");
        assert_eq!(created.branch_name, "rescue/detached-point");
        assert_eq!(created.target_oid, orig_detached_oid);
        assert_eq!(created.snapshot.head_kind, HeadKind::Detached);
        assert!(created.snapshot.head_branch.is_none());
        assert_eq!(
            created.snapshot.head_oid.as_deref(),
            Some(orig_detached_oid.as_str())
        );

        let ref_oid = run_fixture_git_stdout(
            &detached_repo,
            &["rev-parse", "refs/heads/rescue/detached-point"],
        );
        assert_eq!(ref_oid.trim(), orig_detached_oid);
    });
}

#[test]
fn wave_10c_a03_conflict_lifecycle_merge_rebase_cherry_pick_revert() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // ==================== 1. Merge 冲突 ====================
        // 1a. 冲突探测 + 未解决 Continue 失败仍可继续 + Merge Skip 被拒 + 解决后 Continue 成功
        let merge_repo = FixtureRepo::merge_conflict(10_310);
        isolate_local_commit_config(&merge_repo);
        let pre_merge_head = run_fixture_git_stdout(&merge_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (merge_handle, merge_snap) = manager
            .open_repo_handle(merge_repo.path(), None)
            .await
            .expect("open merge conflict repo");
        assert_eq!(merge_snap.operation_kind, RepoOperationKind::Merging);
        assert_eq!(merge_snap.conflict_count, 2);
        assert_eq!(
            merge_snap.conflicted_paths,
            vec!["a_conflict.txt".to_string(), "z_conflict.txt".to_string()]
        );
        assert!(!merge_snap.allowed_actions.can_continue_operation);
        assert!(!merge_snap.allowed_actions.can_skip_operation);
        assert!(merge_snap.allowed_actions.can_abort_operation);
        assert!(!merge_snap.allowed_actions.can_commit);

        let unresolved_merge_err = cli_writer::execute_operation_exit(
            &merge_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-merge-unresolved")
                .with_expected_versions(
                    Some(merge_snap.state_version),
                    Some(merge_snap.index_version),
                ),
            None,
        )
        .await
        .expect_err("merge continue with unresolved conflicts must fail");
        assert_eq!(unresolved_merge_err.code, AppErrorCode::RepoConflict);
        let after_unresolved_merge = merge_handle.latest_snapshot();
        assert_eq!(
            after_unresolved_merge.operation_kind,
            RepoOperationKind::Merging
        );
        assert_eq!(after_unresolved_merge.conflict_count, 2);

        // Merge 绝不支持 Skip，必须返回结构化 InvalidInput 且保留现场
        let merge_skip_err = cli_writer::execute_operation_exit(
            &merge_handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-a03-merge-skip-forbidden")
                .with_expected_versions(
                    Some(after_unresolved_merge.state_version),
                    Some(after_unresolved_merge.index_version),
                ),
            None,
        )
        .await
        .expect_err("merge skip must be rejected");
        assert_eq!(merge_skip_err.code, AppErrorCode::InvalidInput);
        let after_skip_err = merge_handle.latest_snapshot();
        assert_eq!(after_skip_err.operation_kind, RepoOperationKind::Merging);
        assert_eq!(after_skip_err.conflict_count, 2);

        // 解决冲突文件并暂存，随后 Continue 完成合并提交（2 个父提交）
        merge_repo
            .try_write_repo_file("a_conflict.txt", b"resolved merge a\n")
            .expect("resolve a_conflict.txt");
        merge_repo
            .try_write_repo_file("z_conflict.txt", b"resolved merge z\n")
            .expect("resolve z_conflict.txt");
        let resolved_merge_stage = cli_writer::stage_paths(
            &merge_handle,
            StagePathsRequest {
                repo_id: merge_handle.repo_id().to_string(),
                paths: vec!["a_conflict.txt".to_string(), "z_conflict.txt".to_string()],
                operation_id: "op-a03-merge-stage-resolved".to_string(),
                expected_state_version: after_skip_err.state_version,
                expected_index_version: after_skip_err.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved merge conflicts");
        assert_eq!(
            resolved_merge_stage.operation_kind,
            RepoOperationKind::Merging
        );
        assert_eq!(resolved_merge_stage.conflict_count, 0);
        assert!(resolved_merge_stage.allowed_actions.can_continue_operation);

        let merge_done = cli_writer::execute_operation_exit(
            &merge_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-merge-continue")
                .with_expected_versions(
                    Some(resolved_merge_stage.state_version),
                    Some(resolved_merge_stage.index_version),
                ),
            None,
        )
        .await
        .expect("merge continue should succeed after resolving conflicts");
        assert_eq!(merge_done.operation_kind, RepoOperationKind::None);
        assert_eq!(merge_done.conflict_count, 0);
        assert_ne!(
            merge_done.head_oid.as_deref(),
            Some(pre_merge_head.as_str())
        );
        assert_eq!(commit_parents(&merge_repo, "HEAD").len(), 2);

        // 1b. Merge Abort 恢复
        let merge_abort_repo = FixtureRepo::merge_conflict(10_311);
        let merge_abort_head = run_fixture_git_stdout(&merge_abort_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (merge_abort_handle, merge_abort_snap) = manager
            .open_repo_handle(merge_abort_repo.path(), None)
            .await
            .expect("open merge abort repo");
        assert!(merge_abort_handle.git_dir().join("MERGE_HEAD").is_file());
        let merge_aborted = cli_writer::execute_operation_exit(
            &merge_abort_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-a03-merge-abort")
                .with_expected_versions(
                    Some(merge_abort_snap.state_version),
                    Some(merge_abort_snap.index_version),
                ),
            None,
        )
        .await
        .expect("merge abort should succeed");
        assert_eq!(merge_aborted.operation_kind, RepoOperationKind::None);
        assert_eq!(merge_aborted.conflict_count, 0);
        assert_eq!(
            merge_aborted.head_oid.as_deref(),
            Some(merge_abort_head.as_str())
        );
        assert!(!merge_abort_handle.git_dir().join("MERGE_HEAD").exists());
        let restored_a =
            fs::read_to_string(merge_abort_repo.path().join("a_conflict.txt")).expect("read a");
        assert!(restored_a.contains("main a"));

        // ==================== 2. Rebase 冲突 ====================
        // 2a. 进度探测 + 未解决 Continue 失败仍可继续 + 解决后 Continue 成功
        let rebase_repo = FixtureRepo::rebase_conflict(10_312);
        isolate_local_commit_config(&rebase_repo);
        let (rebase_handle, rebase_snap) = manager
            .open_repo_handle(rebase_repo.path(), None)
            .await
            .expect("open rebase conflict repo");
        assert_eq!(rebase_snap.operation_kind, RepoOperationKind::Rebasing);
        assert_eq!(rebase_snap.operation_step, Some(2));
        assert_eq!(rebase_snap.operation_total, Some(2));
        assert_eq!(rebase_snap.conflict_count, 1);
        assert_eq!(
            rebase_snap.conflicted_paths,
            vec!["conflict.txt".to_string()]
        );
        assert!(!rebase_snap.allowed_actions.can_continue_operation);
        assert!(rebase_snap.allowed_actions.can_skip_operation);
        assert!(rebase_snap.allowed_actions.can_abort_operation);

        let unresolved_rebase_err = cli_writer::execute_operation_exit(
            &rebase_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-rebase-unresolved")
                .with_expected_versions(
                    Some(rebase_snap.state_version),
                    Some(rebase_snap.index_version),
                ),
            None,
        )
        .await
        .expect_err("rebase continue with unresolved conflict must fail");
        assert_eq!(unresolved_rebase_err.code, AppErrorCode::RepoConflict);
        let after_unresolved_rebase = rebase_handle.latest_snapshot();
        assert_eq!(
            after_unresolved_rebase.operation_kind,
            RepoOperationKind::Rebasing
        );
        assert_eq!(after_unresolved_rebase.conflict_count, 1);

        rebase_repo
            .try_write_repo_file("conflict.txt", b"resolved rebase content\n")
            .expect("resolve rebase conflict.txt");
        let staged_rebase = cli_writer::stage_paths(
            &rebase_handle,
            StagePathsRequest {
                repo_id: rebase_handle.repo_id().to_string(),
                paths: vec!["conflict.txt".to_string()],
                operation_id: "op-a03-rebase-stage-resolved".to_string(),
                expected_state_version: after_unresolved_rebase.state_version,
                expected_index_version: after_unresolved_rebase.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved rebase file");
        assert!(staged_rebase.allowed_actions.can_continue_operation);

        let rebase_done = cli_writer::execute_operation_exit(
            &rebase_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-rebase-continue")
                .with_expected_versions(
                    Some(staged_rebase.state_version),
                    Some(staged_rebase.index_version),
                ),
            None,
        )
        .await
        .expect("rebase continue should succeed");
        assert_eq!(rebase_done.operation_kind, RepoOperationKind::None);
        assert_eq!(rebase_done.conflict_count, 0);
        assert_eq!(rebase_done.head_kind, HeadKind::Normal);
        assert_eq!(rebase_done.head_branch.as_deref(), Some("topic"));
        assert_eq!(
            fs::read_to_string(rebase_repo.path().join("conflict.txt")).expect("read conflict.txt"),
            "resolved rebase content\n"
        );
        assert!(rebase_repo.path().join("topic_step1.txt").is_file());

        // 2b. Rebase Skip 合法
        let rebase_skip_repo = FixtureRepo::rebase_conflict(10_313);
        isolate_local_commit_config(&rebase_skip_repo);
        let (rebase_skip_handle, rebase_skip_snap) = manager
            .open_repo_handle(rebase_skip_repo.path(), None)
            .await
            .expect("open rebase skip repo");
        assert!(rebase_skip_snap.allowed_actions.can_skip_operation);
        let rebase_skipped = cli_writer::execute_operation_exit(
            &rebase_skip_handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-a03-rebase-skip")
                .with_expected_versions(
                    Some(rebase_skip_snap.state_version),
                    Some(rebase_skip_snap.index_version),
                ),
            None,
        )
        .await
        .expect("rebase skip should succeed");
        assert_eq!(rebase_skipped.operation_kind, RepoOperationKind::None);
        assert_eq!(rebase_skipped.conflict_count, 0);
        assert_eq!(rebase_skipped.head_branch.as_deref(), Some("topic"));
        let skipped_conflict_text =
            fs::read_to_string(rebase_skip_repo.path().join("conflict.txt"))
                .expect("read conflict");
        assert!(skipped_conflict_text.contains("main line"));
        assert!(rebase_skip_repo.path().join("topic_step1.txt").is_file());

        // 2c. Rebase Abort 恢复
        let rebase_abort_repo = FixtureRepo::rebase_conflict(10_314);
        let (rebase_abort_handle, rebase_abort_snap) = manager
            .open_repo_handle(rebase_abort_repo.path(), None)
            .await
            .expect("open rebase abort repo");
        let rebase_aborted = cli_writer::execute_operation_exit(
            &rebase_abort_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-a03-rebase-abort")
                .with_expected_versions(
                    Some(rebase_abort_snap.state_version),
                    Some(rebase_abort_snap.index_version),
                ),
            None,
        )
        .await
        .expect("rebase abort should succeed");
        assert_eq!(rebase_aborted.operation_kind, RepoOperationKind::None);
        assert_eq!(rebase_aborted.conflict_count, 0);
        assert_eq!(rebase_aborted.head_branch.as_deref(), Some("topic"));
        let aborted_rebase_text = fs::read_to_string(rebase_abort_repo.path().join("conflict.txt"))
            .expect("read conflict after rebase abort");
        assert!(aborted_rebase_text.contains("topic line"));

        // ==================== 3. Cherry-pick 冲突 ====================
        // 3a. 探测 + 未解决 Continue 失败仍可继续 + 解决后 Continue 成功
        let cp_repo = FixtureRepo::cherry_pick_conflict(10_315);
        isolate_local_commit_config(&cp_repo);
        let cp_before_head = run_fixture_git_stdout(&cp_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (cp_handle, cp_snap) = manager
            .open_repo_handle(cp_repo.path(), None)
            .await
            .expect("open cherry-pick conflict repo");
        assert_eq!(cp_snap.operation_kind, RepoOperationKind::CherryPicking);
        assert_eq!(cp_snap.conflict_count, 1);
        assert_eq!(cp_snap.conflicted_paths, vec!["conflict.txt".to_string()]);
        assert!(!cp_snap.allowed_actions.can_continue_operation);
        assert!(cp_snap.allowed_actions.can_skip_operation);
        assert!(cp_snap.allowed_actions.can_abort_operation);

        let cp_unresolved_err = cli_writer::execute_operation_exit(
            &cp_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-cp-unresolved")
                .with_expected_versions(Some(cp_snap.state_version), Some(cp_snap.index_version)),
            None,
        )
        .await
        .expect_err("cherry-pick continue with unresolved conflict must fail");
        assert_eq!(cp_unresolved_err.code, AppErrorCode::RepoConflict);
        let cp_after_unresolved = cp_handle.latest_snapshot();
        assert_eq!(
            cp_after_unresolved.operation_kind,
            RepoOperationKind::CherryPicking
        );
        assert_eq!(cp_after_unresolved.conflict_count, 1);

        cp_repo
            .try_write_repo_file("conflict.txt", b"resolved cherry-pick content\n")
            .expect("resolve cherry-pick conflict.txt");
        let cp_staged = cli_writer::stage_paths(
            &cp_handle,
            StagePathsRequest {
                repo_id: cp_handle.repo_id().to_string(),
                paths: vec!["conflict.txt".to_string()],
                operation_id: "op-a03-cp-stage-resolved".to_string(),
                expected_state_version: cp_after_unresolved.state_version,
                expected_index_version: cp_after_unresolved.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved cherry-pick file");
        assert!(cp_staged.allowed_actions.can_continue_operation);

        let cp_done = cli_writer::execute_operation_exit(
            &cp_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-cp-continue")
                .with_expected_versions(
                    Some(cp_staged.state_version),
                    Some(cp_staged.index_version),
                ),
            None,
        )
        .await
        .expect("cherry-pick continue should succeed");
        assert_eq!(cp_done.operation_kind, RepoOperationKind::None);
        assert_eq!(cp_done.conflict_count, 0);
        assert_ne!(cp_done.head_oid.as_deref(), Some(cp_before_head.as_str()));

        // 3b. Cherry-pick Skip 合法
        let cp_skip_repo = FixtureRepo::cherry_pick_conflict(10_316);
        isolate_local_commit_config(&cp_skip_repo);
        let cp_skip_head = run_fixture_git_stdout(&cp_skip_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (cp_skip_handle, cp_skip_snap) = manager
            .open_repo_handle(cp_skip_repo.path(), None)
            .await
            .expect("open cherry-pick skip repo");
        let cp_skipped = cli_writer::execute_operation_exit(
            &cp_skip_handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-a03-cp-skip")
                .with_expected_versions(
                    Some(cp_skip_snap.state_version),
                    Some(cp_skip_snap.index_version),
                ),
            None,
        )
        .await
        .expect("cherry-pick skip should succeed");
        assert_eq!(cp_skipped.operation_kind, RepoOperationKind::None);
        assert_eq!(cp_skipped.conflict_count, 0);
        assert_eq!(cp_skipped.head_oid.as_deref(), Some(cp_skip_head.as_str()));

        // 3c. Cherry-pick Abort 恢复
        let cp_abort_repo = FixtureRepo::cherry_pick_conflict(10_317);
        let cp_abort_head = run_fixture_git_stdout(&cp_abort_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (cp_abort_handle, cp_abort_snap) = manager
            .open_repo_handle(cp_abort_repo.path(), None)
            .await
            .expect("open cherry-pick abort repo");
        let cp_aborted = cli_writer::execute_operation_exit(
            &cp_abort_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-a03-cp-abort")
                .with_expected_versions(
                    Some(cp_abort_snap.state_version),
                    Some(cp_abort_snap.index_version),
                ),
            None,
        )
        .await
        .expect("cherry-pick abort should succeed");
        assert_eq!(cp_aborted.operation_kind, RepoOperationKind::None);
        assert_eq!(cp_aborted.conflict_count, 0);
        assert_eq!(cp_aborted.head_oid.as_deref(), Some(cp_abort_head.as_str()));
        assert!(!cp_abort_handle.git_dir().join("CHERRY_PICK_HEAD").exists());

        // ==================== 4. Revert 冲突 ====================
        // 4a. 探测 + 未解决 Continue 失败仍可继续 + 解决后 Continue 成功
        let rev_repo = FixtureRepo::revert_conflict(10_318);
        isolate_local_commit_config(&rev_repo);
        let rev_before_head = run_fixture_git_stdout(&rev_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (rev_handle, rev_snap) = manager
            .open_repo_handle(rev_repo.path(), None)
            .await
            .expect("open revert conflict repo");
        assert_eq!(rev_snap.operation_kind, RepoOperationKind::Reverting);
        assert_eq!(rev_snap.conflict_count, 1);
        assert_eq!(rev_snap.conflicted_paths, vec!["conflict.txt".to_string()]);
        assert!(!rev_snap.allowed_actions.can_continue_operation);
        assert!(rev_snap.allowed_actions.can_skip_operation);
        assert!(rev_snap.allowed_actions.can_abort_operation);

        let rev_unresolved_err = cli_writer::execute_operation_exit(
            &rev_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-rev-unresolved")
                .with_expected_versions(Some(rev_snap.state_version), Some(rev_snap.index_version)),
            None,
        )
        .await
        .expect_err("revert continue with unresolved conflict must fail");
        assert_eq!(rev_unresolved_err.code, AppErrorCode::RepoConflict);
        let rev_after_unresolved = rev_handle.latest_snapshot();
        assert_eq!(
            rev_after_unresolved.operation_kind,
            RepoOperationKind::Reverting
        );
        assert_eq!(rev_after_unresolved.conflict_count, 1);

        rev_repo
            .try_write_repo_file("conflict.txt", b"head\nresolved revert\ntail\n")
            .expect("resolve revert conflict.txt");
        let rev_staged = cli_writer::stage_paths(
            &rev_handle,
            StagePathsRequest {
                repo_id: rev_handle.repo_id().to_string(),
                paths: vec!["conflict.txt".to_string()],
                operation_id: "op-a03-rev-stage-resolved".to_string(),
                expected_state_version: rev_after_unresolved.state_version,
                expected_index_version: rev_after_unresolved.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved revert file");
        assert!(rev_staged.allowed_actions.can_continue_operation);

        let rev_done = cli_writer::execute_operation_exit(
            &rev_handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-a03-rev-continue")
                .with_expected_versions(
                    Some(rev_staged.state_version),
                    Some(rev_staged.index_version),
                ),
            None,
        )
        .await
        .expect("revert continue should succeed");
        assert_eq!(rev_done.operation_kind, RepoOperationKind::None);
        assert_eq!(rev_done.conflict_count, 0);
        assert_ne!(rev_done.head_oid.as_deref(), Some(rev_before_head.as_str()));

        // 4b. Revert Skip 合法
        let rev_skip_repo = FixtureRepo::revert_conflict(10_319);
        isolate_local_commit_config(&rev_skip_repo);
        let rev_skip_head = run_fixture_git_stdout(&rev_skip_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (rev_skip_handle, rev_skip_snap) = manager
            .open_repo_handle(rev_skip_repo.path(), None)
            .await
            .expect("open revert skip repo");
        let rev_skipped = cli_writer::execute_operation_exit(
            &rev_skip_handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-a03-rev-skip")
                .with_expected_versions(
                    Some(rev_skip_snap.state_version),
                    Some(rev_skip_snap.index_version),
                ),
            None,
        )
        .await
        .expect("revert skip should succeed");
        assert_eq!(rev_skipped.operation_kind, RepoOperationKind::None);
        assert_eq!(rev_skipped.conflict_count, 0);
        assert_eq!(
            rev_skipped.head_oid.as_deref(),
            Some(rev_skip_head.as_str())
        );

        // 4c. Revert Abort 恢复
        let rev_abort_repo = FixtureRepo::revert_conflict(10_320);
        let rev_abort_head = run_fixture_git_stdout(&rev_abort_repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let (rev_abort_handle, rev_abort_snap) = manager
            .open_repo_handle(rev_abort_repo.path(), None)
            .await
            .expect("open revert abort repo");
        let rev_aborted = cli_writer::execute_operation_exit(
            &rev_abort_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-a03-rev-abort")
                .with_expected_versions(
                    Some(rev_abort_snap.state_version),
                    Some(rev_abort_snap.index_version),
                ),
            None,
        )
        .await
        .expect("revert abort should succeed");
        assert_eq!(rev_aborted.operation_kind, RepoOperationKind::None);
        assert_eq!(rev_aborted.conflict_count, 0);
        assert_eq!(
            rev_aborted.head_oid.as_deref(),
            Some(rev_abort_head.as_str())
        );
        assert!(!rev_abort_handle.git_dir().join("REVERT_HEAD").exists());
    });
}

#[test]
fn wave_10c_a04_a06_a09_lock_unselected_bytes_full_message_hooks_and_ipc() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // ==================== 1. a04: 外部 index.lock 保护与未选文件字节不变 + a06: 长标题多段正文不截断 ====================
        let repo = FixtureRepo::normal_repo(10_330);
        isolate_local_commit_config(&repo);

        let selected_bytes = b"selected change payload for wave 10c\n";
        let unselected_crlf = b"keep crlf\r\nsecond line\r\nno trailing newline";
        let unselected_bin: &[u8] = &[0x00, 0x89, 0x50, 0x4e, 0x47, 0xfe, 0xed, 0xfa, 0xce];
        let unselected_tracked_mod = b"// tracked but unselected modification\nfn untouched() {}\n";

        repo.try_write_repo_file("selected.txt", selected_bytes)
            .expect("write selected.txt");
        repo.try_write_repo_file("unselected_crlf.txt", unselected_crlf)
            .expect("write unselected_crlf.txt");
        repo.try_write_repo_file("unselected_bin.dat", unselected_bin)
            .expect("write unselected_bin.dat");
        repo.try_write_repo_file("src/main.rs", unselected_tracked_mod)
            .expect("modify src/main.rs without staging");

        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open a04/a06 repo");

        // 写前制造外部 index.lock，验证写操作返回 ExternalLock 且原样保留锁文件绝不删除
        let lock_path = handle.git_dir().join("index.lock");
        let lock_sentinel = b"external-git-lock-holder-wave-10c\n";
        fs::write(&lock_path, lock_sentinel).expect("create external index.lock");

        let lock_stage_err = cli_writer::stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["selected.txt".to_string()],
                operation_id: "op-a04-locked-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("stage_paths must fail with ExternalLock when index.lock exists");
        assert_eq!(lock_stage_err.code, AppErrorCode::ExternalLock);
        assert!(lock_stage_err.retryable);
        assert_eq!(
            fs::read(&lock_path).expect("index.lock must remain untouched after stage_paths"),
            lock_sentinel
        );

        let lock_branch_err = cli_writer::create_branch_at_head(
            &handle,
            CreateBranchAtHeadRequest::new("locked-branch", "op-a04-locked-branch")
                .with_expected_versions(Some(snap0.state_version), Some(snap0.index_version)),
            None,
        )
        .await
        .expect_err("create_branch_at_head must fail with ExternalLock when index.lock exists");
        assert_eq!(lock_branch_err.code, AppErrorCode::ExternalLock);
        assert_eq!(
            fs::read(&lock_path).expect("index.lock must remain untouched after create_branch"),
            lock_sentinel
        );

        // 释放锁后重试暂存 -> 撤暂存 -> 再暂存成功，同时验证所有未选文件字节逐字节不变
        fs::remove_file(&lock_path).expect("remove external index.lock");

        let snap1 = cli_writer::stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["selected.txt".to_string()],
                operation_id: "op-a04-retry-stage".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("stage_paths should succeed after removing index.lock");
        assert!(snap1.state_version > snap0.state_version);
        assert!(snap1.index_version > snap0.index_version);
        assert_eq!(
            fs::read(repo.path().join("unselected_crlf.txt")).expect("read unselected_crlf"),
            unselected_crlf
        );
        assert_eq!(
            fs::read(repo.path().join("unselected_bin.dat")).expect("read unselected_bin"),
            unselected_bin
        );
        assert_eq!(
            fs::read(repo.path().join("src/main.rs")).expect("read src/main.rs"),
            unselected_tracked_mod
        );

        let snap2 = cli_writer::unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["selected.txt".to_string()],
                operation_id: "op-a04-unstage".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("unstage_paths should succeed");
        assert!(!snap2.allowed_actions.has_staged_changes);
        assert_eq!(
            fs::read(repo.path().join("selected.txt")).expect("selected.txt bytes unchanged"),
            selected_bytes
        );

        let snap3 = cli_writer::stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["selected.txt".to_string()],
                operation_id: "op-a04-restage".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect("restage selected.txt");

        // 路径安全防穿越与 .git 元数据拒绝
        for illegal in ["../escape.txt", ".git/HEAD", ".git/index"] {
            let bad_path_err = cli_writer::stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec![illegal.to_string()],
                    operation_id: "op-a04-illegal-path".to_string(),
                    expected_state_version: snap3.state_version,
                    expected_index_version: snap3.index_version,
                },
                None,
            )
            .await
            .expect_err("illegal path must be rejected");
            assert_eq!(bad_path_err.code, AppErrorCode::InvalidInput);
        }

        // a06: 超长标题（>120 字符，远超 50 字符软限制）+ 3 段超长正文（>100 字符，远超 72 字符软限制）完整保留绝不截断
        let long_subject = concat!(
            "feat(working-copy): preserve complete subject lines beyond fifty characters ",
            "without silent truncation or wrapping across all platforms [wave-10c-a06-subject-tail]"
        );
        assert!(long_subject.chars().count() > 120);

        let long_body = concat!(
            "Paragraph 1 explains why Turret keeps every character intact even when a single line ",
            "exceeds seventy-two characters by a wide margin [para-1-marker].\n\n",
            "Paragraph 2 includes Chinese text 中文多段提交说明与完整保留验证 ",
            "and additional details that must never be folded or dropped [para-2-marker].\n\n",
            "Paragraph 3 ends with explicit verification trailers:\n",
            "Acceptance: a04, a06, a09 [para-3-tail]"
        );

        let long_commit = cli_writer::commit(
            &handle,
            CommitRequest {
                repo_id: handle.repo_id().to_string(),
                subject: long_subject.to_string(),
                body: long_body.to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-a06-long-message-commit".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
            None,
            None,
        )
        .await
        .expect("commit with long subject and multi-paragraph body should succeed");
        assert!(long_commit.skipped_hooks.is_empty());
        assert!(long_commit.skipped_hooks_note.is_none());

        let stored_message = run_fixture_git_stdout(&repo, &["log", "-1", "--format=%B", "HEAD"]);
        let normalized_stored = stored_message.replace("\r\n", "\n");
        assert!(normalized_stored.contains(long_subject));
        assert!(normalized_stored.contains("[para-1-marker]"));
        assert!(normalized_stored.contains("[para-2-marker]"));
        assert!(normalized_stored.contains("中文多段提交说明与完整保留验证"));
        assert!(normalized_stored.contains("[para-3-tail]"));
        assert_eq!(
            normalized_stored.trim_end_matches('\n'),
            format!("{long_subject}\n\n{long_body}")
        );

        // 提交后未选文件逐字节不变
        assert_eq!(
            fs::read(repo.path().join("unselected_crlf.txt")).expect("read unselected_crlf after"),
            unselected_crlf
        );
        assert_eq!(
            fs::read(repo.path().join("unselected_bin.dat")).expect("read unselected_bin after"),
            unselected_bin
        );
        assert_eq!(
            fs::read(repo.path().join("src/main.rs")).expect("read src/main.rs after"),
            unselected_tracked_mod
        );

        // ==================== 2. a09: pre-commit 改 Index 后拒绝重扫暴露新 Index ====================
        let pre_commit_repo =
            FixtureRepo::with_hook(10_331, FixtureHookKind::PreCommitModifyIndexAndReject);
        isolate_local_commit_config(&pre_commit_repo);
        let (pre_handle, pre_snap) = manager
            .open_repo_handle(pre_commit_repo.path(), None)
            .await
            .expect("open pre-commit hook repo");
        let pre_head_before = pre_snap.head_oid.clone();
        assert!(find_file(&pre_snap, "hook_generated.txt").is_none());

        let captured_pre_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_capture = Arc::clone(&captured_pre_lines);
        let pre_sink: HookOutputSink = Arc::new(move |line: &str| {
            sink_capture
                .lock()
                .expect("lock sink capture")
                .push(line.to_string());
        });

        let pre_err = cli_writer::commit(
            &pre_handle,
            CommitRequest {
                repo_id: pre_handle.repo_id().to_string(),
                subject: "feat: trigger pre-commit modify index and reject".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-a09-pre-commit-reject".to_string(),
                expected_state_version: pre_snap.state_version,
                expected_index_version: pre_snap.index_version,
            },
            Some(pre_sink),
            None,
        )
        .await
        .expect_err("pre-commit hook must reject commit");
        assert_eq!(pre_err.code, AppErrorCode::HookFailed);
        assert_eq!(
            pre_err.latest_state_version,
            Some(pre_snap.state_version + 1)
        );
        assert_eq!(
            pre_err.latest_index_version,
            Some(pre_snap.index_version + 1)
        );

        // 失败终态强制重扫必须立即暴露 pre-commit 修改后的新 Index（hook_generated.txt 已暂存）
        let post_pre_snap = pre_handle.latest_snapshot();
        assert_eq!(post_pre_snap.head_oid, pre_head_before);
        assert_eq!(post_pre_snap.state_version, pre_snap.state_version + 1);
        assert_eq!(post_pre_snap.index_version, pre_snap.index_version + 1);
        let hook_gen_entry = find_file(&post_pre_snap, "hook_generated.txt")
            .expect("rescan after pre-commit failure must expose hook_generated.txt");
        assert_eq!(hook_gen_entry.index_status, FileChangeStatus::Added);
        {
            let pre_lines = captured_pre_lines.lock().expect("read captured lines");
            assert!(
                pre_lines
                    .iter()
                    .any(|line| line.contains("pre-commit hook rejected")),
                "expected hook sink to capture pre-commit rejection line, got: {pre_lines:?}"
            );
        }

        // ==================== 3. a09: commit-msg 拒绝与 --no-verify 开关对比 + 不可跳过错误仍呈现 ====================
        let msg_hook_repo = FixtureRepo::with_hook(10_332, FixtureHookKind::CommitMsgReject);
        isolate_local_commit_config(&msg_hook_repo);
        let (msg_handle, msg_snap) = manager
            .open_repo_handle(msg_hook_repo.path(), None)
            .await
            .expect("open commit-msg hook repo");
        let msg_head_before = msg_snap.head_oid.clone();

        let captured_msg_lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let msg_sink_buf = Arc::clone(&captured_msg_lines);
        let msg_sink: HookOutputSink = Arc::new(move |line: &str| {
            msg_sink_buf
                .lock()
                .expect("lock msg sink")
                .push(line.to_string());
        });

        let msg_reject_err = cli_writer::commit(
            &msg_handle,
            CommitRequest {
                repo_id: msg_handle.repo_id().to_string(),
                subject: "fix: rejected by commit-msg hook".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-a09-commit-msg-reject".to_string(),
                expected_state_version: msg_snap.state_version,
                expected_index_version: msg_snap.index_version,
            },
            Some(msg_sink),
            None,
        )
        .await
        .expect_err("commit-msg hook must reject when no_verify=false");
        assert_eq!(msg_reject_err.code, AppErrorCode::HookFailed);
        assert_eq!(msg_handle.latest_snapshot().head_oid, msg_head_before);
        {
            let msg_lines = captured_msg_lines.lock().expect("read msg sink lines");
            assert!(
                msg_lines
                    .iter()
                    .any(|line| line.contains("commit-msg hook rejected")),
                "expected hook sink to capture commit-msg rejection line, got: {msg_lines:?}"
            );
        }

        // 开启 --no-verify 绕过 commit-msg 后提交成功，并如实返回跳过范围说明
        let retry_state = msg_reject_err
            .latest_state_version
            .expect("hook failure carries latest_state_version");
        let retry_index = msg_reject_err
            .latest_index_version
            .expect("hook failure carries latest_index_version");
        let no_verify_ok = cli_writer::commit(
            &msg_handle,
            CommitRequest {
                repo_id: msg_handle.repo_id().to_string(),
                subject: "fix: commit bypassing pre-commit and commit-msg".to_string(),
                body: String::new(),
                amend: false,
                no_verify: true,
                operation_id: "op-a09-no-verify-bypass".to_string(),
                expected_state_version: retry_state,
                expected_index_version: retry_index,
            },
            None,
            None,
        )
        .await
        .expect("commit with no_verify=true should bypass commit-msg hook");
        assert_ne!(no_verify_ok.snapshot.head_oid, msg_head_before);
        assert_eq!(
            no_verify_ok.skipped_hooks,
            vec!["pre-commit".to_string(), "commit-msg".to_string()]
        );
        let skip_note = no_verify_ok
            .skipped_hooks_note
            .as_deref()
            .expect("no_verify must provide skipped_hooks_note");
        assert!(skip_note.contains("pre-commit"));
        assert!(skip_note.contains("commit-msg"));

        // 不可跳过错误 1：即使 no_verify=true，GPG 签名失败仍必须如实返回 GitCliFailed（绝不吞掉）
        msg_hook_repo
            .try_write_repo_file("unskippable_sign.txt", b"needs signing failure\n")
            .expect("write unskippable_sign.txt");
        let snap_before_sign = msg_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh before sign test");
        let snap_staged_sign = cli_writer::stage_paths(
            &msg_handle,
            StagePathsRequest {
                repo_id: msg_handle.repo_id().to_string(),
                paths: vec!["unskippable_sign.txt".to_string()],
                operation_id: "op-a09-stage-sign".to_string(),
                expected_state_version: snap_before_sign.state_version,
                expected_index_version: snap_before_sign.index_version,
            },
            None,
        )
        .await
        .expect("stage unskippable_sign.txt");

        run_fixture_git_ok(
            &msg_hook_repo,
            &["config", "--local", "commit.gpgsign", "true"],
        );
        run_fixture_git_ok(
            &msg_hook_repo,
            &[
                "config",
                "--local",
                "gpg.program",
                "nonexistent-turret-gpg-binary-404",
            ],
        );

        let sign_fail_err = cli_writer::commit(
            &msg_handle,
            CommitRequest {
                repo_id: msg_handle.repo_id().to_string(),
                subject: "chore: must still fail on gpg signing with --no-verify".to_string(),
                body: String::new(),
                amend: false,
                no_verify: true,
                operation_id: "op-a09-unskippable-gpg".to_string(),
                expected_state_version: snap_staged_sign.state_version,
                expected_index_version: snap_staged_sign.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("gpg signing error must NOT be skipped by --no-verify");
        assert_eq!(sign_fail_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            msg_handle.latest_snapshot().head_oid,
            snap_staged_sign.head_oid
        );

        // 不可跳过错误 2：即使 no_verify=true，外部 index.lock 仍返回 ExternalLock 且不删除锁文件
        run_fixture_git_ok(
            &msg_hook_repo,
            &["config", "--local", "commit.gpgsign", "false"],
        );
        let msg_lock = msg_handle.git_dir().join("index.lock");
        let msg_lock_bytes = b"lock-unskippable-even-with-no-verify\n";
        fs::write(&msg_lock, msg_lock_bytes).expect("create msg_hook index.lock");
        let cur_snap = msg_handle.latest_snapshot();
        let locked_no_verify_err = cli_writer::commit(
            &msg_handle,
            CommitRequest {
                repo_id: msg_handle.repo_id().to_string(),
                subject: "chore: locked even with --no-verify".to_string(),
                body: String::new(),
                amend: false,
                no_verify: true,
                operation_id: "op-a09-unskippable-lock".to_string(),
                expected_state_version: cur_snap.state_version,
                expected_index_version: cur_snap.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("index.lock must NOT be skipped by --no-verify");
        assert_eq!(locked_no_verify_err.code, AppErrorCode::ExternalLock);
        assert_eq!(
            fs::read(&msg_lock).expect("lock file must remain after no_verify commit attempt"),
            msg_lock_bytes
        );
        fs::remove_file(&msg_lock).expect("cleanup msg_lock");

        // ==================== 4. 10C.1 IPC 命令端到端接通验证（repo_stage_paths / repo_unstage_paths / repo_commit） ====================
        let ipc_repo = FixtureRepo::normal_repo(10_333);
        ipc_repo
            .try_write_repo_file("ipc_change.txt", b"staged via tauri ipc command\n")
            .expect("write ipc_change.txt");
        let ipc_open = commands::repo_open(ipc_repo.path().to_string_lossy().into_owned())
            .await
            .expect("commands::repo_open should succeed");

        let ipc_staged = commands::repo_stage_paths(StagePathsRequest {
            repo_id: ipc_open.repo_id.clone(),
            paths: vec!["ipc_change.txt".to_string()],
            operation_id: "op-ipc-stage".to_string(),
            expected_state_version: ipc_open.state_version,
            expected_index_version: ipc_open.index_version,
        })
        .await
        .expect("commands::repo_stage_paths should succeed");
        assert!(ipc_staged.allowed_actions.has_staged_changes);
        assert_eq!(
            find_file(&ipc_staged, "ipc_change.txt")
                .expect("ipc_change.txt staged")
                .index_status,
            FileChangeStatus::Added
        );

        let smoke_unstaged_val = dispatch_ipc_smoke(
            "repo_unstage_paths",
            serde_json::json!({
                "request": UnstagePathsRequest {
                    repo_id: ipc_open.repo_id.clone(),
                    paths: vec!["ipc_change.txt".to_string()],
                    operation_id: "op-ipc-unstage".to_string(),
                    expected_state_version: ipc_staged.state_version,
                    expected_index_version: ipc_staged.index_version,
                }
            }),
            None,
        )
        .await
        .expect("dispatch_ipc_smoke repo_unstage_paths should succeed");
        let ipc_unstaged: RepoSnapshot =
            serde_json::from_value(smoke_unstaged_val).expect("decode unstaged snapshot");
        assert!(!ipc_unstaged.allowed_actions.has_staged_changes);

        let commit_err = commands::repo_commit(CommitRequest {
            repo_id: ipc_open.repo_id.clone(),
            subject: "empty staged check".to_string(),
            body: String::new(),
            amend: false,
            no_verify: false,
            operation_id: "op-ipc-commit-empty".to_string(),
            expected_state_version: ipc_unstaged.state_version,
            expected_index_version: ipc_unstaged.index_version,
        })
        .await
        .expect_err("commands::repo_commit without staged changes must fail");
        assert_eq!(commit_err.code, AppErrorCode::InvalidInput);

        assert!(RepoManager::shared().close_repo(&ipc_open.repo_id));
    });
}

#[test]
fn wave_10c_a05_repo_watcher_allowlist_objects_noise_tracked_ignored_focus_and_manual() {
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());

        // ==================== 1. 定向路径分类与 HEAD / index / packed-refs / refs / 流程标记真实监听 ====================
        let meta_repo = FixtureRepo::normal_repo(10_340);
        let (meta_handle, _) = manager
            .open_repo_handle(meta_repo.path(), None)
            .await
            .expect("open meta watch repo");

        let wt = meta_handle.worktree_root();
        let git_dir = meta_handle.git_dir();
        let common_dir = meta_handle.common_dir();
        for watched_rel in [
            "HEAD",
            "index",
            "packed-refs",
            "refs/heads/main",
            "MERGE_HEAD",
            "REBASE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-merge/msgnum",
            "rebase-apply/next",
            "sequencer/todo",
        ] {
            assert_eq!(
                classify_watched_path(wt, git_dir, common_dir, &git_dir.join(watched_rel)),
                WatchedPathClass::GitMetadata,
                "expected GitMetadata for {watched_rel}"
            );
        }
        for obj_rel in [
            "objects",
            "objects/ab/cdef0123456789",
            "objects/pack/pack-0001.pack",
        ] {
            assert_eq!(
                classify_watched_path(wt, git_dir, common_dir, &git_dir.join(obj_rel)),
                WatchedPathClass::IgnoredObjects,
                "expected IgnoredObjects for {obj_rel}"
            );
        }

        let fast_cfg = WatchConfig {
            poll_interval: Duration::from_millis(25),
            debounce_window: Duration::from_millis(25),
            max_debounce_wait: Duration::from_millis(120),
            storm_coalesce_threshold: 16,
        };
        let meta_watcher =
            RepoWatcher::start(Arc::clone(&meta_handle), fast_cfg.clone()).expect("start watcher");
        assert!(meta_watcher.is_running());

        // 1a. 外部修改 index（git add）触发刷新
        meta_repo
            .try_write_repo_file("watch_index.txt", b"watch index payload\n")
            .expect("write watch_index.txt");
        run_fixture_git_ok(&meta_repo, &["add", "watch_index.txt"]);
        let index_detected = wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
            find_file(&meta_handle.latest_snapshot(), "watch_index.txt")
                .is_some_and(|e| e.index_status == FileChangeStatus::Added)
        })
        .await;
        assert!(index_detected, "watcher must detect external index change");

        // 1b. 外部修改 HEAD 与 refs/（创建分支提交并切换分支）触发刷新
        run_fixture_git_ok(&meta_repo, &["commit", "-m", "chore: commit watch_index"]);
        run_fixture_git_ok(&meta_repo, &["checkout", "-b", "watch-feature"]);
        let head_ref_detected =
            wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
                meta_handle.latest_snapshot().head_branch.as_deref() == Some("watch-feature")
            })
            .await;
        assert!(
            head_ref_detected,
            "watcher must detect external HEAD and refs/ updates"
        );

        // 1c. 外部更新 packed-refs（git pack-refs --all）触发 GitMetadata 扫描
        let _ = meta_watcher
            .flush()
            .await
            .expect("flush watcher before pack-refs");
        let scans_before_pack = meta_watcher.metrics().scans_triggered;
        run_fixture_git_ok(&meta_repo, &["pack-refs", "--all"]);
        let packed_detected = wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
            let m = meta_watcher.metrics();
            m.scans_triggered > scans_before_pack
                && m.last_event_kind == Some(WatchEventKind::GitMetadata)
        })
        .await;
        assert!(
            packed_detected,
            "watcher must detect external packed-refs change"
        );
        let _ = meta_watcher
            .flush()
            .await
            .expect("flush watcher after pack-refs");

        // 1d. 流程标记（外部触发真实 merge 冲突生成 MERGE_HEAD，再 abort 清除 MERGE_HEAD）
        meta_repo
            .try_write_repo_file("README.md", b"# feature conflict line\n")
            .expect("modify README on watch-feature");
        run_fixture_git_ok(&meta_repo, &["add", "README.md"]);
        run_fixture_git_ok(&meta_repo, &["commit", "-m", "feat: feature readme edit"]);
        run_fixture_git_ok(&meta_repo, &["checkout", "main"]);
        meta_repo
            .try_write_repo_file("README.md", b"# main conflict line\n")
            .expect("modify README on main");
        run_fixture_git_ok(&meta_repo, &["add", "README.md"]);
        run_fixture_git_ok(&meta_repo, &["commit", "-m", "fix: main readme edit"]);
        let merge_conflict_out = run_fixture_git_raw(&meta_repo, &["merge", "watch-feature"]);
        assert!(!merge_conflict_out.status.success());

        let merge_marker_detected =
            wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
                let snap = meta_handle.latest_snapshot();
                snap.operation_kind == RepoOperationKind::Merging && snap.conflict_count > 0
            })
            .await;
        assert!(
            merge_marker_detected,
            "watcher must detect MERGE_HEAD operation marker"
        );

        run_fixture_git_ok(&meta_repo, &["merge", "--abort"]);
        let merge_clear_detected =
            wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
                let snap = meta_handle.latest_snapshot();
                snap.operation_kind == RepoOperationKind::None && snap.conflict_count == 0
            })
            .await;
        assert!(
            merge_clear_detected,
            "watcher must detect cleared MERGE_HEAD marker after abort"
        );
        meta_watcher.stop_and_wait().await;
        assert!(!meta_watcher.is_running());

        // ==================== 2. 忽略 objects/ 风暴与工作区巨型未追踪目录风暴收敛 ====================
        let storm_repo = FixtureRepo::normal_repo(10_341);
        let (storm_handle, _) = manager
            .open_repo_handle(storm_repo.path(), None)
            .await
            .expect("open storm repo");
        let storm_watcher = RepoWatcher::start(Arc::clone(&storm_handle), fast_cfg.clone())
            .expect("start storm watcher");

        // 等待至少 2 个空闲轮询周期，确立稳定基线
        let baseline_polled = wait_until(Duration::from_secs(3), Duration::from_millis(15), || {
            storm_watcher.metrics().poll_cycles >= 2
        })
        .await;
        assert!(baseline_polled);
        let scans_baseline = storm_watcher.metrics().scans_triggered;

        // 2a. 真实写入 objects/ 文件 + 注入 300 条 objects/ 路径风暴，必须零扫描触发
        let fake_obj_dir = storm_handle.git_dir().join("objects").join("fe");
        fs::create_dir_all(&fake_obj_dir).expect("create objects/fe dir");
        let mut obj_storm_paths = Vec::with_capacity(300);
        for idx in 0..300usize {
            let p = fake_obj_dir.join(format!("{idx:038x}"));
            if idx < 40 {
                fs::write(&p, b"loose-object-storm-noise").expect("write mock loose object");
            }
            obj_storm_paths.push(p);
        }
        storm_watcher.notify_raw_paths(obj_storm_paths);

        // 2b. 真实创建巨型未追踪噪声目录（node_modules / target）+ 注入 200 条噪声路径，同样零扫描触发
        let nm_dir = storm_repo.path().join("node_modules").join("giant_pkg");
        let target_dir = storm_repo.path().join("target").join("debug").join("deps");
        fs::create_dir_all(&nm_dir).expect("create node_modules dir");
        fs::create_dir_all(&target_dir).expect("create target dir");
        let mut noise_storm_paths = Vec::with_capacity(200);
        for idx in 0..100usize {
            let nm_file = nm_dir.join(format!("mod_{idx:03}.js"));
            let tg_file = target_dir.join(format!("lib_{idx:03}.rlib"));
            if idx < 50 {
                fs::write(&nm_file, b"module.exports = 1;\n").expect("write node_modules noise");
                fs::write(&tg_file, b"target-artifact").expect("write target noise");
            }
            noise_storm_paths.push(nm_file);
            noise_storm_paths.push(tg_file);
        }
        storm_watcher.notify_raw_paths(noise_storm_paths);

        let polls_after_noise = storm_watcher.metrics().poll_cycles + 3;
        let waited_polls = wait_until(Duration::from_secs(3), Duration::from_millis(15), || {
            storm_watcher.metrics().poll_cycles >= polls_after_noise
        })
        .await;
        assert!(waited_polls);
        let _ = storm_watcher
            .flush()
            .await
            .expect("flush after ignored storms");

        let m_after_ignored = storm_watcher.metrics();
        assert_eq!(m_after_ignored.ignored_objects_events, 300);
        assert_eq!(m_after_ignored.ignored_noise_dir_events, 200);
        assert_eq!(
            m_after_ignored.scans_triggered, scans_baseline,
            "objects/ and untracked noise dir storms must trigger zero scans"
        );

        // 2c. 突发 64 条合法工作区事件风暴，必须经防抖风暴合并收敛为极少扫描（1 次）
        let slow_debounce_cfg = WatchConfig {
            poll_interval: Duration::from_secs(30),
            debounce_window: Duration::from_millis(60),
            max_debounce_wait: Duration::from_millis(200),
            storm_coalesce_threshold: 16,
        };
        storm_watcher.stop_and_wait().await;
        let coalesce_watcher = RepoWatcher::start(Arc::clone(&storm_handle), slow_debounce_cfg)
            .expect("start coalesce watcher");

        storm_repo
            .try_write_repo_file("storm_real.txt", b"real worktree change\n")
            .expect("write storm_real.txt");
        let valid_burst: Vec<PathBuf> = (0..64usize)
            .map(|idx| storm_repo.path().join(format!("src/burst_{idx:02}.rs")))
            .collect();
        coalesce_watcher.notify_raw_paths(valid_burst);

        let coalesced_done = wait_until(Duration::from_secs(3), Duration::from_millis(20), || {
            coalesce_watcher.metrics().debounced_scans >= 1
                && find_file(&storm_handle.latest_snapshot(), "storm_real.txt").is_some()
        })
        .await;
        assert!(
            coalesced_done,
            "valid burst must converge into debounced scan"
        );
        let _ = coalesce_watcher
            .flush()
            .await
            .expect("flush coalesce watcher");
        let m_burst = coalesce_watcher.metrics();
        assert!(m_burst.storm_coalesces >= 1);
        assert!(m_burst.coalesced_events >= 63);
        assert_eq!(m_burst.scans_triggered, 1);
        assert!(find_file(&storm_handle.latest_snapshot(), "storm_real.txt").is_some());
        coalesce_watcher.stop_and_wait().await;

        // ==================== 3. 已追踪但被忽略文件（.gitignore 与噪声目录内）修改必被检出 ====================
        let tracked_ignored_repo = FixtureRepo::normal_repo(10_342);
        tracked_ignored_repo
            .try_write_repo_file("tracked.log", b"tracked log v1\n")
            .expect("write tracked.log");
        tracked_ignored_repo
            .try_write_repo_file("node_modules/tracked_vendor/lib.js", b"exports.v = 1;\n")
            .expect("write tracked file inside node_modules");
        run_fixture_git_ok(
            &tracked_ignored_repo,
            &["add", "tracked.log", "node_modules/tracked_vendor/lib.js"],
        );
        run_fixture_git_ok(
            &tracked_ignored_repo,
            &[
                "commit",
                "-m",
                "chore: track ignored files before gitignore",
            ],
        );
        tracked_ignored_repo
            .try_write_repo_file(".gitignore", b"*.log\nnode_modules/\n")
            .expect("write .gitignore");
        run_fixture_git_ok(&tracked_ignored_repo, &["add", ".gitignore"]);
        run_fixture_git_ok(
            &tracked_ignored_repo,
            &["commit", "-m", "chore: add gitignore"],
        );

        let (ti_handle, _) = manager
            .open_repo_handle(tracked_ignored_repo.path(), None)
            .await
            .expect("open tracked-ignored repo");
        let index_before_watch =
            fs::read(ti_handle.git_dir().join("index")).expect("read index before watch");

        let ti_watcher = RepoWatcher::start(Arc::clone(&ti_handle), fast_cfg)
            .expect("start tracked-ignored watcher");

        // 3a. 修改命中 *.log 的已追踪文件
        tracked_ignored_repo
            .try_write_repo_file("tracked.log", b"tracked log v2 modified\n")
            .expect("modify tracked.log");
        let log_detected = wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
            find_file(&ti_handle.latest_snapshot(), "tracked.log")
                .is_some_and(|e| e.worktree_status == FileChangeStatus::Modified)
        })
        .await;
        assert!(
            log_detected,
            "watcher must detect modification of tracked file matching .gitignore (*.log)"
        );

        // 3b. 修改位于噪声目录 node_modules/ 内但已追踪的文件
        tracked_ignored_repo
            .try_write_repo_file(
                "node_modules/tracked_vendor/lib.js",
                b"exports.v = 2; // modified\n",
            )
            .expect("modify tracked file inside node_modules");
        let vendor_detected = wait_until(Duration::from_secs(5), Duration::from_millis(20), || {
            find_file(
                &ti_handle.latest_snapshot(),
                "node_modules/tracked_vendor/lib.js",
            )
            .is_some_and(|e| e.worktree_status == FileChangeStatus::Modified)
        })
        .await;
        assert!(
            vendor_detected,
            "watcher must detect modification of tracked file inside ignored noise dir"
        );

        // 通过 notify_raw_paths 注入该已追踪噪声目录路径也必须归类为 accepted（而非 ignored_noise_dir_events）
        let _ = ti_watcher
            .flush()
            .await
            .expect("flush tracked-ignored watcher before raw inject");
        let accepted_before = ti_watcher.metrics().accepted_events;
        let noise_before = ti_watcher.metrics().ignored_noise_dir_events;
        ti_watcher.notify_raw_paths(vec![tracked_ignored_repo
            .path()
            .join("node_modules/tracked_vendor/lib.js")]);
        let m_after_tracked_inject = ti_watcher.metrics();
        assert!(m_after_tracked_inject.accepted_events > accepted_before);
        assert_eq!(
            m_after_tracked_inject.ignored_noise_dir_events,
            noise_before
        );
        let _ = ti_watcher
            .flush()
            .await
            .expect("flush tracked-ignored watcher after raw inject");

        // 监听与扫描纯只读，绝不修改 .git/index
        let index_after_watch =
            fs::read(ti_handle.git_dir().join("index")).expect("read index after watch");
        assert_eq!(index_after_watch, index_before_watch);
        ti_watcher.stop_and_wait().await;

        // ==================== 4. 切回焦点校验与手动刷新（含 WatcherManager 管理） ====================
        let focus_repo = FixtureRepo::normal_repo(10_343);
        let (focus_handle, focus_snap0) = manager
            .open_repo_handle(focus_repo.path(), None)
            .await
            .expect("open focus validation repo");
        let watcher_mgr = WatcherManager::new();
        let long_poll_cfg = WatchConfig {
            poll_interval: Duration::from_secs(60),
            debounce_window: Duration::from_millis(50),
            max_debounce_wait: Duration::from_millis(200),
            storm_coalesce_threshold: 16,
        };
        let managed_watcher = watcher_mgr
            .watch_repo(Arc::clone(&focus_handle), long_poll_cfg)
            .expect("register repo in WatcherManager");
        assert_eq!(
            watcher_mgr.watched_repo_ids(),
            vec![focus_handle.repo_id().to_string()]
        );

        // 模拟底层丢事件：外部写入文件但轮询未到期，窗口切回焦点立即校验补全
        focus_repo
            .try_write_repo_file("missed_focus.txt", b"written while unfocused\n")
            .expect("write missed_focus.txt");
        let focus_snap = watcher_mgr
            .on_window_focus(focus_handle.repo_id())
            .await
            .expect("on_window_focus should refresh snapshot");
        assert!(focus_snap.state_version > focus_snap0.state_version);
        assert!(find_file(&focus_snap, "missed_focus.txt").is_some());
        let focus_metrics = managed_watcher.metrics();
        assert_eq!(focus_metrics.focus_validations, 1);
        assert_eq!(
            focus_metrics.last_event_kind,
            Some(WatchEventKind::FocusValidation)
        );

        // 再次外部写入并触发手动刷新
        focus_repo
            .try_write_repo_file("manual_refresh.txt", b"detected by manual refresh\n")
            .expect("write manual_refresh.txt");
        let manual_snap = watcher_mgr
            .trigger_manual_refresh(focus_handle.repo_id())
            .await
            .expect("trigger_manual_refresh should refresh snapshot");
        assert!(manual_snap.state_version > focus_snap.state_version);
        assert!(find_file(&manual_snap, "manual_refresh.txt").is_some());
        let manual_metrics = managed_watcher.metrics();
        assert_eq!(manual_metrics.manual_refreshes, 1);
        assert_eq!(
            manual_metrics.last_event_kind,
            Some(WatchEventKind::ManualRefresh)
        );

        assert!(watcher_mgr.unwatch_repo(focus_handle.repo_id()));
        assert!(watcher_mgr.watched_repo_ids().is_empty());
        assert!(!managed_watcher.is_running());
    });
}

#[test]
fn wave_10c_a10_ai_commit_context_modes_isolation_metadata_budget_and_recent_titles() {
    let rt = build_current_thread_rt();
    rt.block_on(async {
        let manager = RepoManager::new(EnvFixState::new());
        assert_eq!(EMPTY_TREE_OID, "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        assert_eq!(DEFAULT_AI_CONTEXT_CHAR_BUDGET, 12_000);
        assert_eq!(DEFAULT_RECENT_TITLE_LIMIT, 8);

        // ==================== 1. Unborn 空仓（空暂存报错 / Normal 首提 / Amend 拒绝 / 近期标题为空） ====================
        let unborn_repo = FixtureRepo::empty_unborn(10_350);
        isolate_local_commit_config(&unborn_repo);
        let (unborn_handle, _) = manager
            .open_repo_handle(unborn_repo.path(), None)
            .await
            .expect("open unborn repo for a10");

        // 未暂存任何文件 -> 空暂存范围返回 InvalidInput + reason="empty_staged_scope"
        unborn_repo
            .try_write_repo_file("untracked_only.txt", b"not staged yet\n")
            .expect("write untracked_only.txt");
        let empty_fixed = unborn_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read empty unborn fixed snapshot");
        let empty_unborn_err = build_ai_commit_context(
            &unborn_handle,
            &empty_fixed,
            AiContextOptions::default(),
            None,
        )
        .await
        .expect_err("empty staged scope on unborn repo must fail");
        assert_eq!(empty_unborn_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            empty_unborn_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("empty_staged_scope")
        );

        // 暂存文件后：Normal + Unborn 基线为 EMPTY_TREE，include_recent_titles=true 返回空列表不报错
        unborn_repo
            .try_write_repo_file("root_init.txt", b"hello unborn ai context\n")
            .expect("write root_init.txt");
        run_fixture_git_ok(&unborn_repo, &["add", "root_init.txt"]);
        let unborn_staged_fixed = unborn_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read staged unborn fixed snapshot");

        let unborn_ctx = build_ai_commit_context(
            &unborn_handle,
            &unborn_staged_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                include_recent_titles: true,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("build AI context on unborn repo");
        assert_eq!(unborn_ctx.commit_mode, AiCommitMode::Normal);
        assert_eq!(unborn_ctx.base_ref_label, "EMPTY_TREE");
        assert_eq!(unborn_ctx.base_oid.as_deref(), Some(EMPTY_TREE_OID));
        assert_eq!(unborn_ctx.base_oid.as_deref().unwrap().len(), 40);
        assert_eq!(unborn_ctx.snapshot_id, unborn_staged_fixed.snapshot_id);
        assert_eq!(unborn_ctx.index_version, unborn_staged_fixed.index_version);
        assert!(unborn_ctx.recent_commit_titles.is_empty());
        assert!(unborn_ctx.diff_body.contains("+hello unborn ai context"));

        // Amend + Unborn 必须返回 InvalidInput（reason = "amend_unborn_head"）
        let amend_unborn_err = build_ai_commit_context(
            &unborn_handle,
            &unborn_staged_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect_err("Amend on unborn HEAD must fail");
        assert_eq!(amend_unborn_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            amend_unborn_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("amend_unborn_head")
        );

        // ==================== 2. Amend（根提交无父 vs 普通提交 HEAD^1）====================
        // 先完成首提，成为根提交（无父）
        run_fixture_git_ok(&unborn_repo, &["commit", "-m", "chore: root commit"]);
        unborn_repo
            .try_write_repo_file("root_extra.txt", b"extra staged into root amend\n")
            .expect("write root_extra.txt");
        run_fixture_git_ok(&unborn_repo, &["add", "root_extra.txt"]);
        let root_amend_fixed = unborn_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read root commit fixed snapshot");
        let root_amend_ctx = build_ai_commit_context(
            &unborn_handle,
            &root_amend_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("Amend on root commit should diff against EMPTY_TREE");
        assert_eq!(root_amend_ctx.commit_mode, AiCommitMode::Amend);
        assert_eq!(root_amend_ctx.base_ref_label, "EMPTY_TREE");
        assert_eq!(root_amend_ctx.base_oid.as_deref(), Some(EMPTY_TREE_OID));
        assert!(root_amend_ctx.diff_body.contains("hello unborn ai context"));
        assert!(root_amend_ctx
            .diff_body
            .contains("extra staged into root amend"));

        // 普通有父提交 Amend（`HEAD^1 -> FixedIndexSnapshot`）
        let amend_repo = FixtureRepo::normal_repo(10_351);
        let head_parent_oid = run_fixture_git_stdout(&amend_repo, &["rev-parse", "HEAD^1"])
            .trim()
            .to_string();
        amend_repo
            .try_write_repo_file("amend_extra.rs", b"pub const AMEND_EXTRA: u32 = 42;\n")
            .expect("write amend_extra.rs");
        run_fixture_git_ok(&amend_repo, &["add", "amend_extra.rs"]);
        let (amend_handle, _) = manager
            .open_repo_handle(amend_repo.path(), None)
            .await
            .expect("open amend normal repo");
        let amend_fixed = amend_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read normal amend fixed snapshot");
        let normal_amend_ctx = build_ai_commit_context(
            &amend_handle,
            &amend_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("Amend on normal commit should diff against HEAD^1");
        assert_eq!(normal_amend_ctx.commit_mode, AiCommitMode::Amend);
        assert_eq!(normal_amend_ctx.base_ref_label, "HEAD^1");
        assert_eq!(
            normal_amend_ctx.base_oid.as_deref(),
            Some(head_parent_oid.as_str())
        );
        // 既包含上次提交引入的 src/main.rs，也包含新暂存的 amend_extra.rs
        assert!(normal_amend_ctx
            .files
            .iter()
            .any(|f| f.repo_path == "src/main.rs"));
        assert!(normal_amend_ctx
            .files
            .iter()
            .any(|f| f.repo_path == "amend_extra.rs"));

        // Detached HEAD 下的 Normal 模式（`HEAD -> FixedIndexSnapshot`）
        let detached_ai_repo = FixtureRepo::detached_head(10_354);
        detached_ai_repo
            .try_write_repo_file("detached_staged.txt", b"staged on detached head\n")
            .expect("write detached_staged.txt");
        run_fixture_git_ok(&detached_ai_repo, &["add", "detached_staged.txt"]);
        let (detached_ai_handle, detached_ai_snap) = manager
            .open_repo_handle(detached_ai_repo.path(), None)
            .await
            .expect("open detached repo for a10");
        assert_eq!(detached_ai_snap.head_kind, HeadKind::Detached);
        let detached_ai_fixed = detached_ai_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read detached fixed snapshot");
        let detached_ai_ctx = build_ai_commit_context(
            &detached_ai_handle,
            &detached_ai_fixed,
            AiContextOptions::default(),
            None,
        )
        .await
        .expect("build AI context on detached HEAD");
        assert_eq!(detached_ai_ctx.base_ref_label, "HEAD");
        assert_eq!(detached_ai_ctx.base_oid, detached_ai_snap.head_oid);
        assert!(detached_ai_ctx
            .diff_body
            .contains("+staged on detached head"));

        // ==================== 3. Normal 空暂存报错、模拟敏感文件名保留、工作区哨兵 0% 泄漏、二进制/重命名/删除与近期标题开关 ====================
        let main_repo = FixtureRepo::normal_repo(10_352);
        main_repo
            .try_write_repo_file("to_delete.txt", b"line to delete 1\nline to delete 2\n")
            .expect("write to_delete.txt");
        main_repo
            .try_write_repo_file(
                "rename_src.txt",
                b"stable line 1\nstable line 2\nstable line 3\nstable line 4\n",
            )
            .expect("write rename_src.txt");
        run_fixture_git_ok(&main_repo, &["add", "to_delete.txt", "rename_src.txt"]);
        run_fixture_git_ok(&main_repo, &["commit", "-m", "chore: seed rename and delete"]);

        main_repo
            .try_write_repo_file("history_note.txt", b"history entry\n")
            .expect("write history_note.txt");
        run_fixture_git_ok(&main_repo, &["add", "history_note.txt"]);
        run_fixture_git_ok(
            &main_repo,
            &["commit", "-m", "docs: latest style reference title"],
        );

        let (main_handle, main_snap0) = manager
            .open_repo_handle(main_repo.path(), None)
            .await
            .expect("open main a10 repo");

        // 3a. 仅存在未暂存修改时，Normal 模式必须报空暂存错误且不暗中暂存
        let unstaged_sentinel = "TURRET_UNSTAGED_WORKTREE_SENTINEL_9A7F";
        let untracked_sentinel = "TURRET_UNTRACKED_WORKTREE_SENTINEL_4C2E";
        main_repo
            .try_write_repo_file(
                "README.md",
                format!("# unstaged only\n{unstaged_sentinel}\n").as_bytes(),
            )
            .expect("write unstaged README.md");
        main_repo
            .try_write_repo_file(
                "untracked_sentinel.txt",
                format!("{untracked_sentinel}\n").as_bytes(),
            )
            .expect("write untracked_sentinel.txt");

        let index_before_empty =
            fs::read(main_handle.git_dir().join("index")).expect("read index before empty check");
        let main_empty_fixed = main_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read fixed snapshot with unstaged only");
        let main_empty_err = build_ai_commit_context(
            &main_handle,
            &main_empty_fixed,
            AiContextOptions::default(),
            None,
        )
        .await
        .expect_err("unstaged-only working tree must fail with empty_staged_scope");
        assert_eq!(main_empty_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            main_empty_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("empty_staged_scope")
        );
        assert_eq!(
            fs::read(main_handle.git_dir().join("index")).expect("read index after empty check"),
            index_before_empty
        );

        // 3b. 构造包含：半暂存（暂存版 vs 工作区哨兵）、模拟敏感文件名（.env / config/secrets.pem）、二进制、重命名、删除的暂存集
        main_repo
            .try_write_repo_file("partial_scope.txt", b"STAGED_SCOPE_MARKER_V1\n")
            .expect("write staged partial_scope.txt");
        main_repo
            .try_write_repo_file(".env", b"APP_ENV=staging_placeholder_value\n")
            .expect("write simulated .env");
        main_repo
            .try_write_repo_file(
                "config/secrets.pem",
                b"-----BEGIN DUMMY CERTIFICATE-----\nSIMULATED_NON_SECRET_DATA\n-----END DUMMY CERTIFICATE-----\n",
            )
            .expect("write simulated secrets.pem");
        let binary_payload: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0xff, 0xfe, 0x00,
        ];
        main_repo
            .try_write_repo_file("assets/logo.bin", binary_payload)
            .expect("write binary asset");
        run_fixture_git_ok(
            &main_repo,
            &[
                "add",
                "partial_scope.txt",
                ".env",
                "config/secrets.pem",
                "assets/logo.bin",
            ],
        );
        run_fixture_git_ok(&main_repo, &["mv", "rename_src.txt", "rename_dst.txt"]);
        run_fixture_git_ok(&main_repo, &["rm", "to_delete.txt"]);

        // 覆写已暂存文件的工作区内容，植入未暂存哨兵（绝不能出现在 AI 上下文中）
        main_repo
            .try_write_repo_file(
                "partial_scope.txt",
                format!("STAGED_SCOPE_MARKER_V1\n{unstaged_sentinel}\n").as_bytes(),
            )
            .expect("write unstaged edit on partial_scope.txt");

        let fixed_snapshot = main_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read rich fixed snapshot");
        let index_bytes_before_ai =
            fs::read(main_handle.git_dir().join("index")).expect("read index before AI build");

        // 近期标题关闭
        let ctx_no_recent = build_ai_commit_context(
            &main_handle,
            &fixed_snapshot,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: DEFAULT_AI_CONTEXT_CHAR_BUDGET,
                include_recent_titles: false,
                recent_title_limit: 2,
            },
            None,
        )
        .await
        .expect("build AI context with include_recent_titles=false");

        assert_eq!(ctx_no_recent.commit_mode, AiCommitMode::Normal);
        assert_eq!(ctx_no_recent.base_ref_label, "HEAD");
        assert_eq!(ctx_no_recent.base_oid, main_snap0.head_oid);
        assert!(ctx_no_recent.recent_commit_titles.is_empty());
        assert!(!ctx_no_recent.prompt_text.contains("## Recent Commit Titles"));

        // 1) 已暂存模拟敏感文件名如实保留（不设敏感文件黑名单）
        assert!(ctx_no_recent.files.iter().any(|f| f.repo_path == ".env"));
        assert!(ctx_no_recent
            .files
            .iter()
            .any(|f| f.repo_path == "config/secrets.pem"));
        assert!(ctx_no_recent.prompt_text.contains(".env"));
        assert!(ctx_no_recent.prompt_text.contains("config/secrets.pem"));
        assert!(ctx_no_recent
            .diff_body
            .contains("APP_ENV=staging_placeholder_value"));

        // 2) 工作区未暂存与未跟踪哨兵 0% 泄漏
        assert!(ctx_no_recent.diff_body.contains("STAGED_SCOPE_MARKER_V1"));
        assert!(!ctx_no_recent.prompt_text.contains(unstaged_sentinel));
        assert!(!ctx_no_recent.diff_body.contains(unstaged_sentinel));
        assert!(!ctx_no_recent.prompt_text.contains(untracked_sentinel));
        assert!(!ctx_no_recent.diff_body.contains(untracked_sentinel));

        // 3) 二进制 / 重命名 / 删除准确分类
        let bin_summary = ctx_no_recent
            .files
            .iter()
            .find(|f| f.repo_path == "assets/logo.bin")
            .expect("binary file summary");
        assert!(bin_summary.is_binary);
        assert_eq!(bin_summary.kind, AiFileChangeKind::Binary);
        assert!(bin_summary.additions.is_none());
        assert!(bin_summary.deletions.is_none());
        assert!(ctx_no_recent
            .diff_body
            .contains("[binary] assets/logo.bin"));

        let rename_summary = ctx_no_recent
            .files
            .iter()
            .find(|f| f.repo_path == "rename_dst.txt")
            .expect("renamed file summary");
        assert_eq!(
            rename_summary.kind,
            AiFileChangeKind::Renamed {
                old_path: "rename_src.txt".to_string()
            }
        );
        assert_eq!(rename_summary.old_path.as_deref(), Some("rename_src.txt"));
        assert!(rename_summary.similarity.is_some());

        let delete_summary = ctx_no_recent
            .files
            .iter()
            .find(|f| f.repo_path == "to_delete.txt")
            .expect("deleted file summary");
        assert_eq!(delete_summary.kind, AiFileChangeKind::Deleted);
        assert!(delete_summary.deletions.unwrap_or(0) >= 2);

        // 真实 `.git/index` 零修改
        assert_eq!(
            fs::read(main_handle.git_dir().join("index")).expect("read index after AI build"),
            index_bytes_before_ai
        );

        // 3c. 近期标题开启 + 外部随后改写真实 `.git/index` 时旧 `FixedIndexSnapshot` 仍零泄漏
        let post_snapshot_sentinel = "TURRET_POST_SNAPSHOT_INDEX_SENTINEL_8B1D";
        main_repo
            .try_write_repo_file(
                "mutated_after_snapshot.txt",
                format!("{post_snapshot_sentinel}\n").as_bytes(),
            )
            .expect("write mutated_after_snapshot.txt");
        run_fixture_git_ok(&main_repo, &["add", "mutated_after_snapshot.txt"]);

        let ctx_with_recent = build_ai_commit_context(
            &main_handle,
            &fixed_snapshot,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: DEFAULT_AI_CONTEXT_CHAR_BUDGET,
                include_recent_titles: true,
                recent_title_limit: 2,
            },
            None,
        )
        .await
        .expect("build AI context with include_recent_titles=true");
        assert_eq!(
            ctx_with_recent.recent_commit_titles,
            vec![
                "docs: latest style reference title".to_string(),
                "chore: seed rename and delete".to_string(),
            ]
        );
        assert!(ctx_with_recent
            .prompt_text
            .contains("## Recent Commit Titles"));
        assert!(ctx_with_recent
            .prompt_text
            .contains("docs: latest style reference title"));
        assert!(!ctx_with_recent
            .prompt_text
            .contains(post_snapshot_sentinel));
        assert!(!ctx_with_recent
            .files
            .iter()
            .any(|f| f.repo_path == "mutated_after_snapshot.txt"));

        // ==================== 4. 多文件与多 Hunk 均衡预算（防单个大文件或前部大 Hunk 饿死） ====================
        let budget_repo = FixtureRepo::normal_repo(10_353);
        let mut base_lines: Vec<String> = (1..=120)
            .map(|idx| format!("stable_context_line_{idx:03}_baseline_content"))
            .collect();
        budget_repo
            .try_write_repo_file("huge_lock.txt", format!("{}\n", base_lines.join("\n")).as_bytes())
            .expect("write huge_lock.txt baseline");
        budget_repo
            .try_write_repo_file("src/alpha.rs", b"pub fn alpha() -> i32 { 1 }\n")
            .expect("write src/alpha.rs");
        budget_repo
            .try_write_repo_file("src/beta.rs", b"pub fn beta() -> i32 { 2 }\n")
            .expect("write src/beta.rs");
        run_fixture_git_ok(
            &budget_repo,
            &["add", "huge_lock.txt", "src/alpha.rs", "src/beta.rs"],
        );
        run_fixture_git_ok(
            &budget_repo,
            &["commit", "-m", "chore: seed multi-hunk budget baseline"],
        );

        // 在 huge_lock.txt 的 3 个相距甚远的位置各插入 22 行长改动，构造 3 个大型 Hunk
        let make_hunk_block = |marker: &str| -> String {
            let mut block = Vec::with_capacity(22);
            block.push(format!("{marker}_FIRST_LINE"));
            for i in 1..22usize {
                block.push(format!(
                    "{marker}_payload_line_{i:02}_padding_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ));
            }
            block.join("\n")
        };
        base_lines[5] = make_hunk_block("HUGE_HUNK_1_HEAD");
        base_lines[60] = make_hunk_block("HUGE_HUNK_2_MID");
        base_lines[112] = make_hunk_block("HUGE_HUNK_3_TAIL");
        budget_repo
            .try_write_repo_file("huge_lock.txt", format!("{}\n", base_lines.join("\n")).as_bytes())
            .expect("write modified huge_lock.txt");
        budget_repo
            .try_write_repo_file(
                "src/alpha.rs",
                b"pub fn alpha() -> i32 { /* ALPHA_SMALL_FILE_MARKER */ 101 }\n",
            )
            .expect("modify src/alpha.rs");
        budget_repo
            .try_write_repo_file(
                "src/beta.rs",
                b"pub fn beta() -> i32 { /* BETA_SMALL_FILE_MARKER */ 202 }\n",
            )
            .expect("modify src/beta.rs");
        run_fixture_git_ok(
            &budget_repo,
            &["add", "huge_lock.txt", "src/alpha.rs", "src/beta.rs"],
        );

        let (budget_handle, _) = manager
            .open_repo_handle(budget_repo.path(), None)
            .await
            .expect("open budget repo");
        let budget_fixed = budget_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read budget fixed snapshot");

        let char_budget = 2_600usize;
        let budgeted_ctx = build_ai_commit_context(
            &budget_handle,
            &budget_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget,
                include_recent_titles: false,
                recent_title_limit: DEFAULT_RECENT_TITLE_LIMIT,
            },
            None,
        )
        .await
        .expect("build budgeted AI context");

        assert!(budgeted_ctx.truncated);
        assert_eq!(
            budgeted_ctx.total_chars,
            budgeted_ctx.prompt_text.chars().count()
        );
        assert!(budgeted_ctx.total_chars <= char_budget);
        assert_eq!(budgeted_ctx.files.len(), 3);
        assert!(budgeted_ctx.prompt_text.contains("## Changed Files (3)"));
        assert!(budgeted_ctx.prompt_text.contains("## Diff Stat"));

        // 小文件绝不被 huge_lock.txt 饿死
        assert!(
            budgeted_ctx.diff_body.contains("ALPHA_SMALL_FILE_MARKER"),
            "small file alpha.rs must not be starved by huge_lock.txt"
        );
        assert!(
            budgeted_ctx.diff_body.contains("BETA_SMALL_FILE_MARKER"),
            "small file beta.rs must not be starved by huge_lock.txt"
        );
        // huge_lock.txt 内部首中尾多个 Hunk 均衡分配，前部大 Hunk 不饿死后部 Hunk
        assert!(
            budgeted_ctx.diff_body.contains("HUGE_HUNK_1_HEAD_FIRST_LINE"),
            "first hunk of huge_lock.txt should be represented"
        );
        assert!(
            budgeted_ctx.diff_body.contains("HUGE_HUNK_2_MID_FIRST_LINE"),
            "middle hunk of huge_lock.txt should be represented"
        );
        assert!(
            budgeted_ctx.diff_body.contains("HUGE_HUNK_3_TAIL_FIRST_LINE"),
            "tail hunk of huge_lock.txt should not be starved by earlier hunks"
        );
    });
}
