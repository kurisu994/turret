//! Milestone 2 Wave 1A（20P / 20A.2 / 20B.1 / d04）仓库级进程内存撤销栈端到端集成测试
//!
//! 严格遵循测试隔离红线：
//! - 每例独占临时根目录、`AppState::with_data_dir` 与隔离 Git 配置（`HOME` / `GIT_CONFIG_GLOBAL` / `GIT_CONFIG_NOSYSTEM=1`）；
//! - 零平台 `#[cfg]`、无 Tokio macros（显式使用 `tokio::runtime::Builder`）；
//! - 完整覆盖全部 9 种 d04 写操作的捕获 -> 预览 -> 取消保留备份 -> 执行撤销还原，
//!   以及写失败不入栈、多仓隔离、大文件字节上限保护、外部二改检出与 `revalidationToken` 强校验、本地撤销绝不触碰远端。

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use turret_lib::commands::{
    repo_apply_hunk_in_state, repo_branch_create_in_state, repo_branch_delete_in_state,
    repo_checkout_ref_in_state, repo_commit_in_state, repo_discard_files_in_state,
    repo_execute_undo_in_state, repo_get_diff_in_state, repo_get_snapshot_in_state,
    repo_get_undo_state_in_state, repo_list_stashes_in_state, repo_merge_branch_in_state,
    repo_open_in_state, repo_prepare_discard_files_in_state, repo_preview_undo_in_state,
    repo_reset_commit_in_state, repo_stage_paths_in_state, repo_stash_drop_in_state,
    repo_stash_save_in_state,
};
use turret_lib::env_fix::{EnvFixState, ProcessRunner};
use turret_lib::ipc::{
    AppErrorCode, ApplyHunkRequest, BranchCreateRequest, BranchDeleteRequest, CheckoutRefRequest,
    CommitRequest, DiffBasis, DiffRequest, DiscardFilesRequest, ExecuteUndoRequest, HeadKind,
    HunkAction, MergeBranchRequest, PrepareDiscardFilesRequest, RefSelectionIntent,
    ResetCommitRequest, ResetMode, StagePathsRequest, StashDropRequest, StashListRequest,
    StashSaveRequest, UndoActionKind, UndoExternalChangeKind, UndoPreviewRequest, UndoStateRequest,
};
use turret_lib::platform::ExclusiveTempDir;
use turret_lib::undo_stack::UndoStackConfig;
use turret_lib::AppState;

struct IsolatedUndoHarness {
    _root: ExclusiveTempDir,
    _app_data_dir: PathBuf,
    git_home: PathBuf,
    global_cfg: PathBuf,
    empty_hooks_dir: PathBuf,
    state: AppState,
}

