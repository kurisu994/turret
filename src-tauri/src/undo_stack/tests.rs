//! `undo_stack` 核心单元回归测试：容量上限淘汰、精确字节预算、同路径换仓物理身份隔离、错误不留过期栈顶、
//! 引用探测拒吞错（P0-07）、批量 Discard 零窗口指纹（P0-09）、多文件逐项护栏（P0-11）、Commit 捕获校验时序（P1-02）与旧版 Git 部分克隆离线拒绝（P1-12）

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::fs_safe::{
    probe_worktree_entry_fingerprint_sync, restore_worktree_files_guarded_async, sha256_bytes_hex,
    WorktreeRestoreGuard,
};
use super::git_exec::{
    ensure_offline_promisor_safe_for_undo, read_exact_ref_state_readonly,
    set_simulated_undo_git_version_for_test, UndoProbeContext,
};
use super::types::{
    CapturedBranchConfigEntry, CapturedFileUndoItem, CapturedHeadState, CapturedIndexSnapshot,
    CapturedWorktreeEntryState, MergeAffectedPath, MergePathRestorePlan, UndoPayload, UndoRecord,
};
use super::{UndoStackConfig, UndoStackStore};

/// 串行化共享全局静态测试钩子的所有 undo_stack 单元回归（r3_tests 与 r4_tests 共用，避免多线程互相串扰）
static GLOBAL_UNDO_HOOK_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
use crate::env_fix::{CancellationToken, EnvFixState, ProcessRunner};
use crate::git::cli_writer::{
    commit_internal, discard_files_with_hooks, prepare_discard_files, DiscardTestHooks,
};
use crate::ipc::{
    AppErrorCode, CommitRequest, DiscardFilesRequest, PrepareDiscardFilesRequest, UndoActionKind,
    UndoExternalChangeKind, UndoPreviewRequest,
};
use crate::platform::{self, ExclusiveTempDir, FileIdentity, TrashTarget};
use crate::repo_manager::RepoPhysicalIdentity;
use crate::AppState;

fn make_identity(seed: u64) -> RepoPhysicalIdentity {
    RepoPhysicalIdentity {
        worktree_identity: FileIdentity {
            volume_id: 1,
            file_id_high: 0,
            file_id_low: seed,
        },
        git_dir_identity: FileIdentity {
            volume_id: 1,
            file_id_high: 0,
            file_id_low: seed + 10_000,
        },
        common_dir_identity: FileIdentity {
            volume_id: 1,
            file_id_high: 0,
            file_id_low: seed + 20_000,
        },
    }
}

fn make_dummy_record(
    repo_id: &str,
    git_dir: &str,
    identity: RepoPhysicalIdentity,
    entry_id: &str,
    approx_bytes: usize,
) -> UndoRecord {
    UndoRecord {
        entry_id: entry_id.to_string(),
        repo_id: repo_id.to_string(),
        canonical_git_dir: PathBuf::from(git_dir),
        canonical_worktree_root: PathBuf::from(git_dir),
        physical_identity: identity,
        action_kind: UndoActionKind::DeleteBranch,
        summary: format!("删除分支「{entry_id}」"),
        created_at_ms: 1_700_000_000_000,
        payload: UndoPayload::DeleteBranch {
            branch_name: "feature/test".to_string(),
            full_ref: "refs/heads/feature/test".to_string(),
            deleted_oid: "1".repeat(40),
            pre_config_entries: vec![CapturedBranchConfigEntry {
                key: "branch.feature/test.remote".to_string(),
                value: Some("origin".to_string()),
            }],
            post_config_entries: Vec::new(),
        },
        approx_bytes,
    }
}

fn build_unit_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build unit tokio runtime")
}

struct UnitRepoFixture {
    _root: ExclusiveTempDir,
    repo_dir: PathBuf,
    trash_dir: PathBuf,
    git_home: PathBuf,
    global_cfg: PathBuf,
    state: AppState,
}

impl UnitRepoFixture {
    fn new(prefix: &str) -> Self {
        Self::new_with_seed(prefix, true)
    }

    fn new_unborn(prefix: &str) -> Self {
        Self::new_with_seed(prefix, false)
    }