impl IsolatedUndoHarness {
    fn new(prefix: &str) -> Self {
        let root = ExclusiveTempDir::new(prefix).expect("create isolated temp root");
        let app_data_dir = root.path().join("app-data");
        let git_home = root.path().join("git-home");
        let xdg_dir = root.path().join("xdg");
        let global_cfg = root.path().join("global.gitconfig");
        let system_cfg = root.path().join("system.gitconfig");
        let empty_hooks_dir = root.path().join("empty-hooks");

        fs::create_dir_all(&app_data_dir).expect("create app_data_dir");
        fs::create_dir_all(&git_home).expect("create git_home");
        fs::create_dir_all(&xdg_dir).expect("create xdg");
        fs::create_dir_all(&empty_hooks_dir).expect("create empty_hooks_dir");
        fs::write(&global_cfg, b"").expect("write global cfg");
        fs::write(&system_cfg, b"").expect("write system cfg");

        let state = AppState::with_data_dir(&app_data_dir);
        state.set_git_env_overrides(vec![
            (OsString::from("HOME"), git_home.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                git_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                xdg_dir.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                system_cfg.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
            (OsString::from("GCM_INTERACTIVE"), OsString::from("never")),
            (
                OsString::from("GIT_AUTHOR_NAME"),
                OsString::from("Turret Undo"),
            ),
            (
                OsString::from("GIT_AUTHOR_EMAIL"),
                OsString::from("undo@turret.local"),
            ),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_NAME"),
                OsString::from("Turret Undo"),
            ),
            (
                OsString::from("GIT_COMMITTER_EMAIL"),
                OsString::from("undo@turret.local"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ]);

        Self {
            _root: root,
            _app_data_dir: app_data_dir,
            git_home,
            global_cfg,
            empty_hooks_dir,
            state,
        }
    }

    fn root_path(&self) -> &Path {
        self._root.path()
    }

    fn run_git(&self, cwd: &Path, args: &[&str]) -> String {
        let env_state = EnvFixState::new();
        let runner = ProcessRunner::new(env_state.clone());
        let os_args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        // R2-22：统一通过 ProcessRunner::build_git_std_command 应用平台进程策略（含 Windows CREATE_NO_WINDOW）
        let mut cmd = runner.build_git_std_command(
            None,
            &os_args,
            Some(cwd),
            turret_lib::platform::AuthMode::BackgroundNonInteractive,
            turret_lib::platform::PathResolutionMode::BuiltinFastPaths,
        );
        turret_lib::platform::strip_inherited_git_env(&mut cmd);
        cmd.env("PATH", env_state.merged_path_env())
            .env("HOME", &self.git_home)
            .env("USERPROFILE", &self.git_home)
            .env("GIT_CONFIG_GLOBAL", &self.global_cfg)
            .env("GIT_CONFIG_SYSTEM", &self.global_cfg)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_AUTHOR_NAME", "Turret Undo")
            .env("GIT_AUTHOR_EMAIL", "undo@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Turret Undo")
            .env("GIT_COMMITTER_EMAIL", "undo@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        let output = cmd.output().expect("spawn git helper");
        assert!(
            output.status.success(),
            "git {args:?} failed in {}: stdout={}, stderr={}",
            cwd.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_empty_repo(&self, name: &str) -> PathBuf {
        let repo_dir = self.root_path().join(name);
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        self.run_git(&repo_dir, &["init", "-b", "main"]);
        self.run_git(&repo_dir, &["config", "user.name", "Turret Undo"]);
        self.run_git(&repo_dir, &["config", "user.email", "undo@turret.local"]);
        self.run_git(&repo_dir, &["config", "commit.gpgsign", "false"]);
        self.run_git(
            &repo_dir,
            &[
                "config",
                "core.hooksPath",
                &self.empty_hooks_dir.to_string_lossy(),
            ],
        );
        repo_dir
    }

    fn init_seeded_repo(&self, name: &str) -> PathBuf {
        let repo_dir = self.init_empty_repo(name);
        fs::write(repo_dir.join("README.md"), "line1\nline2\n").expect("write README.md");
        self.run_git(&repo_dir, &["add", "README.md"]);
        self.run_git(&repo_dir, &["commit", "-m", "chore: initial commit"]);
        repo_dir
    }
}

fn build_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

#[test]
fn undo_d04_root_commit_and_normal_commit_preview_cancel_and_restore() {
    let h = IsolatedUndoHarness::new("turret-undo-commit");
    let repo_dir = h.init_empty_repo("repo-root");
    let rt = build_rt();

    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open empty repo");
        assert_eq!(snap0.head_kind, HeadKind::Unborn);

        // 1. 首个 root commit（从 Unborn 状态提交）
        fs::write(repo_dir.join("init.txt"), "root content\n").expect("write init.txt");
        let snap_ref = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let staged = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["init.txt".to_string()],
                operation_id: "op-stage-root".to_string(),
                expected_state_version: snap_ref.state_version,
                expected_index_version: snap_ref.index_version,
            },
        )
        .await
        .expect("stage init.txt");
        let committed = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: initial root commit".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-root".to_string(),
                expected_state_version: staged.state_version,
                expected_index_version: staged.index_version,
            },
        )
        .await
        .expect("commit root");
        assert_eq!(committed.head_kind, HeadKind::Normal);
        assert!(committed.head_oid.is_some());

        // 2. 连续两次预览（模拟用户预览后取消），确认不消耗备份且令牌稳定
        let p1 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview 1");
        assert_eq!(p1.action_kind, UndoActionKind::Commit);
        assert!(!p1.has_external_changes);
        assert!(!p1.requires_overwrite_confirmation);

        let p2 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: Some(p1.entry_id.clone()),
            },
        )
        .await
        .expect("preview 2 after cancel");
        assert_eq!(p1.entry_id, p2.entry_id);
        assert_eq!(p1.revalidation_token, p2.revalidation_token);

        // 3. 执行撤销 root commit -> 安全回退到 Unborn 分支并保留已暂存与工作区文件
        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: p2.entry_id.clone(),
                revalidation_token: p2.revalidation_token.clone(),
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-root".to_string(),
                expected_state_version: committed.state_version,
                expected_index_version: Some(committed.index_version),
            },
        )
        .await
        .expect("undo root commit");
        assert_eq!(undone.snapshot.head_kind, HeadKind::Unborn);
        assert_eq!(undone.snapshot.head_branch.as_deref(), Some("main"));
        assert!(undone.snapshot.head_oid.is_none());
        assert_eq!(undone.remaining_undo_count, 0);
        assert_eq!(
            fs::read_to_string(repo_dir.join("init.txt")).expect("read init.txt"),
            "root content\n"
        );
        let stage_out = h.run_git(&repo_dir, &["ls-files", "--stage"]);
        assert!(
            stage_out.contains("init.txt"),
            "root commit undo must keep init.txt staged: {stage_out}"
        );

        // 4. 再做两次正常提交并撤销第二次提交，确认回到第一次提交且保留暂存改动
        let c1 = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: first commit".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-c1".to_string(),
                expected_state_version: undone.snapshot.state_version,
                expected_index_version: undone.snapshot.index_version,
            },
        )
        .await
        .expect("commit 1");
        let c1_oid = c1.head_oid.clone().expect("c1 oid");

        fs::write(repo_dir.join("second.txt"), "v2\n").expect("write second.txt");
        let ref2 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh 2");
        let st2 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["second.txt".to_string()],
                operation_id: "op-stage-2".to_string(),
                expected_state_version: ref2.state_version,
                expected_index_version: ref2.index_version,
            },
        )
        .await
        .expect("stage second.txt");
        let c2 = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: second commit".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-c2".to_string(),
                expected_state_version: st2.state_version,
                expected_index_version: st2.index_version,
            },
        )
        .await
        .expect("commit 2");
        assert_ne!(c2.head_oid.as_deref(), Some(c1_oid.as_str()));

        let pv2 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview c2");
        let u2 = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv2.entry_id,
                revalidation_token: pv2.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-c2".to_string(),
                expected_state_version: c2.state_version,
                expected_index_version: Some(c2.index_version),
            },
        )
        .await
        .expect("undo c2");
        assert_eq!(u2.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
        assert_eq!(u2.remaining_undo_count, 1);
        let staged_after = h.run_git(&repo_dir, &["diff", "--cached", "--name-only"]);
        assert_eq!(staged_after, "second.txt");
    });
}

#[test]
fn undo_d04_amend_restores_previous_oid_and_staged_changes() {
    let h = IsolatedUndoHarness::new("turret-undo-amend");
    let repo_dir = h.init_seeded_repo("repo-amend");
    let rt = build_rt();

    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open repo");
        let orig_oid = snap0.head_oid.clone().expect("orig head oid");

        fs::write(repo_dir.join("extra.txt"), "amended payload\n").expect("write extra.txt");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["extra.txt".to_string()],
                operation_id: "op-stage-amend".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stage extra.txt");
        let amended = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "chore: amended initial commit".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-amend".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect("amend commit");
        assert_ne!(amended.head_oid.as_deref(), Some(orig_oid.as_str()));

        let preview = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview amend undo");
        assert_eq!(preview.action_kind, UndoActionKind::Amend);
        assert!(!preview.has_external_changes);

        let undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: preview.entry_id,
                revalidation_token: preview.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-amend".to_string(),
                expected_state_version: amended.state_version,
                expected_index_version: Some(amended.index_version),
            },
        )
        .await
        .expect("undo amend");
        assert_eq!(undone.snapshot.head_oid.as_deref(), Some(orig_oid.as_str()));
        let staged = h.run_git(&repo_dir, &["diff", "--cached", "--name-only"]);
        assert_eq!(staged, "extra.txt");
        assert_eq!(
            fs::read_to_string(repo_dir.join("extra.txt")).expect("read extra"),
            "amended payload\n"
        );
    });
}

#[test]
fn undo_d04_merge_fast_forward_and_merge_commit_and_conflict_not_pushed() {
    let h = IsolatedUndoHarness::new("turret-undo-merge");
    let repo_dir = h.init_seeded_repo("repo-merge");
    let base_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    // 1. fast-forward 分支 feature/ff
    h.run_git(&repo_dir, &["checkout", "-b", "feature/ff"]);
    fs::write(repo_dir.join("ff.txt"), "from ff\n").expect("write ff.txt");
    h.run_git(&repo_dir, &["add", "ff.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: ff"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 2. 分叉合并分支 feature/div
    h.run_git(&repo_dir, &["checkout", "-b", "feature/div"]);
    fs::write(repo_dir.join("div.txt"), "from div\n").expect("write div.txt");
    h.run_git(&repo_dir, &["add", "div.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: div"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // Fast-forward merge -> undo
        let ff_res = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "feature/ff".to_string(),
                no_fast_forward: false,
                operation_id: "op-merge-ff".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("ff merge");
        assert!(repo_dir.join("ff.txt").exists());
        assert_ne!(ff_res.snapshot.head_oid.as_deref(), Some(base_oid.as_str()));

        let pv_ff = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview ff undo");
        assert_eq!(pv_ff.action_kind, UndoActionKind::Merge);
        assert!(!pv_ff.has_external_changes);

        let undone_ff = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_ff.entry_id,
                revalidation_token: pv_ff.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-ff".to_string(),
                expected_state_version: ff_res.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo ff merge");
        assert_eq!(
            undone_ff.snapshot.head_oid.as_deref(),
            Some(base_oid.as_str())
        );
        assert!(!repo_dir.join("ff.txt").exists());

        // 普通 merge commit (--no-ff) -> undo
        let mc_res = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "feature/div".to_string(),
                no_fast_forward: true,
                operation_id: "op-merge-noff".to_string(),
                expected_state_version: undone_ff.snapshot.state_version,
            },
        )
        .await
        .expect("merge commit");
        assert!(repo_dir.join("div.txt").exists());

        let pv_mc = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview merge commit undo");
        let undone_mc = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_mc.entry_id,
                revalidation_token: pv_mc.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-noff".to_string(),
                expected_state_version: mc_res.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo merge commit");
        assert_eq!(
            undone_mc.snapshot.head_oid.as_deref(),
            Some(base_oid.as_str())
        );
        assert!(!repo_dir.join("div.txt").exists());

        // 构造冲突分支验证冲突失败时绝不入栈
        h.run_git(&repo_dir, &["checkout", "-b", "feature/conflict"]);
        fs::write(repo_dir.join("README.md"), "branch side\n").expect("write conflict branch");
        h.run_git(&repo_dir, &["add", "README.md"]);
        h.run_git(&repo_dir, &["commit", "-m", "conflict branch"]);
        h.run_git(&repo_dir, &["checkout", "main"]);
        fs::write(repo_dir.join("README.md"), "main side\n").expect("write conflict main");
        h.run_git(&repo_dir, &["add", "README.md"]);
        h.run_git(&repo_dir, &["commit", "-m", "conflict main"]);

        let snap_pre_conf = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let merge_err = repo_merge_branch_in_state(
            &h.state,
            MergeBranchRequest {
                repo_id: snap0.repo_id.clone(),
                source_ref: "feature/conflict".to_string(),
                no_fast_forward: false,
                operation_id: "op-merge-conflict".to_string(),
                expected_state_version: snap_pre_conf.state_version,
            },
        )
        .await
        .expect_err("conflicting merge must fail");
        assert_eq!(merge_err.code, AppErrorCode::RepoConflict);
        let undo_state = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state");
        assert!(
            !undo_state.can_undo,
            "failed merge must never push to undo stack"
        );
    });
}