    fn new_with_seed(prefix: &str, seed_initial_commit: bool) -> Self {
        let root = ExclusiveTempDir::new(prefix).expect("create unit temp root");
        let app_data_dir = root.path().join("app-data");
        let repo_dir = root.path().join("repo");
        let trash_dir = root.path().join("trash");
        let git_home = root.path().join("git-home");
        let global_cfg = root.path().join("global.gitconfig");
        let empty_hooks = root.path().join("empty-hooks");

        fs::create_dir_all(&app_data_dir).expect("mkdir app-data");
        fs::create_dir_all(&repo_dir).expect("mkdir repo");
        fs::create_dir_all(&trash_dir).expect("mkdir trash");
        fs::create_dir_all(&git_home).expect("mkdir home");
        fs::create_dir_all(&empty_hooks).expect("mkdir hooks");
        fs::write(&global_cfg, b"").expect("write cfg");

        let state = AppState::with_data_dir(&app_data_dir);
        state.set_git_env_overrides(vec![
            (OsString::from("HOME"), git_home.as_os_str().to_os_string()),
            (
                OsString::from("USERPROFILE"),
                git_home.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                global_cfg.as_os_str().to_os_string(),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
            (OsString::from("GIT_AUTHOR_NAME"), OsString::from("Turret Unit")),
            (
                OsString::from("GIT_AUTHOR_EMAIL"),
                OsString::from("unit@turret.local"),
            ),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_NAME"),
                OsString::from("Turret Unit"),
            ),
            (
                OsString::from("GIT_COMMITTER_EMAIL"),
                OsString::from("unit@turret.local"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ]);

        let fx = Self {
            _root: root,
            repo_dir,
            trash_dir,
            git_home,
            global_cfg,
            state,
        };
        fx.run_git(&["init", "-b", "main"]);
        fx.run_git(&["config", "user.name", "Turret Unit"]);
        fx.run_git(&["config", "user.email", "unit@turret.local"]);
        fx.run_git(&["config", "commit.gpgsign", "false"]);
        fx.run_git(&["config", "core.hooksPath", &empty_hooks.to_string_lossy()]);
        if seed_initial_commit {
            fs::write(fx.repo_dir.join("a.txt"), "base-a\n").expect("write a.txt");
            fs::write(fx.repo_dir.join("b.txt"), "base-b\n").expect("write b.txt");
            fx.run_git(&["add", "a.txt", "b.txt"]);
            fx.run_git(&["commit", "-m", "chore: seed"]);
        }
        fx
    }

    fn run_git(&self, args: &[&str]) -> String {
        run_git_in_dir(&self.repo_dir, &self.git_home, &self.global_cfg, args)
    }

    fn probe_ctx(&self) -> UndoProbeContext {
        let canon = fs::canonicalize(&self.repo_dir).expect("canonicalize repo");
        UndoProbeContext {
            worktree_root: canon.clone(),
            git_dir: canon.join(".git"),
            common_dir: canon.join(".git"),
            env_state: EnvFixState::new(),
            extra_envs: self.state.repo_manager.git_env_overrides(),
            operation_id: Some("unit-probe".to_string()),
        }
    }
}

fn run_git_in_dir(cwd: &Path, git_home: &Path, global_cfg: &Path, args: &[&str]) -> String {
    let env_state = EnvFixState::new();
    let runner = ProcessRunner::new(env_state.clone());
    let os_args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    // R2-22：统一通过 ProcessRunner::build_git_std_command 应用平台进程标志（含 Windows CREATE_NO_WINDOW）
    let mut cmd = runner.build_git_std_command(
        None,
        &os_args,
        Some(cwd),
        platform::AuthMode::BackgroundNonInteractive,
        platform::PathResolutionMode::BuiltinFastPaths,
    );
    platform::strip_inherited_git_env(&mut cmd);
    cmd.env("PATH", env_state.merged_path_env())
        .env("HOME", git_home)
        .env("USERPROFILE", git_home)
        .env("GIT_CONFIG_GLOBAL", global_cfg)
        .env("GIT_CONFIG_SYSTEM", global_cfg)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_AUTHOR_NAME", "Turret Unit")
        .env("GIT_AUTHOR_EMAIL", "unit@turret.local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_NAME", "Turret Unit")
        .env("GIT_COMMITTER_EMAIL", "unit@turret.local")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    let out = cmd.output().expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn undo_stack_enforces_bounded_entry_capacity_and_evicts_oldest() {
    let store = UndoStackStore::with_config(UndoStackConfig {
        max_entries_per_repo: 3,
        max_file_bytes: 1024,
        max_entry_total_bytes: 2048,
        max_repo_total_bytes: 8192,
    });
    let dir = PathBuf::from("/tmp/repo-cap/.git");
    let id = make_identity(101);
    for idx in 1..=5 {
        store
            .push_record(make_dummy_record(
                "repo-cap",
                "/tmp/repo-cap/.git",
                id,
                &format!("entry-{idx}"),
                256,
            ))
            .expect("push within budget");
    }

    let state = store.get_repo_state("repo-cap", &dir, id);
    assert!(state.can_undo);
    assert_eq!(state.stack_depth, 3);
    assert_eq!(state.max_stack_depth, 3);
    assert_eq!(
        state.top_entry.as_ref().map(|e| e.entry_id.as_str()),
        Some("entry-5")
    );

    // 预览多次读取共享不可变 Arc<UndoRecord>，零深拷贝（P1-11）
    let peek1 = store
        .peek_top_checked("repo-cap", &dir, id, Some("entry-5"))
        .expect("peek 1");
    let peek2 = store
        .peek_top_checked("repo-cap", &dir, id, Some("entry-5"))
        .expect("peek 2");
    assert!(Arc::ptr_eq(&peek1, &peek2));

    // 已被淘汰的最旧记录 entry-1 / entry-2 不再被视为栈顶
    let err = store
        .peek_top_checked("repo-cap", &dir, id, Some("entry-1"))
        .expect_err("evicted entry must be rejected");
    assert_eq!(err.code, AppErrorCode::StaleState);
}

#[test]
fn undo_stack_rejects_oversized_file_or_entry_and_clears_stale_top_on_skip() {
    let store = UndoStackStore::with_config(UndoStackConfig {
        max_entries_per_repo: 10,
        max_file_bytes: 1024,
        max_entry_total_bytes: 2048,
        max_repo_total_bytes: 4096,
    });
    let dir = PathBuf::from("/tmp/repo-big/.git");
    let id = make_identity(202);

    // 先压入一条旧记录，随后触发超限跳过，必须清理过期栈顶（P1-08）
    store
        .push_record(make_dummy_record(
            "repo-big",
            "/tmp/repo-big/.git",
            id,
            "entry-old",
            256,
        ))
        .expect("push initial entry");

    let file_err = store
        .check_file_size_within_limit("assets/huge.bin", 2048)
        .expect_err("oversized file must be rejected");
    assert_eq!(file_err.code, AppErrorCode::InvalidInput);
    assert!(
        file_err.message.contains("超过撤销栈单文件备份上限"),
        "expected readable Chinese message, got: {}",
        file_err.message
    );

    let entry_err = store
        .push_record(make_dummy_record(
            "repo-big",
            "/tmp/repo-big/.git",
            id,
            "entry-oversized",
            3000,
        ))
        .expect_err("oversized entry must be rejected");
    assert_eq!(entry_err.code, AppErrorCode::InvalidInput);
    assert!(entry_err.message.contains("超过单条撤销记录内存上限"));

    let state = store.get_repo_state("repo-big", &dir, id);
    assert!(
        !state.can_undo,
        "超限跳过后绝不能继续展示更早的过期栈顶（P1-08）"
    );
    assert_eq!(state.stack_depth, 0);
    assert!(state
        .last_skipped_reason
        .as_deref()
        .is_some_and(|msg| msg.contains("超过单条撤销记录内存上限")));
}

#[test]
fn undo_stack_strictly_isolates_multiple_repos_and_same_path_replaced_repos() {
    let store = UndoStackStore::new();
    let dir_a = PathBuf::from("/tmp/repo-a/.git");
    let dir_b = PathBuf::from("/tmp/repo-b/.git");
    let id_a = make_identity(301);
    let id_b = make_identity(302);
    // 同一规范路径换仓后的新物理身份（P1-01）
    let id_a_replaced = make_identity(999);

    store
        .push_record(make_dummy_record(
            "repo-a",
            "/tmp/repo-a/.git",
            id_a,
            "entry-a-1",
            256,
        ))
        .expect("push repo a");
    store
        .push_record(make_dummy_record(
            "repo-b",
            "/tmp/repo-b/.git",
            id_b,
            "entry-b-1",
            256,
        ))
        .expect("push repo b");

    // 同一路径换仓后物理身份变化：新仓栈为空，且旧仓 entryId 被明确拒绝（P1-01）
    let replaced_state = store.get_repo_state("repo-a", &dir_a, id_a_replaced);
    assert!(!replaced_state.can_undo);
    assert_eq!(replaced_state.stack_depth, 0);
    let replaced_err = store
        .peek_top_checked("repo-a", &dir_a, id_a_replaced, Some("entry-a-1"))
        .expect_err("same-path replaced repo must reject old repo instance entryId");
    assert_eq!(replaced_err.code, AppErrorCode::InvalidInput);
    assert!(
        replaced_err.message.contains("旧物理仓库实例") || replaced_err.message.contains("已发生换仓"),
        "unexpected error message: {}",
        replaced_err.message
    );

    // 用 repo-b 的 entryId 查询 repo-a 必须显式报错且绝不修改任一仓库的栈
    let cross_err = store
        .peek_top_checked("repo-a", &dir_a, id_a, Some("entry-b-1"))
        .expect_err("cross-repo entry_id must be rejected");
    assert_eq!(cross_err.code, AppErrorCode::InvalidInput);
    assert!(cross_err.message.contains("属于其他仓库"));

    // 弹出 repo-a 后，repo-b 栈完整不受影响
    let (popped, rem_a, next_a) = store
        .pop_top_if_matches("repo-a", &dir_a, id_a, "entry-a-1")
        .expect("pop repo-a top");
    assert_eq!(popped.entry_id, "entry-a-1");
    assert_eq!(rem_a, 0);
    assert!(next_a.is_none());

    let state_b = store.get_repo_state("repo-b", &dir_b, id_b);
    assert!(state_b.can_undo);
    assert_eq!(state_b.stack_depth, 1);
    assert_eq!(
        state_b.top_entry.as_ref().map(|e| e.entry_id.as_str()),
        Some("entry-b-1")
    );
}

#[test]
fn undo_stack_exact_memory_budget_accounts_for_long_merge_paths_not_fixed_estimate() {
    // P1-11：大量长路径的 Merge 载荷必须按实际持有字节统计，绝不按 160B 固定值漏估
    let long_seg = "very-long-directory-segment-".repeat(20);
    let mut affected_paths = Vec::new();
    for i in 0..100 {
        let path = format!("{long_seg}/file-{i:04}.txt");
        affected_paths.push(MergeAffectedPath {
            raw_path_bytes: path.as_bytes().to_vec(),
            display_path: path,
            plan: MergePathRestorePlan::RemoveAddedPath {
                post_fingerprint: super::types::CapturedWorktreeEntryFingerprint::Missing,
            },
        });
    }
    let payload = UndoPayload::Merge {
        source_ref: "feature/big".to_string(),
        pre_head: CapturedHeadState::Branch {
            branch_ref: "refs/heads/main".to_string(),
            short_name: "main".to_string(),
            oid: "1".repeat(40),
        },
        pre_index: CapturedIndexSnapshot {
            entries: Vec::new(),
            sha256_hex: "0".repeat(64),
            entry_count: 0,
        },
        post_head: CapturedHeadState::Branch {
            branch_ref: "refs/heads/main".to_string(),
            short_name: "main".to_string(),
            oid: "2".repeat(40),
        },
        post_index_sha256: "3".repeat(64),
        affected_paths,
    };
    let exact = payload.exact_bytes();
    assert!(
        exact > 110_000,
        "exact_bytes must count real path buffers, got {exact}"
    );

    let store = UndoStackStore::with_config(UndoStackConfig {
        max_entries_per_repo: 10,
        max_file_bytes: 64 * 1024,
        max_entry_total_bytes: 64 * 1024,
        max_repo_total_bytes: 128 * 1024,
    });
    let id = make_identity(404);
    let rec = UndoRecord {
        entry_id: "merge-huge-paths".to_string(),
        repo_id: "repo-merge-mem".to_string(),
        canonical_git_dir: PathBuf::from("/tmp/repo-merge-mem/.git"),
        canonical_worktree_root: PathBuf::from("/tmp/repo-merge-mem"),
        physical_identity: id,
        action_kind: UndoActionKind::Merge,
        summary: "合并分支「feature/big」".to_string(),
        created_at_ms: 1_700_000_000_000,
        payload,
        approx_bytes: exact,
    };
    let err = store
        .push_record(rec)
        .expect_err("over-budget long-path Merge payload must be rejected");
    assert_eq!(err.code, AppErrorCode::InvalidInput);
    assert!(err.message.contains("超过单条撤销记录内存上限"));
}

#[test]
fn undo_stack_reserves_wave3a_line_discard_variant_and_summary_metadata() {
    let store = UndoStackStore::new();
    let dir = PathBuf::from("/tmp/repo-line/.git");
    let id = make_identity(505);
    let mut rec = make_dummy_record("repo-line", "/tmp/repo-line/.git", id, "entry-line-1", 512);
    rec.action_kind = UndoActionKind::LineDiscard;
    rec.summary = "丢弃「src/main.rs」中 3 行更改".to_string();
    store.push_record(rec).expect("push line discard entry");

    let state = store.get_repo_state("repo-line", &dir, id);
    assert!(state.can_undo);
    let top = state.top_entry.expect("top entry");
    assert_eq!(top.action_kind, UndoActionKind::LineDiscard);
    assert_eq!(top.action_kind.display_label(), "丢弃行更改");
}

#[test]
fn undo_p0_07_ref_probe_error_is_never_swallowed_as_missing_or_unborn() {
    let fx = UnitRepoFixture::new("turret-undo-p007");
    let rt = build_unit_rt();
    rt.block_on(async {
        // 损坏的 git_dir（非合法仓库目录）必须报错，绝不允许吞成 ExactRefState::Missing
        let broken_dir = fx._root.path().join("not-a-git-dir");
        fs::create_dir_all(&broken_dir).expect("mkdir broken");
        let broken_ctx = UndoProbeContext {
            worktree_root: broken_dir.clone(),
            git_dir: broken_dir.clone(),
            common_dir: broken_dir,
            env_state: EnvFixState::new(),
            extra_envs: fx.state.repo_manager.git_env_overrides(),
            operation_id: Some("op-p007".to_string()),
        };
        let err = read_exact_ref_state_readonly(&broken_ctx, "refs/heads/main", None)
            .await
            .expect_err("corrupted gitdir ref probe must return Err, never Missing");
        assert_eq!(err.code, AppErrorCode::GitCliFailed);

        // 正常仓探测确凿不存在的引用才允许返回 Missing
        let ok_ctx = fx.probe_ctx();
        let missing = read_exact_ref_state_readonly(&ok_ctx, "refs/heads/does-not-exist", None)
            .await
            .expect("confirmed missing ref");
        assert_eq!(missing, super::types::ExactRefState::Missing);
    });
}

#[test]
fn undo_p0_09_batch_discard_captures_per_item_post_fingerprint_before_next_item_runs() {
    let fx = UnitRepoFixture::new("turret-undo-p009");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = crate::commands::repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open repo");
        fs::write(fx.repo_dir.join("a.txt"), "dirty-a\n").expect("edit a.txt");
        fs::write(fx.repo_dir.join("b.txt"), "dirty-b\n").expect("edit b.txt");
        let _ = crate::commands::repo_get_snapshot_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("refresh");

        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("get repo handle");
        let prep = prepare_discard_files(
            &handle,
            PrepareDiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
            },
            None,
        )
        .await
        .expect("prepare discard");

        // 关键窗口复现：在 item 0 (a.txt) 刚刚恢复完成、item 1 (b.txt) 开始前，外部编辑器立刻重保存 a.txt！
        let a_path = fx.repo_dir.join("a.txt");
        let mut hooks = DiscardTestHooks::default();
        hooks.before_restore_item = Some(Box::new(move |idx| {
            if idx == 1 {
                fs::write(&a_path, "editor-resaved-during-batch\n")
                    .expect("simulate editor save on item 0 before item 1");
            }
        }));

        let _res = discard_files_with_hooks(
            &handle,
            DiscardFilesRequest {
                repo_id: snap0.repo_id.clone(),
                paths: vec!["a.txt".to_string(), "b.txt".to_string()],
                expected_targets: prep.expected_targets,
                operation_id: "op-p009-batch".to_string(),
                expected_state_version: prep.state_version,
                expected_index_version: prep.index_version,
            },
            TrashTarget::IsolatedDir(fx.trash_dir.clone()),
            None,
            hooks,
        )
        .await
        .expect("batch discard succeeds");

        // 若未逐项记录零窗口指纹，预览会把 "editor-resaved-during-batch" 误当正常写后状态而漏报！
        let preview = crate::commands::repo_preview_undo_in_state(
            &fx.state,
            UndoPreviewRequest {
                repo_id: snap0.repo_id.clone(),
                expected_entry_id: None,
            },
        )
        .await
        .expect("preview after batch discard");
        assert!(
            preview.has_external_changes,
            "P0-09: editor save on item 0 during batch must be detected as external change"
        );
        assert!(preview.external_changes.iter().any(|c| {
            c.kind == UndoExternalChangeKind::WorktreeFileModified && c.target == "a.txt"
        }));
    });
}