#[test]
fn undo_d04_reset_soft_mixed_and_hard_restores_head_index_and_worktree() {
    let h = IsolatedUndoHarness::new("turret-undo-reset");
    let repo_dir = h.init_seeded_repo("repo-reset");
    let c1_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);
    fs::write(repo_dir.join("app.txt"), "committed v2\n").expect("write app.txt");
    h.run_git(&repo_dir, &["add", "app.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "feat: commit 2"]);
    let c2_oid = h.run_git(&repo_dir, &["rev-parse", "HEAD"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 1. Reset Soft -> Undo
        let soft = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Soft,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-reset-soft".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
        )
        .await
        .expect("reset soft");
        assert_eq!(soft.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
        let pv_soft = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview soft");
        assert_eq!(pv_soft.action_kind, UndoActionKind::ResetSoft);
        let u_soft = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_soft.entry_id,
                revalidation_token: pv_soft.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-soft".to_string(),
                expected_state_version: soft.snapshot.state_version,
                expected_index_version: Some(soft.snapshot.index_version),
            },
        )
        .await
        .expect("undo soft");
        assert_eq!(u_soft.snapshot.head_oid.as_deref(), Some(c2_oid.as_str()));

        // 2. Reset Mixed（含先前已暂存文件）-> Undo 恢复原 HEAD 与原 Index
        fs::write(repo_dir.join("staged_before_mixed.txt"), "keep staged\n")
            .expect("write staged_before_mixed");
        let ref_m = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st_m = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["staged_before_mixed.txt".to_string()],
                operation_id: "op-stage-mixed".to_string(),
                expected_state_version: ref_m.state_version,
                expected_index_version: ref_m.index_version,
            },
        )
        .await
        .expect("stage mixed");
        let mixed = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Mixed,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-reset-mixed".to_string(),
                expected_state_version: st_m.state_version,
                expected_index_version: st_m.index_version,
            },
        )
        .await
        .expect("reset mixed");
        let pv_m = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview mixed");
        assert_eq!(pv_m.action_kind, UndoActionKind::ResetMixed);
        let u_m = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_m.entry_id,
                revalidation_token: pv_m.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-mixed".to_string(),
                expected_state_version: mixed.snapshot.state_version,
                expected_index_version: Some(mixed.snapshot.index_version),
            },
        )
        .await
        .expect("undo mixed");
        assert_eq!(u_m.snapshot.head_oid.as_deref(), Some(c2_oid.as_str()));
        assert_eq!(
            h.run_git(&repo_dir, &["diff", "--cached", "--name-only"]),
            "staged_before_mixed.txt"
        );

        // 3. Reset Hard（同时带已暂存修改 + 未暂存 tracked 修改 + 未跟踪文件）-> Undo 完整还原全部三层状态
        fs::write(repo_dir.join("app.txt"), "unstaged precious edit\n").expect("edit app.txt");
        fs::write(repo_dir.join("untracked_keep.txt"), "do not touch\n").expect("write untracked");
        let ref_h = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh hard");
        let hard = repo_reset_commit_in_state(
            &h.state,
            ResetCommitRequest {
                repo_id: snap0.repo_id.clone(),
                target_commit_oid: c1_oid.clone(),
                mode: ResetMode::Hard,
                expected_head_oid: c2_oid.clone(),
                operation_id: "op-reset-hard".to_string(),
                expected_state_version: ref_h.state_version,
                expected_index_version: ref_h.index_version,
            },
        )
        .await
        .expect("reset hard");
        assert_eq!(hard.snapshot.head_oid.as_deref(), Some(c1_oid.as_str()));
        assert!(!repo_dir.join("app.txt").exists());
        assert!(!repo_dir.join("staged_before_mixed.txt").exists());

        let pv_h = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview hard");
        assert_eq!(pv_h.action_kind, UndoActionKind::ResetHard);
        assert!(!pv_h.has_external_changes);

        let u_h = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_h.entry_id,
                revalidation_token: pv_h.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-hard".to_string(),
                expected_state_version: hard.snapshot.state_version,
                expected_index_version: Some(hard.snapshot.index_version),
            },
        )
        .await
        .expect("undo hard");
        assert_eq!(u_h.snapshot.head_oid.as_deref(), Some(c2_oid.as_str()));
        assert_eq!(
            fs::read_to_string(repo_dir.join("app.txt")).expect("read restored app.txt"),
            "unstaged precious edit\n"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("staged_before_mixed.txt"))
                .expect("read restored staged_before_mixed"),
            "keep staged\n"
        );
        assert_eq!(
            h.run_git(&repo_dir, &["diff", "--cached", "--name-only"]),
            "staged_before_mixed.txt"
        );
        assert_eq!(
            fs::read_to_string(repo_dir.join("untracked_keep.txt")).expect("read untracked"),
            "do not touch\n"
        );
    });
}

#[test]
fn undo_d04_checkout_branch_and_delete_branch_with_upstream() {
    let h = IsolatedUndoHarness::new("turret-undo-branch");
    let repo_dir = h.init_seeded_repo("repo-branch");
    let rt = build_rt();

    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        let created = repo_branch_create_in_state(
            &h.state,
            BranchCreateRequest {
                repo_id: snap0.repo_id.clone(),
                name: "feature/topic".to_string(),
                start_point: None,
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-br-create".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect("create branch");

        // 配置本地 upstream 以便测试删除分支撤销时重建配置
        h.run_git(
            &repo_dir,
            &["config", "--local", "branch.feature/topic.remote", "origin"],
        );
        h.run_git(
            &repo_dir,
            &[
                "config",
                "--local",
                "branch.feature/topic.merge",
                "refs/heads/feature/topic",
            ],
        );
        let topic_oid = h.run_git(&repo_dir, &["rev-parse", "refs/heads/feature/topic"]);

        // 1. Checkout 分支 -> Undo 切回 main
        let switched = repo_checkout_ref_in_state(
            &h.state,
            CheckoutRefRequest {
                repo_id: snap0.repo_id.clone(),
                target_ref: "feature/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                expected_target_oid: None,
                operation_id: "op-checkout-topic".to_string(),
                expected_state_version: created.snapshot.state_version,
            },
        )
        .await
        .expect("checkout topic");
        assert_eq!(
            switched.snapshot.head_branch.as_deref(),
            Some("feature/topic")
        );

        let pv_co = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview checkout undo");
        assert_eq!(pv_co.action_kind, UndoActionKind::CheckoutBranch);
        assert!(!pv_co.has_external_changes);

        let u_co = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_co.entry_id,
                revalidation_token: pv_co.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-checkout".to_string(),
                expected_state_version: switched.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo checkout");
        assert_eq!(u_co.snapshot.head_branch.as_deref(), Some("main"));

        // 2. Delete 分支（含 upstream）-> Undo 重建分支引用及 upstream 配置
        let deleted = repo_branch_delete_in_state(
            &h.state,
            BranchDeleteRequest {
                repo_id: snap0.repo_id.clone(),
                name: "feature/topic".to_string(),
                force: true,
                expected_oid: Some(topic_oid.clone()),
                operation_id: "op-delete-topic".to_string(),
                expected_state_version: u_co.snapshot.state_version,
            },
        )
        .await
        .expect("delete branch");

        let pv_del = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview delete branch undo");
        assert_eq!(pv_del.action_kind, UndoActionKind::DeleteBranch);
        assert!(!pv_del.has_external_changes);

        let _u_del = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_del.entry_id,
                revalidation_token: pv_del.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-delete".to_string(),
                expected_state_version: deleted.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo branch delete");

        assert_eq!(
            h.run_git(&repo_dir, &["rev-parse", "refs/heads/feature/topic"]),
            topic_oid
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.feature/topic.remote"]
            ),
            "origin"
        );
        assert_eq!(
            h.run_git(
                &repo_dir,
                &["config", "--local", "--get", "branch.feature/topic.merge"]
            ),
            "refs/heads/feature/topic"
        );
    });
}

#[test]
fn undo_d04_drop_stash_restores_exact_oid_and_message() {
    let h = IsolatedUndoHarness::new("turret-undo-stash");
    let repo_dir = h.init_seeded_repo("repo-stash");
    let rt = build_rt();

    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        fs::write(repo_dir.join("README.md"), "stashed edit\n").expect("edit README");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let saved = repo_stash_save_in_state(
            &h.state,
            StashSaveRequest {
                repo_id: snap0.repo_id.clone(),
                message: Some("WIP important stash".to_string()),
                include_untracked: false,
                keep_index: false,
                operation_id: "op-stash-save".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stash save");
        let stash_oid = saved.created_stash_oid.clone().expect("stash oid");

        let dropped = repo_stash_drop_in_state(
            &h.state,
            StashDropRequest {
                repo_id: snap0.repo_id.clone(),
                expected_stash_oid: stash_oid.clone(),
                operation_id: "op-stash-drop".to_string(),
                expected_state_version: saved.snapshot.state_version,
                expected_index_version: saved.snapshot.index_version,
            },
        )
        .await
        .expect("stash drop");
        let empty_list = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list stashes");
        assert!(empty_list.stashes.is_empty());

        let pv = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview drop stash undo");
        assert_eq!(pv.action_kind, UndoActionKind::DropStash);
        assert!(!pv.has_external_changes);

        let _undone = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv.entry_id,
                revalidation_token: pv.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-stash-drop".to_string(),
                expected_state_version: dropped.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("undo stash drop");

        let restored_list = repo_list_stashes_in_state(
            &h.state,
            StashListRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("list restored stashes");
        assert_eq!(restored_list.stashes.len(), 1);
        assert_eq!(restored_list.stashes[0].stash_oid, stash_oid);
        assert!(
            restored_list.stashes[0]
                .message
                .contains("WIP important stash"),
            "restored stash message mismatch: {}",
            restored_list.stashes[0].message
        );
    });
}

#[test]
fn undo_d04_file_discard_and_hunk_discard_restore_exact_bytes_and_respect_size_limit() {
    let h = IsolatedUndoHarness::new("turret-undo-discard");
    let repo_dir = h.init_seeded_repo("repo-discard");
    fs::write(
        repo_dir.join("multi.txt"),
        "a1\na2\na3\na4\na5\na6\na7\na8\na9\na10\nb1\nb2\n",
    )
    .expect("write multi.txt");
    fs::write(repo_dir.join("del_me.txt"), "will delete in worktree\n").expect("write del_me.txt");
    h.run_git(&repo_dir, &["add", "multi.txt", "del_me.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "add multi and del_me"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 1. File Discard（同时覆盖 tracked 修改、tracked 删除与 untracked 文件）
        fs::write(repo_dir.join("README.md"), "modified tracked content\n").expect("edit README");
        fs::remove_file(repo_dir.join("del_me.txt")).expect("delete del_me.txt");
        fs::write(repo_dir.join("brand_new.txt"), "untracked gold\n").expect("write brand_new");

        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let prep = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "README.md".to_string(),
                    "del_me.txt".to_string(),
                    "brand_new.txt".to_string(),
                ],
            },
        )
        .await
        .expect("prepare discard");
        let discarded = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec![
                    "README.md".to_string(),
                    "del_me.txt".to_string(),
                    "brand_new.txt".to_string(),
                ],
                expected_targets: prep.expected_targets,
                operation_id: "op-file-discard".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
        )
        .await
        .expect("discard files");
        assert_eq!(
            fs::read_to_string(repo_dir.join("README.md")).expect("README restored"),
            "line1\nline2\n"
        );
        assert!(repo_dir.join("del_me.txt").exists());
        assert!(!repo_dir.join("brand_new.txt").exists());

        let pv_fd = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview file discard undo");
        assert_eq!(pv_fd.action_kind, UndoActionKind::FileDiscard);
        assert!(!pv_fd.has_external_changes);

        let u_fd = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_fd.entry_id,
                revalidation_token: pv_fd.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-file-discard".to_string(),
                expected_state_version: discarded.snapshot.state_version,
                expected_index_version: Some(discarded.snapshot.index_version),
            },
        )
        .await
        .expect("undo file discard");
        assert_eq!(
            fs::read_to_string(repo_dir.join("README.md")).expect("README undone"),
            "modified tracked content\n"
        );
        assert!(!repo_dir.join("del_me.txt").exists());
        assert_eq!(
            fs::read_to_string(repo_dir.join("brand_new.txt")).expect("brand_new undone"),
            "untracked gold\n"
        );

        // 2. Hunk Discard -> Undo 精确还原被丢弃的代码块
        let before_hunk = "A1_EDITED\na2\na3\na4\na5\na6\na7\na8\na9\na10\nb1\nB2_EDITED\n";
        fs::write(repo_dir.join("multi.txt"), before_hunk).expect("edit multi.txt");
        let ref_hd = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh before hunk");
        let diff = repo_get_diff_in_state(
            &h.state,
            DiffRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "multi.txt".to_string(),
                basis: DiffBasis::Unstaged,
                ignore_whitespace: false,
                state_version: ref_hd.state_version,
                index_version: ref_hd.index_version,
                request_id: Some("req-diff-hunk".to_string()),
                hunk_index: None,
                chunk_index: None,
                commit_oid: None,
                parent_oid: None,
            },
        )
        .await
        .expect("get diff");
        let after_hd = repo_apply_hunk_in_state(
            &h.state,
            ApplyHunkRequest {
                repo_id: snap0.repo_id.clone(),
                repo_path: "multi.txt".to_string(),
                basis: DiffBasis::Unstaged,
                action: HunkAction::Discard,
                hunk_index: 0,
                hunk_id: Some("hunk-0".to_string()),
                source_fingerprint: diff.source_fingerprint,
                ignore_whitespace: false,
                operation_id: "op-hunk-discard".to_string(),
                expected_state_version: ref_hd.state_version,
                expected_index_version: ref_hd.index_version,
            },
        )
        .await
        .expect("apply hunk discard");
        assert_ne!(
            fs::read_to_string(repo_dir.join("multi.txt")).expect("read after hunk"),
            before_hunk
        );

        let pv_hd = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview hunk discard undo");
        assert_eq!(pv_hd.action_kind, UndoActionKind::HunkDiscard);
        assert!(!pv_hd.has_external_changes);

        let _u_hd = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_hd.entry_id,
                revalidation_token: pv_hd.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-hunk-discard".to_string(),
                expected_state_version: after_hd.state_version,
                expected_index_version: Some(after_hd.index_version),
            },
        )
        .await
        .expect("undo hunk discard");
        assert_eq!(
            fs::read_to_string(repo_dir.join("multi.txt")).expect("read restored multi"),
            before_hunk
        );

        // 3. 大文件字节上限保护：调小上限后执行 Discard 应拒绝入栈并暴露可读中文跳过说明
        h.state.undo_stack.set_config(UndoStackConfig {
            max_entries_per_repo: 50,
            max_file_bytes: 32,
            max_entry_total_bytes: 64,
            max_repo_total_bytes: 256,
        });
        fs::write(repo_dir.join("README.md"), "x".repeat(128)).expect("write oversized edit");
        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh big");
        let prep_big = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
            },
        )
        .await
        .expect("prepare big");
        let _ = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                expected_targets: prep_big.expected_targets,
                operation_id: "op-discard-big".to_string(),
                expected_state_version: prep_big.state_version,
                expected_index_version: prep_big.index_version,
            },
        )
        .await
        .expect("discard big completes without OOM");

        let state_after_big = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after big");
        assert!(!state_after_big.can_undo);
        assert!(state_after_big
            .last_skipped_reason
            .as_deref()
            .is_some_and(|r| r.contains("超过撤销栈单文件备份上限")));
        let _ = u_fd;
    });
}