#[test]
fn undo_p0_11_multi_file_restore_stops_on_cancel_session_close_and_per_item_drift() {
    let fx = UnitRepoFixture::new("turret-undo-p011");
    let rt = build_unit_rt();
    rt.block_on(async {
        let snap0 = crate::commands::repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open repo");
        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("get repo handle");
        let session_token = handle.session_token();

        let make_item = |name: &str, restore_bytes: &[u8]| -> CapturedFileUndoItem {
            let full = fx.repo_dir.join(name);
            let perms = fs::metadata(&full).expect("meta").permissions();
            let mode = platform::permissions_mode_fingerprint(&perms);
            let live_fp =
                probe_worktree_entry_fingerprint_sync(&fx.repo_dir, name.as_bytes()).expect("fp");
            CapturedFileUndoItem {
                repo_path: name.to_string(),
                raw_path_bytes: name.as_bytes().to_vec(),
                display_path: name.to_string(),
                is_tracked: true,
                pre_state: CapturedWorktreeEntryState::RegularFile {
                    content: restore_bytes.to_vec(),
                    content_sha256: sha256_bytes_hex(restore_bytes),
                    permissions_mode: mode,
                    permissions: perms,
                    xattrs: Vec::new(),
                    acl: None,
                    acl_sha256: None,
                },
                post_fingerprint: live_fp,
                trashed_path: None,
            }
        };

        let items = vec![
            make_item("a.txt", b"restored-a\n"),
            make_item("b.txt", b"restored-b\n"),
        ];
        let mut expected_fps = HashMap::new();
        for item in &items {
            expected_fps.insert(item.raw_path_bytes.clone(), item.post_fingerprint.clone());
        }

        // 1. 取消令牌已触发 -> 立即停止且不覆盖任何文件
        let cancel = CancellationToken::new();
        cancel.cancel();
        let guard_cancel = WorktreeRestoreGuard::new(
            &handle,
            &session_token,
            "op-p011-cancel".to_string(),
            Some(cancel),
            expected_fps.clone(),
        );
        let cancel_err = restore_worktree_files_guarded_async(guard_cancel, items.clone())
            .await
            .expect_err("pre-cancelled restore must stop immediately");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("a.txt")).expect("read a"),
            "base-a\n"
        );
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("b.txt")).expect("read b"),
            "base-b\n"
        );

        // 2. 第 2 项在逐项恢复前发生实时漂移 -> 第 1 项已完成，处理第 2 项前立刻停止且保留第 2 项最新盘面
        fs::write(fx.repo_dir.join("b.txt"), "live-edit-during-restore\n").expect("drift b.txt");
        let guard_drift = WorktreeRestoreGuard::new(
            &handle,
            &session_token,
            "op-p011-drift".to_string(),
            None,
            expected_fps.clone(),
        );
        let drift_err = restore_worktree_files_guarded_async(guard_drift, items.clone())
            .await
            .expect_err("live drift on second item must halt restore");
        assert_eq!(drift_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("a.txt")).expect("a completed"),
            "restored-a\n"
        );
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("b.txt")).expect("b protected"),
            "live-edit-during-restore\n"
        );

        // 3. 真实关闭仓库会话 -> 立刻停止，绝不写入
        crate::commands::repo_close_in_state(&fx.state, snap0.repo_id.clone())
            .await
            .expect("close repo session");
        let guard_closed = WorktreeRestoreGuard::new(
            &handle,
            &session_token,
            "op-p011-closed".to_string(),
            None,
            HashMap::new(),
        );
        let closed_err = restore_worktree_files_guarded_async(guard_closed, items)
            .await
            .expect_err("closed session must halt restore");
        assert_eq!(closed_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read_to_string(fx.repo_dir.join("b.txt")).expect("b still protected"),
            "live-edit-during-restore\n"
        );
    });
}