#[test]
fn undo_d04_external_changes_token_revalidation_multi_repo_isolation_and_no_remote_touch() {
    let h = IsolatedUndoHarness::new("turret-undo-guards");
    let bare_dir = h.root_path().join("remote.git");
    fs::create_dir_all(&bare_dir).expect("create bare dir");
    h.run_git(&bare_dir, &["init", "--bare", "-b", "main"]);

    let repo_a = h.init_seeded_repo("repo-a");
    let repo_b = h.init_seeded_repo("repo-b");
    h.run_git(
        &repo_a,
        &["remote", "add", "origin", &bare_dir.to_string_lossy()],
    );
    h.run_git(&repo_a, &["push", "-u", "origin", "main"]);
    let remote_refs_before = h.run_git(&bare_dir, &["show-ref"]);

    let rt = build_rt();
    rt.block_on(async {
        let snap_a =
            repo_open_in_state(&h.state, repo_a.to_string_lossy().into_owned(), None, None)
                .await
                .expect("open A");
        let snap_b =
            repo_open_in_state(&h.state, repo_b.to_string_lossy().into_owned(), None, None)
                .await
                .expect("open B");

        // 在 A 仓执行一次 File Discard
        fs::write(repo_a.join("README.md"), "version A before discard\n").expect("edit A");
        let _ = repo_get_snapshot_in_state(&h.state, snap_a.repo_id.clone())
            .await
            .expect("refresh A");
        let prep_a = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap_a.repo_id.clone(),
                paths: vec!["README.md".to_string()],
            },
        )
        .await
        .expect("prep A");
        let disc_a = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap_a.repo_id.clone(),
                paths: vec!["README.md".to_string()],
                expected_targets: prep_a.expected_targets,
                operation_id: "op-disc-a".to_string(),
                expected_state_version: prep_a.state_version,
                expected_index_version: prep_a.index_version,
            },
        )
        .await
        .expect("disc A");

        let pv_a_clean = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap_a.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview A clean");
        assert!(!pv_a_clean.has_external_changes);

        // 1. 多仓库隔离：拿 A 仓的 entryId 去 B 仓预览/执行必须拒绝，且绝不影响 A 仓备份
        let cross_preview_err = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap_b.repo_id.clone(),
                expected_entry_id: Some(pv_a_clean.entry_id.clone()),
            },
        )
        .await
        .expect_err("cross-repo preview must fail");
        assert_eq!(cross_preview_err.code, AppErrorCode::InvalidInput);

        let cross_exec_err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap_b.repo_id.clone(),
                entry_id: pv_a_clean.entry_id.clone(),
                revalidation_token: pv_a_clean.revalidation_token.clone(),
                allow_overwrite_external_changes: true,
                operation_id: "op-cross-exec".to_string(),
                expected_state_version: snap_b.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("cross-repo execute must fail");
        assert_eq!(cross_exec_err.code, AppErrorCode::InvalidInput);

        // 2. 外部修改工作区文件后，拿旧 token（即使 allowOverwriteExternalChanges=true）必须拒绝
        fs::write(repo_a.join("README.md"), "external edit #1\n").expect("ext edit 1");
        let stale_tok_err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap_a.repo_id.clone(),
                entry_id: pv_a_clean.entry_id.clone(),
                revalidation_token: pv_a_clean.revalidation_token.clone(),
                allow_overwrite_external_changes: true,
                operation_id: "op-stale-token".to_string(),
                expected_state_version: disc_a.snapshot.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("stale revalidation token must be rejected");
        assert_eq!(stale_tok_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read_to_string(repo_a.join("README.md")).expect("read untouched ext 1"),
            "external edit #1\n"
        );

        // 3. 重新预览检出外部二次修改，但未明确确认（allowOverwriteExternalChanges=false）必须拒绝并保留备份
        let pv_a_ext1 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap_a.repo_id.clone(),
                expected_entry_id: Some(pv_a_clean.entry_id.clone()),
            },
        )
        .await
        .expect("preview A ext1");
        assert!(pv_a_ext1.has_external_changes);
        assert!(pv_a_ext1.requires_overwrite_confirmation);
        assert!(pv_a_ext1
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::WorktreeFileModified));
        assert_ne!(pv_a_ext1.revalidation_token, pv_a_clean.revalidation_token);

        let ref_a1 = repo_get_snapshot_in_state(&h.state, snap_a.repo_id.clone())
            .await
            .expect("refresh A1");
        let unconfirmed_err = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap_a.repo_id.clone(),
                entry_id: pv_a_ext1.entry_id.clone(),
                revalidation_token: pv_a_ext1.revalidation_token.clone(),
                allow_overwrite_external_changes: false,
                operation_id: "op-unconfirmed-ext1".to_string(),
                expected_state_version: ref_a1.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("unconfirmed external change overwrite must fail");
        assert_eq!(unconfirmed_err.code, AppErrorCode::RepoConflict);

        // 4. 在外部又改动 Index 后，用 ext1 的旧 token 确认依然被拒；用最新 token 确认覆盖才恢复
        fs::write(repo_a.join("idx_ext.txt"), "external index\n").expect("write idx_ext");
        h.run_git(&repo_a, &["add", "idx_ext.txt"]);
        let ref_a2 = repo_get_snapshot_in_state(&h.state, snap_a.repo_id.clone())
            .await
            .expect("refresh A2");
        let after_idx_stale = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap_a.repo_id.clone(),
                entry_id: pv_a_ext1.entry_id.clone(),
                revalidation_token: pv_a_ext1.revalidation_token.clone(),
                allow_overwrite_external_changes: true,
                operation_id: "op-stale-after-idx".to_string(),
                expected_state_version: ref_a2.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect_err("token must invalidate after external index change");
        assert_eq!(after_idx_stale.code, AppErrorCode::StaleState);

        let pv_a_ext2 = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap_a.repo_id.clone(),
                expected_entry_id: Some(pv_a_clean.entry_id.clone()),
            },
        )
        .await
        .expect("preview A ext2");
        assert!(pv_a_ext2
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::IndexModified));

        let ref_a3 = repo_get_snapshot_in_state(&h.state, snap_a.repo_id.clone())
            .await
            .expect("refresh A3");
        let confirmed_exec = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap_a.repo_id.clone(),
                entry_id: pv_a_ext2.entry_id,
                revalidation_token: pv_a_ext2.revalidation_token,
                allow_overwrite_external_changes: true,
                operation_id: "op-confirm-overwrite".to_string(),
                expected_state_version: ref_a3.state_version,
                expected_index_version: None,
            },
        )
        .await
        .expect("confirmed undo with fresh token must succeed");
        assert!(confirmed_exec.overwrote_external_changes);
        assert_eq!(confirmed_exec.remaining_undo_count, 0);
        assert_eq!(
            fs::read_to_string(repo_a.join("README.md")).expect("read restored A"),
            "version A before discard\n"
        );

        // 5. 本地撤销绝不触碰远端：核对 bare 远端 refs 与开始前逐字节一致
        let remote_refs_after = h.run_git(&bare_dir, &["show-ref"]);
        assert_eq!(
            remote_refs_after, remote_refs_before,
            "local undo must never push or modify remote refs"
        );
    });
}

#[test]
fn undo_d04_failed_writes_never_push_and_external_ref_drift_and_untracked_dir_discard() {
    let h = IsolatedUndoHarness::new("turret-undo-failures-refs");
    let repo_dir = h.init_seeded_repo("repo-fail");

    // 准备一个未合并分支以触发普通删除失败
    h.run_git(&repo_dir, &["checkout", "-b", "feature/unmerged"]);
    fs::write(repo_dir.join("unmerged.txt"), "not merged\n").expect("write unmerged");
    h.run_git(&repo_dir, &["add", "unmerged.txt"]);
    h.run_git(&repo_dir, &["commit", "-m", "unmerged commit"]);
    h.run_git(&repo_dir, &["checkout", "main"]);

    // 在样仓默认 .git/hooks 目录配置固定失败的 pre-commit hook（D0 隔离模式锁定到 <common_dir>/hooks）
    let default_hooks_dir = repo_dir.join(".git").join("hooks");
    fs::create_dir_all(&default_hooks_dir).expect("create .git/hooks dir");
    let pre_commit = default_hooks_dir.join("pre-commit");

    let rt = build_rt();
    rt.block_on(async {
        let snap0 = repo_open_in_state(
            &h.state,
            repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open");

        // 1. 普通删除未合并分支失败 -> 绝不入栈
        let del_err = repo_branch_delete_in_state(
            &h.state,
            BranchDeleteRequest {
                repo_id: snap0.repo_id.clone(),
                name: "feature/unmerged".to_string(),
                force: false,
                expected_oid: None,
                operation_id: "op-del-unmerged".to_string(),
                expected_state_version: snap0.state_version,
            },
        )
        .await
        .expect_err("non-force delete of unmerged branch must fail");
        assert_eq!(del_err.code, AppErrorCode::GitCliFailed);

        // 2. Hook 阻止提交失败 -> 绝不入栈
        fs::write(
            &pre_commit,
            "#!/bin/sh\necho 'blocked by hook' >&2\nexit 1\n",
        )
        .expect("write failing hook");
        turret_lib::platform::set_executable_permissions(&pre_commit).expect("chmod +x hook");
        fs::write(repo_dir.join("hooked.txt"), "hook test\n").expect("write hooked");
        let ref1 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh");
        let st1 = repo_stage_paths_in_state(
            &h.state,
            StagePathsRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["hooked.txt".to_string()],
                operation_id: "op-stage-hooked".to_string(),
                expected_state_version: ref1.state_version,
                expected_index_version: ref1.index_version,
            },
        )
        .await
        .expect("stage hooked");
        let commit_err = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: blocked by hook".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-hook-fail".to_string(),
                expected_state_version: st1.state_version,
                expected_index_version: st1.index_version,
            },
        )
        .await
        .expect_err("failing hook commit must error");
        assert_eq!(commit_err.code, AppErrorCode::HookFailed);

        let undo_state = repo_get_undo_state_in_state(
            &h.state,
            UndoStateRequest {
                repo_id: snap0.repo_id.clone(),
            },
        )
        .await
        .expect("undo state after failures");
        assert!(!undo_state.can_undo);
        assert_eq!(undo_state.stack_depth, 0);

        // 移除失败 hook 后提交成功，再在外部推进 HEAD（产生新提交），验证预览检出 BranchRefMoved
        fs::remove_file(&pre_commit).expect("remove failing hook");
        let ref2 = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh 2");
        let c_ok = repo_commit_in_state(
            &h.state,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: commit before external ref move".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-commit-ok".to_string(),
                expected_state_version: ref2.state_version,
                expected_index_version: ref2.index_version,
            },
        )
        .await
        .expect("commit ok");
        let _ = c_ok;

        // 外部进程在 main 分支追加新提交
        fs::write(repo_dir.join("external_commit.txt"), "ext\n").expect("write ext commit");
        h.run_git(&repo_dir, &["add", "external_commit.txt"]);
        h.run_git(&repo_dir, &["commit", "-m", "external advance"]);

        let pv_ref_drift = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview ref drift");
        assert!(pv_ref_drift.has_external_changes);
        assert!(pv_ref_drift
            .external_changes
            .iter()
            .any(|c| c.kind == UndoExternalChangeKind::BranchRefMoved));

        // 3. 未跟踪目录 Discard -> 撤销精确重建目录与内部全部文件
        let untracked_dir = repo_dir.join("draft_dir");
        fs::create_dir_all(untracked_dir.join("nested")).expect("create draft_dir");
        fs::write(
            untracked_dir.join("nested").join("note.txt"),
            "nested gold\n",
        )
        .expect("write nested note");
        let _ = repo_get_snapshot_in_state(&h.state, snap0.repo_id.clone())
            .await
            .expect("refresh draft_dir");
        let prep_dir = repo_prepare_discard_files_in_state(
            &h.state,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["draft_dir".to_string()],
            },
        )
        .await
        .expect("prep draft_dir");
        let disc_dir = repo_discard_files_in_state(
            &h.state,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["draft_dir".to_string()],
                expected_targets: prep_dir.expected_targets,
                operation_id: "op-discard-dir".to_string(),
                expected_state_version: prep_dir.state_version,
                expected_index_version: prep_dir.index_version,
            },
        )
        .await
        .expect("discard draft_dir");
        assert!(!untracked_dir.exists());

        let pv_dir = repo_preview_undo_in_state(
            &h.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview draft_dir undo");
        let _ = repo_execute_undo_in_state(
            &h.state,
            ExecuteUndoRequest {
                repo_id: snap0.repo_id.clone(),
                entry_id: pv_dir.entry_id,
                revalidation_token: pv_dir.revalidation_token,
                allow_overwrite_external_changes: false,
                operation_id: "op-undo-dir".to_string(),
                expected_state_version: disc_dir.snapshot.state_version,
                expected_index_version: Some(disc_dir.snapshot.index_version),
            },
        )
        .await
        .expect("undo draft_dir discard");
        assert_eq!(
            fs::read_to_string(untracked_dir.join("nested").join("note.txt"))
                .expect("read restored nested note"),
            "nested gold\n"
        );
    });
}

#[path = "wave_20_undo_r2/p0_regressions.rs"]
mod p0_regressions;

#[path = "wave_20_undo_r2/p1_p2_regressions.rs"]
mod p1_p2_regressions;

#[path = "wave_20_undo_r2/r3_regressions.rs"]
mod r3_regressions;

#[path = "wave_20_undo_r2/r4_regressions.rs"]
mod r4_regressions;

#[path = "wave_20_undo_r2/r5_regressions.rs"]
mod r5_regressions;