#[test]
fn undo_p1_02_commit_final_check_catches_external_staging_after_undo_capture() {
    let fx = UnitRepoFixture::new("turret-undo-p102");
    let rt = build_unit_rt();
    rt.block_on(async {
        fs::write(fx.repo_dir.join("a.txt"), "planned staged edit\n").expect("edit a.txt");
        fx.run_git(&["add", "a.txt"]);
        let snap0 = crate::commands::repo_open_in_state(
            &fx.state,
            fx.repo_dir.to_string_lossy().into_owned(),
            None,
            None,
        )
        .await
        .expect("open repo");
        let handle = fx
            .state
            .repo_manager
            .get_handle(&snap0.repo_id)
            .expect("handle");

        // 模拟在 undo_pre 捕获之后、最终 HEAD/Index 校验之前，外部 IDE 新增暂存了 b.txt
        let repo_dir_clone = fx.repo_dir.clone();
        let git_home_clone = fx.git_home.clone();
        let global_cfg_clone = fx.global_cfg.clone();
        let err = commit_internal(
            &handle,
            CommitRequest {
                repo_id: snap0.repo_id.clone(),
                subject: "feat: must reject sneaky staging".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p102".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
            None,
            Some(Box::new(move || {
                fs::write(repo_dir_clone.join("b.txt"), "sneaky extra staged\n")
                    .expect("write sneaky b.txt");
                run_git_in_dir(
                    &repo_dir_clone,
                    &git_home_clone,
                    &global_cfg_clone,
                    &["add", "b.txt"],
                );
            })),
        )
        .await
        .expect_err("P1-02: external staging after undo capture must be rejected before git commit");
        assert_eq!(err.code, AppErrorCode::StaleState);
    });
}

#[test]
fn undo_p1_12_blocks_partial_clone_promisor_repo_under_git_2_44_and_allows_2_45() {
    let fx = UnitRepoFixture::new("turret-undo-p112");
    fx.run_git(&["config", "--local", "extensions.partialclone", "origin"]);
    fx.run_git(&["config", "--local", "remote.origin.promisor", "true"]);

    let rt = build_unit_rt();
    rt.block_on(async {
        let pctx = fx.probe_ctx();
        set_simulated_undo_git_version_for_test(Some(Some((2, 44))));
        let block_res = ensure_offline_promisor_safe_for_undo(&pctx, None).await;
        set_simulated_undo_git_version_for_test(Some(Some((2, 45))));
        let allow_res = ensure_offline_promisor_safe_for_undo(&pctx, None).await;
        set_simulated_undo_git_version_for_test(None);

        let err = block_res.expect_err("Git 2.44 must refuse promisor undo offline");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert!(
            err.message.contains("2.45"),
            "expected readable Chinese Git 2.45 requirement, got: {}",
            err.message
        );
        allow_res.expect("Git 2.45+ supports reliable GIT_NO_LAZY_FETCH");
    });
}

#[path = "r3_tests.rs"]
mod r3_tests;

#[path = "r4_tests.rs"]
mod r4_tests;

#[path = "r5_tests.rs"]
mod r5_tests;
