use super::*;
use crate::git::reader::{compute_index_fingerprint, scan_repo_snapshot};
use crate::ipc::AppErrorCode;
use crate::platform::PlatformTarget;
use crate::repo_manager::RepoManager;

fn build_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// 完全隔离的测试 Git 仓库辅助（自动使用独立空 gitconfig 与临时目录，Drop 自动清理）
struct IsolatedTestRepo {
    dir: ExclusiveTempDir,
    repo_path: PathBuf,
    empty_gitconfig: PathBuf,
    env_state: EnvFixState,
    commit_seq: u64,
}

impl IsolatedTestRepo {
    fn new_unborn(prefix: &str) -> Self {
        let dir = ExclusiveTempDir::new_or_panic(prefix);
        let repo_path = dir.path().join("repo");
        let empty_gitconfig = dir.path().join("empty.gitconfig");
        fs::create_dir_all(&repo_path).expect("create repo dir");
        fs::write(&empty_gitconfig, b"").expect("create empty gitconfig");
        let env_state = EnvFixState::new();
        let repo = Self {
            dir,
            repo_path,
            empty_gitconfig,
            env_state,
            commit_seq: 0,
        };
        repo.run_git_ok(&["init", "-b", "main"]);
        repo
    }

    fn path(&self) -> &Path {
        &self.repo_path
    }

    fn temp_root(&self) -> &Path {
        self.dir.path()
    }

    fn write_file(&self, rel: &str, content: &[u8]) {
        let full = self.repo_path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write test repo file");
    }

    fn build_git_cmd_in(&self, cwd: &Path, args: &[&str]) -> std::process::Command {
        let git_bin = self.env_state.resolve_git_program(None);
        let mut cmd = std::process::Command::new(git_bin);
        platform::strip_inherited_git_env(&mut cmd);
        let ts = 1_700_000_000u64 + self.commit_seq;
        let date = format!("{ts} +0000");
        cmd.current_dir(cwd)
            .env("GIT_DEFAULT_HASH", "sha1")
            .env("GIT_CONFIG_GLOBAL", &self.empty_gitconfig)
            .env("GIT_CONFIG_SYSTEM", &self.empty_gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Turret Context Test")
            .env("GIT_AUTHOR_EMAIL", "context@turret.local")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", "Turret Context Test")
            .env("GIT_COMMITTER_EMAIL", "context@turret.local")
            .env("GIT_COMMITTER_DATE", &date)
            .args(args);
        cmd
    }

    fn run_git_raw(&self, args: &[&str]) -> std::process::Output {
        self.build_git_cmd_in(&self.repo_path, args)
            .output()
            .expect("execute isolated test git command")
    }

    fn run_git_in_ok(&self, cwd: &Path, args: &[&str]) -> String {
        let output = self
            .build_git_cmd_in(cwd, args)
            .output()
            .expect("execute isolated test git command");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn run_git_ok(&self, args: &[&str]) -> String {
        self.run_git_in_ok(&self.repo_path, args)
    }

    fn commit(&mut self, message: &str) -> String {
        self.commit_seq += 1;
        self.run_git_ok(&["commit", "-m", message]);
        self.run_git_ok(&["rev-parse", "HEAD"])
    }
}

#[test]
fn empty_tree_oid_and_default_options_match_spec() {
    assert_eq!(EMPTY_TREE_OID, "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
    assert_eq!(EMPTY_TREE_OID.len(), 40);
    assert!(EMPTY_TREE_OID.bytes().all(|b| b.is_ascii_hexdigit()));

    let opts = AiContextOptions::default();
    assert_eq!(opts.commit_mode, AiCommitMode::Normal);
    assert_eq!(opts.char_budget, 12_000);
    assert!(!opts.include_recent_titles);
    assert_eq!(opts.recent_title_limit, 8);
}

#[test]
fn parsers_handle_name_status_numstat_renames_copies_and_binary() {
    let mut ns = Vec::new();
    ns.extend_from_slice(b"A\0added.rs\0");
    ns.extend_from_slice(b"M\0mod.rs\0");
    ns.extend_from_slice(b"D\0gone.rs\0");
    ns.extend_from_slice(b"T\0link.txt\0");
    ns.extend_from_slice(b"R095\0old dir/a.rs\0new dir/b.rs\0");
    ns.extend_from_slice(b"C100\0src.rs\0copy.rs\0");
    ns.extend_from_slice(b"A\0logo.png\0");

    let parsed_ns = parse_name_status_z(&ns).expect("parse name-status -z");
    assert_eq!(parsed_ns.len(), 7);
    assert_eq!(parsed_ns[0].kind, AiFileChangeKind::Added);
    assert_eq!(parsed_ns[1].kind, AiFileChangeKind::Modified);
    assert_eq!(parsed_ns[2].kind, AiFileChangeKind::Deleted);
    assert_eq!(parsed_ns[3].kind, AiFileChangeKind::TypeChanged);
    assert_eq!(
        parsed_ns[4].kind,
        AiFileChangeKind::Renamed {
            old_path: "old dir/a.rs".to_string()
        }
    );
    assert_eq!(parsed_ns[4].repo_path, "new dir/b.rs");
    assert_eq!(parsed_ns[4].similarity, Some(95));
    assert_eq!(
        parsed_ns[5].kind,
        AiFileChangeKind::Copied {
            old_path: "src.rs".to_string()
        }
    );
    assert_eq!(parsed_ns[5].similarity, Some(100));

    let mut num = Vec::new();
    num.extend_from_slice(b"12\t0\tadded.rs\0");
    num.extend_from_slice(b"5\t3\tmod.rs\0");
    num.extend_from_slice(b"0\t8\tgone.rs\0");
    num.extend_from_slice(b"1\t1\tlink.txt\0");
    num.extend_from_slice(b"2\t1\t\0old dir/a.rs\0new dir/b.rs\0");
    num.extend_from_slice(b"0\t0\t\0src.rs\0copy.rs\0");
    num.extend_from_slice(b"-\t-\tlogo.png\0");

    let parsed_num = parse_numstat_z(&num).expect("parse numstat -z");
    let merged = merge_file_summaries(&parsed_ns, &parsed_num);
    assert_eq!(merged[0].additions, Some(12));
    assert_eq!(merged[0].deletions, Some(0));
    assert!(!merged[0].is_binary);

    assert_eq!(merged[4].repo_path, "new dir/b.rs");
    assert_eq!(merged[4].additions, Some(2));
    assert_eq!(merged[4].deletions, Some(1));

    assert_eq!(merged[6].repo_path, "logo.png");
    assert_eq!(merged[6].kind, AiFileChangeKind::Binary);
    assert!(merged[6].is_binary);
    assert_eq!(merged[6].additions, None);
    assert_eq!(merged[6].deletions, None);
}

#[test]
fn water_fill_and_multibyte_truncation_respect_budget_fairly() {
    // 超大文件（10000）与两个小文件（200, 300）共享 1000 预算：两个小文件必须完整保留
    let alloc = water_fill_budgets(&[10_000, 200, 300], 1_000);
    assert_eq!(alloc, [500, 200, 300]);
    assert_eq!(alloc.iter().sum::<usize>(), 1_000);

    // 中文多字节字符串安全截断绝不 panic
    let zh = "你好世界，这是中文测试内容！";
    let cut = truncate_chars_with_ellipsis(zh, 6);
    assert_eq!(cut.chars().count(), 6);
    assert!(cut.ends_with("..."));

    // 单文件内前部巨型 Hunk 不得饿死后部小 Hunk
    let huge_hunk = format!("@@ -1,200 +1,200 @@\n+{}", "x".repeat(3_000));
    let mid_hunk = "@@ -500,3 +500,3 @@\n-old_mid\n+HUNK_MID_MARKER\n".to_string();
    let tail_hunk = "@@ -900,3 +900,3 @@\n-old_tail\n+HUNK_TAIL_MARKER\n".to_string();
    let rendered = render_single_file_within_budget(
        "src/multi_hunk.rs",
        "diff --git a/src/multi_hunk.rs b/src/multi_hunk.rs\n--- a/src/multi_hunk.rs\n+++ b/src/multi_hunk.rs\n",
        &[huge_hunk, mid_hunk, tail_hunk],
        700,
    );
    assert!(rendered.chars().count() <= 700);
    assert!(rendered.contains("HUNK_MID_MARKER"));
    assert!(rendered.contains("HUNK_TAIL_MARKER"));
    assert!(rendered.contains("[hunk truncated]"));
}

#[test]
fn five_commit_modes_align_with_exact_scope_and_amend_unborn_errors() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-modes");
        let manager = RepoManager::new(repo.env_state.clone());

        // 模式 1：Amend + Unborn HEAD -> 返回结构化 InvalidInput
        repo.write_file("init.txt", b"first commit line\n");
        repo.run_git_ok(&["add", "init.txt"]);
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open unborn repo");
        let fixed_unborn = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read unborn fixed snapshot");
        assert_eq!(fixed_unborn.head_kind, HeadKind::Unborn);

        let amend_unborn_err = build_ai_commit_context(
            &handle,
            &fixed_unborn,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect_err("Amend on Unborn HEAD must fail with InvalidInput");
        assert_eq!(amend_unborn_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            amend_unborn_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("amend_unborn_head")
        );

        // 模式 2：Normal + Unborn HEAD -> EMPTY_TREE_OID -> FixedIndexSnapshot
        let unborn_ctx = build_ai_commit_context(
            &handle,
            &fixed_unborn,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                include_recent_titles: true,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("Normal + Unborn HEAD context should succeed");
        assert_eq!(unborn_ctx.commit_mode, AiCommitMode::Normal);
        assert_eq!(unborn_ctx.base_ref_label, "EMPTY_TREE");
        assert_eq!(unborn_ctx.base_oid.as_deref(), Some(EMPTY_TREE_OID));
        assert!(unborn_ctx.recent_commit_titles.is_empty());
        assert_eq!(unborn_ctx.files.len(), 1);
        assert_eq!(unborn_ctx.files[0].repo_path, "init.txt");
        assert_eq!(unborn_ctx.files[0].kind, AiFileChangeKind::Added);
        assert!(unborn_ctx.diff_body.contains("+first commit line"));

        // 提交成为根提交 -> 模式 3：Amend + 根提交（无父）-> EMPTY_TREE_OID -> FixedIndexSnapshot
        let root_oid = repo.commit("feat: root initial commit");
        let fixed_root = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read root fixed snapshot");
        assert_eq!(fixed_root.head_oid.as_deref(), Some(root_oid.as_str()));

        let amend_root_ctx = build_ai_commit_context(
            &handle,
            &fixed_root,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("Amend on root commit should diff against EMPTY_TREE_OID");
        assert_eq!(amend_root_ctx.commit_mode, AiCommitMode::Amend);
        assert_eq!(amend_root_ctx.base_ref_label, "EMPTY_TREE");
        assert_eq!(amend_root_ctx.base_oid.as_deref(), Some(EMPTY_TREE_OID));
        assert!(amend_root_ctx.diff_body.contains("+first commit line"));

        // 创建第二个提交，再暂存改动
        repo.write_file("second.txt", b"second commit body\n");
        repo.run_git_ok(&["add", "second.txt"]);
        let second_oid = repo.commit("feat: add second file");

        repo.write_file("third.txt", b"staged for normal commit\n");
        repo.run_git_ok(&["add", "third.txt"]);
        let fixed_normal = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read normal fixed snapshot");

        // 模式 4：Normal + Normal HEAD -> HEAD -> FixedIndexSnapshot
        let normal_ctx =
            build_ai_commit_context(&handle, &fixed_normal, AiContextOptions::default(), None)
                .await
                .expect("Normal + Normal HEAD context should succeed");
        assert_eq!(normal_ctx.base_ref_label, "HEAD");
        assert_eq!(normal_ctx.base_oid.as_deref(), Some(second_oid.as_str()));
        assert_eq!(normal_ctx.files.len(), 1);
        assert_eq!(normal_ctx.files[0].repo_path, "third.txt");
        assert!(normal_ctx.diff_body.contains("+staged for normal commit"));
        assert!(!normal_ctx.diff_body.contains("second commit body"));

        // 模式 5：Amend + 有首父（HEAD^1）-> HEAD^1 -> FixedIndexSnapshot（同时包含上次提交与新暂存）
        let amend_parent_ctx = build_ai_commit_context(
            &handle,
            &fixed_normal,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("Amend with first parent should diff against HEAD^1");
        assert_eq!(amend_parent_ctx.base_ref_label, "HEAD^1");
        assert_eq!(
            amend_parent_ctx.base_oid.as_deref(),
            Some(root_oid.as_str())
        );
        assert_eq!(amend_parent_ctx.files.len(), 2);
        assert!(amend_parent_ctx.diff_body.contains("+second commit body"));
        assert!(amend_parent_ctx
            .diff_body
            .contains("+staged for normal commit"));

        // Detached HEAD 模式校验：HEAD -> FixedIndexSnapshot
        repo.run_git_ok(&["reset", "--hard", "HEAD"]);
        repo.run_git_ok(&["checkout", "--detach", &second_oid]);
        repo.write_file("detached.txt", b"detached staged change\n");
        repo.run_git_ok(&["add", "detached.txt"]);
        let fixed_detached = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read detached fixed snapshot");
        assert_eq!(fixed_detached.head_kind, HeadKind::Detached);

        let detached_ctx =
            build_ai_commit_context(&handle, &fixed_detached, AiContextOptions::default(), None)
                .await
                .expect("Normal + Detached HEAD context should succeed");
        assert_eq!(detached_ctx.base_ref_label, "HEAD");
        assert_eq!(detached_ctx.base_oid.as_deref(), Some(second_oid.as_str()));
        assert!(detached_ctx.diff_body.contains("+detached staged change"));
    });
}

#[test]
fn empty_staged_scope_returns_structured_invalid_input_without_staging() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-empty");
        repo.write_file("base.txt", b"base\n");
        repo.run_git_ok(&["add", "base.txt"]);
        let _ = repo.commit("chore: base");

        // 仅在工作区修改，绝不暂存
        repo.write_file("base.txt", b"unstaged worktree edit\n");
        repo.write_file("untracked.txt", b"untracked content\n");

        let git_dir = repo.path().join(".git");
        let fp_before = compute_index_fingerprint(&git_dir).expect("index fp before");

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read fixed snapshot");

        let err = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect_err("empty staged scope must fail with InvalidInput");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("empty_staged_scope")
        );

        // 验证绝未暗中修改真实 `.git/index`
        let fp_after = compute_index_fingerprint(&git_dir).expect("index fp after");
        assert_eq!(fp_after, fp_before);
    });
}

#[test]
fn sensitive_filenames_are_preserved_without_blacklist_filtering() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-sensitive");
        repo.write_file("README.md", b"init\n");
        repo.run_git_ok(&["add", "README.md"]);
        let _ = repo.commit("chore: init");

        // 模拟开发者主动暂存敏感文件名文件，必须如实保留绝不拦截或过滤
        repo.write_file(".env", b"APP_ENV=local\nMOCK_KEY=developer_chosen_value\n");
        repo.write_file(
            "certs/secrets.pem",
            b"-----BEGIN MOCK KEY-----\nTESTPAYLOAD\n-----END MOCK KEY-----\n",
        );
        repo.run_git_ok(&["add", ".env", "certs/secrets.pem"]);

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read fixed snapshot");

        let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect("context should preserve user-staged sensitive files");

        let paths: Vec<&str> = ctx.files.iter().map(|f| f.repo_path.as_str()).collect();
        assert!(paths.contains(&".env"));
        assert!(paths.contains(&"certs/secrets.pem"));
        assert!(ctx.diff_body.contains("MOCK_KEY=developer_chosen_value"));
        assert!(ctx.diff_body.contains("TESTPAYLOAD"));
        assert!(ctx.prompt_text.contains(".env"));
        assert!(ctx.prompt_text.contains("certs/secrets.pem"));
    });
}

#[test]
fn zero_worktree_sentinel_leak_and_immutable_after_external_index_mutation() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-sentinel");
        repo.write_file("partial.txt", b"line 1\nversion_v1\nline 3\n");
        repo.write_file("unstaged_only.txt", b"base_content\n");
        repo.run_git_ok(&["add", "-A"]);
        let _ = repo.commit("chore: base");

        // 暂存 v2，并在工作区写入哨兵 v3 + 未暂存哨兵 + 未跟踪哨兵
        repo.write_file("partial.txt", b"line 1\nSTAGED_FROZEN_V2\nline 3\n");
        repo.run_git_ok(&["add", "partial.txt"]);
        repo.write_file(
            "partial.txt",
            b"line 1\nWORKTREE_SENTINEL_V3_DO_NOT_LEAK\nline 3\n",
        );
        repo.write_file("unstaged_only.txt", b"UNSTAGED_FILE_SENTINEL_DO_NOT_LEAK\n");
        repo.write_file("untracked.txt", b"UNTRACKED_FILE_SENTINEL_DO_NOT_LEAK\n");

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let frozen_snapshot = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("capture frozen snapshot");

        // 外部随后改写真实 `.git/index` 为 V4 并新增文件
        repo.write_file(
            "partial.txt",
            b"line 1\nEXTERNAL_MUTATED_INDEX_V4\nline 3\n",
        );
        repo.write_file("mutated_after.txt", b"AFTER_SNAPSHOT_FILE_V4\n");
        repo.run_git_ok(&["add", "partial.txt", "mutated_after.txt"]);

        let git_dir = repo.path().join(".git");
        let index_bytes_before = fs::read(git_dir.join("index")).expect("read real index");
        let fp_before = compute_index_fingerprint(&git_dir).expect("fp before");

        // 基于旧 `frozen_snapshot` 提取上下文，必须严格忠实于 V2，零工作区与新 Index 哨兵泄漏
        let ctx =
            build_ai_commit_context(&handle, &frozen_snapshot, AiContextOptions::default(), None)
                .await
                .expect("build context from frozen snapshot after external index mutation");

        assert!(ctx.diff_body.contains("STAGED_FROZEN_V2"));
        assert!(ctx.prompt_text.contains("STAGED_FROZEN_V2"));
        for forbidden in [
            "WORKTREE_SENTINEL_V3_DO_NOT_LEAK",
            "UNSTAGED_FILE_SENTINEL_DO_NOT_LEAK",
            "UNTRACKED_FILE_SENTINEL_DO_NOT_LEAK",
            "EXTERNAL_MUTATED_INDEX_V4",
            "AFTER_SNAPSHOT_FILE_V4",
            "mutated_after.txt",
        ] {
            assert!(
                !ctx.diff_body.contains(forbidden) && !ctx.prompt_text.contains(forbidden),
                "Forbidden sentinel leaked into AI context: {forbidden}"
            );
        }

        // 确认真实 `.git/index` 字节零修改
        let index_bytes_after = fs::read(git_dir.join("index")).expect("read real index after");
        let fp_after = compute_index_fingerprint(&git_dir).expect("fp after");
        assert_eq!(index_bytes_after, index_bytes_before);
        assert_eq!(fp_after, fp_before);
    });
}

#[test]
fn detects_rename_delete_binary_and_balances_multi_hunk_budget_and_recent_titles() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-rich");
        repo.write_file(
            "old_module.rs",
            concat!(
                "pub fn stable_one() -> i32 { 1 }\n",
                "pub fn stable_two() -> i32 { 2 }\n",
                "pub fn stable_three() -> i32 { 3 }\n",
            )
            .as_bytes(),
        );
        repo.write_file("obsolete.txt", b"will be deleted\n");
        let mut alpha_base = String::new();
        let mut beta_base = String::new();
        for i in 1..=40 {
            alpha_base.push_str(&format!("alpha line {i:02}\n"));
            beta_base.push_str(&format!("beta line {i:02}\n"));
        }
        repo.write_file("src/alpha.rs", alpha_base.as_bytes());
        repo.write_file("src/beta.rs", beta_base.as_bytes());
        repo.run_git_ok(&["add", "-A"]);
        let _ = repo.commit("chore: first baseline commit");

        repo.write_file("history_marker.txt", b"v2\n");
        repo.run_git_ok(&["add", "history_marker.txt"]);
        let _ = repo.commit("feat: second recent commit");

        repo.write_file("history_marker.txt", b"v3\n");
        repo.run_git_ok(&["add", "history_marker.txt"]);
        let _ = repo.commit("fix: third recent commit");

        // 1. 重命名 + 删除 + 二进制文件
        repo.run_git_ok(&["mv", "old_module.rs", "new_module.rs"]);
        repo.run_git_ok(&["rm", "obsolete.txt"]);
        let png_bytes: [u8; 20] = [
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H',
            b'D', b'R', 0x00, 0x01, 0x02, 0x03,
        ];
        repo.write_file("assets/icon.png", &png_bytes);

        // 2. 一个超大锁文件（超过预算数倍）+ 两个含多个 Hunk 的小源码文件
        let mut lock_content = String::from("{\n  \"packages\": {\n");
        for idx in 0..400 {
            lock_content.push_str(&format!(
                "    \"pkg-{idx:04}\": {{ \"version\": \"1.0.{idx}\", \"integrity\": \"sha512-abcdef0123456789abcdef\" }},\n"
            ));
        }
        lock_content.push_str("  }\n}\n");
        repo.write_file("package-lock.json", lock_content.as_bytes());

        let alpha_new = alpha_base
            .replace("alpha line 03\n", "alpha line 03 ALPHA_HUNK_TOP\n")
            .replace("alpha line 35\n", "alpha line 35 ALPHA_HUNK_BOTTOM\n");
        let beta_new = beta_base
            .replace("beta line 05\n", "beta line 05 BETA_HUNK_TOP\n")
            .replace("beta line 36\n", "beta line 36 BETA_HUNK_BOTTOM\n");
        repo.write_file("src/alpha.rs", alpha_new.as_bytes());
        repo.write_file("src/beta.rs", beta_new.as_bytes());

        repo.run_git_ok(&[
            "add",
            "assets/icon.png",
            "package-lock.json",
            "src/alpha.rs",
            "src/beta.rs",
        ]);

        let scan = scan_repo_snapshot("repo-rich", repo.path(), 1, 1, &repo.env_state, None)
            .await
            .expect("scan rich repo");

        // 校验关闭近期标题 + 小预算均衡裁剪
        let budget = 2_600usize;
        let ctx = build_ai_commit_context_with_env(
            &scan.fixed_index_snapshot,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: budget,
                include_recent_titles: false,
                recent_title_limit: 2,
            },
            &repo.env_state,
            None,
        )
        .await
        .expect("build rich budgeted context");

        assert!(ctx.recent_commit_titles.is_empty());
        assert!(!ctx.prompt_text.contains("## Recent Commit Titles"));
        assert!(ctx.truncated);
        assert_eq!(ctx.total_chars, ctx.prompt_text.chars().count());
        assert!(
            ctx.total_chars <= budget,
            "prompt_text exceeded budget: {} > {budget}",
            ctx.total_chars
        );

        // 全量文件变更清单必须涵盖重命名、删除、二进制、锁文件与两个源码文件
        let renamed = ctx
            .files
            .iter()
            .find(|f| f.repo_path == "new_module.rs")
            .expect("renamed file summary");
        assert_eq!(
            renamed.kind,
            AiFileChangeKind::Renamed {
                old_path: "old_module.rs".to_string()
            }
        );

        let deleted = ctx
            .files
            .iter()
            .find(|f| f.repo_path == "obsolete.txt")
            .expect("deleted file summary");
        assert_eq!(deleted.kind, AiFileChangeKind::Deleted);

        let binary = ctx
            .files
            .iter()
            .find(|f| f.repo_path == "assets/icon.png")
            .expect("binary file summary");
        assert_eq!(binary.kind, AiFileChangeKind::Binary);
        assert!(binary.is_binary);
        assert_eq!(binary.additions, None);
        assert_eq!(binary.deletions, None);
        assert!(!ctx.diff_body.contains("GIT binary patch"));

        // 锁文件绝不能饿死两个业务源码文件的多 Hunk 变更
        assert!(
            ctx.prompt_text.contains("ALPHA_HUNK_TOP")
                && ctx.prompt_text.contains("ALPHA_HUNK_BOTTOM"),
            "src/alpha.rs hunks were starved by lockfile:\n{}",
            ctx.prompt_text
        );
        assert!(
            ctx.prompt_text.contains("BETA_HUNK_TOP")
                && ctx.prompt_text.contains("BETA_HUNK_BOTTOM"),
            "src/beta.rs hunks were starved by lockfile:\n{}",
            ctx.prompt_text
        );
        assert!(ctx.prompt_text.contains("truncated"));

        // 校验开启近期提交标题开关与条数限制
        let ctx_titles = build_ai_commit_context_with_env(
            &scan.fixed_index_snapshot,
            AiContextOptions {
                commit_mode: AiCommitMode::Normal,
                char_budget: 12_000,
                include_recent_titles: true,
                recent_title_limit: 2,
            },
            &repo.env_state,
            None,
        )
        .await
        .expect("build context with recent titles");
        assert_eq!(
            ctx_titles.recent_commit_titles,
            ["fix: third recent commit", "feat: second recent commit"]
        );
        assert!(ctx_titles.prompt_text.contains("## Recent Commit Titles"));
        assert!(ctx_titles.prompt_text.contains("- fix: third recent commit"));

        // 校验预取消立即返回 Cancelled
        let cancel = CancellationToken::new();
        cancel.cancel();
        let cancel_err = build_ai_commit_context_with_env(
            &scan.fixed_index_snapshot,
            AiContextOptions::default(),
            &repo.env_state,
            Some(&cancel),
        )
        .await
        .expect_err("cancelled context build must return Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
    });
}

#[test]
fn post_index_change_hook_is_isolated_and_verified_temp_index_blocks_tampering() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p0-01-hook");
        repo.write_file("base.txt", b"base line\n");
        repo.run_git_ok(&["add", "base.txt"]);
        let _ = repo.commit("chore: base");

        // 暂存正常变更，并在工作区写入未暂存哨兵文件
        repo.write_file("staged.txt", b"STAGED_HOOK_ISOLATION_OK\n");
        repo.run_git_ok(&["add", "staged.txt"]);
        repo.write_file("hook_sentinel.txt", b"HOOK_UNSTAGED_SENTINEL_DO_NOT_LEAK\n");

        // 安装跨平台 `post-index-change` Hook：一旦触发即写标记并试图将未暂存哨兵注入继承的临时索引
        let hooks_dir = repo.temp_root().join("custom-hooks");
        fs::create_dir_all(&hooks_dir).expect("create custom hooks dir");
        let marker_path = repo.temp_root().join("hook-triggered.marker");
        let once_guard_path = repo.temp_root().join("hook-once.guard");
        let marker_posix = marker_path.to_string_lossy().replace('\\', "/");
        let once_guard_posix = once_guard_path.to_string_lossy().replace('\\', "/");
        let hook_script = format!(
            "#!/bin/sh\n\
             printf 'triggered\\n' >> \"{marker_posix}\"\n\
             if [ ! -f \"{once_guard_posix}\" ]; then\n\
               : > \"{once_guard_posix}\"\n\
               git add hook_sentinel.txt >/dev/null 2>&1 || true\n\
             fi\n"
        );
        let hook_path = hooks_dir.join("post-index-change");
        fs::write(&hook_path, hook_script.as_bytes()).expect("write post-index-change hook");
        platform::set_executable_permissions(&hook_path)
            .expect("set post-index-change hook executable");

        let hooks_cfg_posix = hooks_dir.to_string_lossy().replace('\\', "/");
        repo.run_git_ok(&["config", "--local", "core.hooksPath", &hooks_cfg_posix]);

        // 预检（防假绿）：未隔离 `core.hooksPath` 时对独立探测索引执行 `update-index` 确实触发 Hook 并污染索引
        let staged_oid = repo.run_git_ok(&["rev-parse", ":staged.txt"]);
        let probe_index = repo.temp_root().join("probe-hook.index");
        let mut probe_cmd = repo.build_git_cmd_in(
            repo.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{staged_oid},staged.txt"),
            ],
        );
        probe_cmd.env("GIT_INDEX_FILE", &probe_index);
        let probe_out = probe_cmd
            .output()
            .expect("run unisolated probe update-index");
        assert!(
            probe_out.status.success(),
            "probe update-index failed: {}",
            String::from_utf8_lossy(&probe_out.stderr)
        );
        assert!(
            marker_path.is_file(),
            "post-index-change hook must actually fire when core.hooksPath is not isolated"
        );
        let mut probe_ls = repo.build_git_cmd_in(repo.path(), &["ls-files", "--stage"]);
        probe_ls.env("GIT_INDEX_FILE", &probe_index);
        let probe_ls_out = probe_ls.output().expect("inspect probe index");
        assert!(
            String::from_utf8_lossy(&probe_ls_out.stdout).contains("hook_sentinel.txt"),
            "unisolated hook must inject hook_sentinel.txt into temp index"
        );
        let _ = fs::remove_file(&probe_index);
        let _ = fs::remove_file(&marker_path);
        let _ = fs::remove_file(&once_guard_path);

        let git_dir = repo.path().join(".git");
        let real_index_before = fs::read(git_dir.join("index")).expect("read real index");

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read fixed snapshot");

        // 生产路径必须强制隔离 `core.hooksPath` 并通过 `ls-files --stage -z` 校验临时索引一致性
        let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect("AI context build must succeed with isolated hooksPath");

        assert!(
            !marker_path.exists() && !once_guard_path.exists(),
            "post-index-change hook must never execute during AI context build"
        );
        assert_eq!(ctx.files.len(), 1);
        assert_eq!(ctx.files[0].repo_path, "staged.txt");
        assert!(ctx.diff_body.contains("STAGED_HOOK_ISOLATION_OK"));
        assert!(!ctx.diff_body.contains("HOOK_UNSTAGED_SENTINEL_DO_NOT_LEAK"));
        assert!(!ctx.prompt_text.contains("hook_sentinel.txt"));
        assert!(!ctx
            .prompt_text
            .contains("HOOK_UNSTAGED_SENTINEL_DO_NOT_LEAK"));
        assert_eq!(
            fs::read(git_dir.join("index")).expect("read real index after"),
            real_index_before
        );

        // 单元测试物化后完整性校验：额外多出、缺失、篡改 OID 与非零 stage 均必报错
        let expected = vec![FixedIndexEntry {
            repo_path: "staged.txt".to_string(),
            stage: 0,
            mode: 0o100644,
            blob_oid: staged_oid.clone(),
        }];
        let tampered_extra = vec![
            expected[0].clone(),
            FixedIndexEntry {
                repo_path: "hook_sentinel.txt".to_string(),
                stage: 0,
                mode: 0o100644,
                blob_oid: EMPTY_BLOB_OID.to_string(),
            },
        ];
        let extra_err = verify_materialized_index_entries(&expected, &tampered_extra)
            .expect_err("extra materialized entry must fail verification");
        assert_eq!(extra_err.code, AppErrorCode::Internal);
        assert_eq!(
            extra_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("temp_index_verification_mismatch")
        );

        let missing_err = verify_materialized_index_entries(&expected, &[])
            .expect_err("missing materialized entry must fail verification");
        assert_eq!(missing_err.code, AppErrorCode::Internal);

        let mut tampered_oid = expected.clone();
        tampered_oid[0].blob_oid = EMPTY_BLOB_OID.to_string();
        assert_ne!(tampered_oid[0].blob_oid, expected[0].blob_oid);
        let oid_err = verify_materialized_index_entries(&expected, &tampered_oid)
            .expect_err("tampered OID must fail verification");
        assert_eq!(oid_err.code, AppErrorCode::Internal);

        let unmerged_actual = vec![FixedIndexEntry {
            repo_path: "staged.txt".to_string(),
            stage: 1,
            mode: 0o100644,
            blob_oid: staged_oid,
        }];
        let conflict_err = verify_materialized_index_entries(&expected, &unmerged_actual)
            .expect_err("non-zero stage after materialization must fail with RepoConflict");
        assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
    });
}

#[test]
fn split_index_is_disabled_and_never_touches_or_prunes_real_shared_index() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p0-02-split");
        repo.write_file("a.txt", b"alpha v1\n");
        repo.write_file("b.txt", b"beta v1\n");
        repo.run_git_ok(&["add", "-A"]);
        let _ = repo.commit("chore: base");

        // 启用 Split Index 并设置立即过期策略，强制真实仓库生成 `sharedindex.*`
        repo.run_git_ok(&["config", "--local", "core.splitIndex", "true"]);
        repo.run_git_ok(&["config", "--local", "splitIndex.sharedIndexExpire", "now"]);
        repo.run_git_ok(&["config", "--local", "splitIndex.maxPercentChange", "0"]);
        repo.run_git_ok(&["update-index", "--split-index"]);
        repo.write_file("a.txt", b"alpha staged v2\n");
        repo.run_git_ok(&["add", "a.txt"]);

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open split-index repo");
        let frozen_snapshot = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("capture frozen snapshot");

        // 外部再次更新真实索引制造不同的共享基底，使旧冻结快照与真实 split index 产生偏差
        repo.write_file("b.txt", b"beta mutated after snapshot v3\n");
        repo.run_git_ok(&["add", "b.txt"]);

        let git_dir = repo.path().join(".git");
        let snapshot_shared_indexes = |dir: &Path| -> BTreeMap<OsString, Vec<u8>> {
            let mut map = BTreeMap::new();
            for entry in fs::read_dir(dir).expect("read .git dir") {
                let entry = entry.expect("dir entry");
                let name = entry.file_name();
                if name.to_string_lossy().starts_with("sharedindex.") {
                    let bytes = fs::read(entry.path()).expect("read sharedindex file");
                    map.insert(name, bytes);
                }
            }
            map
        };

        let index_bytes_before = fs::read(git_dir.join("index")).expect("read real index");
        let shared_before = snapshot_shared_indexes(&git_dir);
        assert!(
            !shared_before.is_empty(),
            "test setup must produce at least one .git/sharedindex.* file"
        );

        // 使用旧冻结快照构建 AI 上下文：必须强制 `-c core.splitIndex=false` 绝不新建或清理真实 `sharedindex.*`
        let ctx =
            build_ai_commit_context(&handle, &frozen_snapshot, AiContextOptions::default(), None)
                .await
                .expect("AI context build must succeed on split-index repository");

        assert_eq!(ctx.files.len(), 1);
        assert_eq!(ctx.files[0].repo_path, "a.txt");
        assert!(ctx.diff_body.contains("alpha staged v2"));
        assert!(!ctx.prompt_text.contains("beta mutated after snapshot v3"));

        // 校验真实 `.git/index` 与全部 `.git/sharedindex.*` 文件列表及逐字节完全不变
        let index_bytes_after = fs::read(git_dir.join("index")).expect("read real index after");
        let shared_after = snapshot_shared_indexes(&git_dir);
        assert_eq!(index_bytes_after, index_bytes_before);
        assert_eq!(
            shared_after.keys().collect::<Vec<_>>(),
            shared_before.keys().collect::<Vec<_>>()
        );
        assert_eq!(shared_after, shared_before);

        // 操作后验证真实仓库索引仍然完整可读（未丢失共享基底）
        let ls_out = repo.run_git_ok(&["--no-optional-locks", "ls-files", "--stage"]);
        assert!(ls_out.contains("a.txt"));
        assert!(ls_out.contains("b.txt"));
    });
}

#[test]
fn shallow_clone_missing_parent_rejects_amend_instead_of_falling_back_to_empty_tree() {
    let rt = build_rt();
    rt.block_on(async {
        // 1. 构造含 2 个提交的上游仓库并执行 `--no-local --depth=1` 浅克隆
        let mut upstream = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-16-shallow");
        upstream.write_file("first.txt", b"FIRST_COMMIT_CONTENT\n");
        upstream.run_git_ok(&["add", "first.txt"]);
        let first_oid = upstream.commit("feat: first commit");

        upstream.write_file("second.txt", b"SECOND_COMMIT_CONTENT\n");
        upstream.run_git_ok(&["add", "second.txt"]);
        let _ = upstream.commit("feat: second commit");

        let shallow_dir = upstream.temp_root().join("shallow-clone");
        let upstream_str = upstream.path().to_string_lossy().into_owned();
        let shallow_str = shallow_dir.to_string_lossy().into_owned();
        upstream.run_git_in_ok(
            upstream.temp_root(),
            &[
                "clone",
                "--no-local",
                "--depth=1",
                &upstream_str,
                &shallow_str,
            ],
        );

        assert!(
            shallow_dir.join(".git").join("shallow").is_file(),
            "shallow clone must create .git/shallow boundary marker"
        );

        // 预检（防假绿）：`rev-list --parents -n 1 HEAD` 在浅克隆边界不返回父节点，但原始 commit 头确实存在 `parent`
        let rev_list_line =
            upstream.run_git_in_ok(&shallow_dir, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        assert_eq!(
            rev_list_line.split_ascii_whitespace().count(),
            1,
            "rev-list --parents hides shallow parent, confirming shallow boundary fixture"
        );
        let raw_commit = upstream.run_git_in_ok(&shallow_dir, &["cat-file", "commit", "HEAD"]);
        assert!(
            raw_commit.contains(&format!("parent {first_oid}")),
            "raw commit object header must contain parent OID {first_oid}"
        );

        // 在浅克隆仓暂存一个新文件，打开句柄捕获快照
        fs::write(shallow_dir.join("extra.txt"), b"STAGED_ON_SHALLOW\n")
            .expect("write extra.txt in shallow repo");
        upstream.run_git_in_ok(&shallow_dir, &["add", "extra.txt"]);

        let manager = RepoManager::new(upstream.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(&shallow_dir, None)
            .await
            .expect("open shallow repo");
        let fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read shallow fixed snapshot");

        // Amend 模式必须拒绝缺失父对象的浅克隆边界，绝不退回 EMPTY_TREE
        let amend_err = build_ai_commit_context(
            &handle,
            &fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect_err("Amend on shallow clone missing parent must return explicit error");
        assert_eq!(amend_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            amend_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("missing_parent_commit")
        );
        assert_eq!(
            amend_err
                .details
                .as_ref()
                .and_then(|d| d.get("missingParentOid"))
                .and_then(|v| v.as_str()),
            Some(first_oid.as_str())
        );
        assert_eq!(
            amend_err
                .details
                .as_ref()
                .and_then(|d| d.get("isShallow"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );

        // Normal 模式在浅克隆上仍正常工作（只对比 HEAD -> FixedIndexSnapshot）
        let normal_ctx =
            build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
                .await
                .expect("Normal mode on shallow clone should succeed");
        assert_eq!(normal_ctx.base_ref_label, "HEAD");
        assert_eq!(normal_ctx.files.len(), 1);
        assert_eq!(normal_ctx.files[0].repo_path, "extra.txt");
        assert!(normal_ctx.diff_body.contains("STAGED_ON_SHALLOW"));
        assert!(!normal_ctx.diff_body.contains("FIRST_COMMIT_CONTENT"));

        // 2. 真根提交即使 commit 正文包含伪造 `parent <40-hex>` 行，仍应准确识别为真根提交并使用 EMPTY_TREE
        let mut root_repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-16-true-root");
        root_repo.write_file("root.txt", b"TRUE_ROOT_BODY\n");
        root_repo.run_git_ok(&["add", "root.txt"]);
        let fake_parent_msg =
            format!("feat: true root commit\n\nparent {first_oid}\nnot a real header\n");
        let _ = root_repo.commit(&fake_parent_msg);
        let (root_handle, _) = manager
            .open_repo_handle(root_repo.path(), None)
            .await
            .expect("open true root repo");
        let root_fixed = root_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read true root fixed snapshot");
        let root_amend = build_ai_commit_context(
            &root_handle,
            &root_fixed,
            AiContextOptions {
                commit_mode: AiCommitMode::Amend,
                ..AiContextOptions::default()
            },
            None,
        )
        .await
        .expect("true root with body parent line must amend against EMPTY_TREE");
        assert_eq!(root_amend.base_ref_label, "EMPTY_TREE");
        assert_eq!(root_amend.base_oid.as_deref(), Some(EMPTY_TREE_OID));
        assert!(root_amend.diff_body.contains("TRUE_ROOT_BODY"));
    });
}

#[test]
fn replace_refs_and_worktree_gitattributes_cannot_pollute_frozen_snapshot() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-17-isolation");
        repo.write_file("target.txt", b"line 1\noriginal_v1\nline 3\n");
        repo.run_git_ok(&["add", "target.txt"]);
        let _ = repo.commit("chore: base");

        // 暂存真实文本修改并捕获冻结快照
        repo.write_file("target.txt", b"line 1\nSTAGED_REAL_V2\nline 3\n");
        repo.run_git_ok(&["add", "target.txt"]);

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");
        let fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("capture frozen snapshot");

        // 冻结后污染 1：工作区添加未提交 `.gitattributes` 试图将 `target.txt` 标记为 `-diff`（二进制化）
        repo.write_file(".gitattributes", b"target.txt -diff\n");

        // 冻结后污染 2：写入毒化 blob 并通过 `refs/replace` 替换冻结快照中的真实 blob OID
        let real_blob_oid = fixed
            .entries
            .iter()
            .find(|e| e.repo_path == "target.txt")
            .expect("target.txt in fixed entries")
            .blob_oid
            .clone();
        let poison_file = repo.temp_root().join("poison-blob.txt");
        fs::write(
            &poison_file,
            b"line 1\nREPLACE_REF_POISON_DO_NOT_LEAK\nline 3\n",
        )
        .expect("write poison blob source");
        let poison_file_str = poison_file.to_string_lossy().into_owned();
        let poison_oid = repo.run_git_ok(&["hash-object", "-w", &poison_file_str]);
        repo.run_git_ok(&["replace", &real_blob_oid, &poison_oid]);

        // 预检（防假绿）：不禁用 replace objects 时确实读到毒化内容
        let unisolated_cat = repo.run_git_ok(&["cat-file", "-p", &real_blob_oid]);
        assert!(
            unisolated_cat.contains("REPLACE_REF_POISON_DO_NOT_LEAK"),
            "refs/replace must be active before running isolated AI context"
        );

        // 生产路径必须同时隔离工作区 `.gitattributes` 与 `refs/replace`
        let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect("AI context build must isolate refs/replace and worktree .gitattributes");

        let target_summary = ctx
            .files
            .iter()
            .find(|f| f.repo_path == "target.txt")
            .expect("target.txt summary");
        assert!(
            !target_summary.is_binary,
            "uncommitted worktree .gitattributes '-diff' must not turn staged text into binary"
        );
        assert_eq!(target_summary.kind, AiFileChangeKind::Modified);
        assert_eq!(target_summary.additions, Some(1));
        assert_eq!(target_summary.deletions, Some(1));
        assert!(ctx.diff_body.contains("+STAGED_REAL_V2"));
        assert!(!ctx.diff_body.contains("REPLACE_REF_POISON_DO_NOT_LEAK"));
        assert!(!ctx.prompt_text.contains("REPLACE_REF_POISON_DO_NOT_LEAK"));
        assert!(!ctx.diff_body.contains("[binary] target.txt"));
    });
}

#[test]
fn intent_to_add_is_excluded_while_real_empty_file_is_preserved_and_conflicts_rejected() {
    let rt = build_rt();
    rt.block_on(async {
        // 1. `git add -N` 排除 + 真暂存空文件保留 + 既有 HEAD 空文件保留 + rm --cached 后 add -N 准确表现为删除
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-18-ita");
        repo.write_file("base.txt", b"base\n");
        repo.write_file("head_empty.txt", b"");
        repo.write_file("tracked_for_rm_ita.txt", b"tracked before rm\n");
        repo.run_git_ok(&["add", "-A"]);
        let _ = repo.commit("chore: base with empty file");

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        // 1a. 仅有 `git add -N`（无任何真正暂存改动）必须报 `empty_staged_scope`
        repo.write_file("only_ita.txt", b"ONLY_ITA_NOT_STAGED\n");
        repo.run_git_ok(&["add", "-N", "only_ita.txt"]);
        let only_ita_fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read only-ita fixed snapshot");
        let only_ita_err =
            build_ai_commit_context(&handle, &only_ita_fixed, AiContextOptions::default(), None)
                .await
                .expect_err("intent-to-add only repository must fail with empty_staged_scope");
        assert_eq!(only_ita_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            only_ita_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("empty_staged_scope")
        );

        // 1b. 混合场景：多种 intent-to-add 均被排除，真正暂存的空文件（e69de29b...）必须精确保留
        repo.write_file("ita_empty.txt", b"");
        repo.run_git_ok(&["add", "-N", "ita_empty.txt"]);

        repo.write_file("ita_deleted.txt", b"will delete from worktree\n");
        repo.run_git_ok(&["add", "-N", "ita_deleted.txt"]);
        fs::remove_file(repo.path().join("ita_deleted.txt"))
            .expect("remove ita_deleted.txt from worktree");

        repo.run_git_ok(&["rm", "--cached", "tracked_for_rm_ita.txt"]);
        repo.run_git_ok(&["add", "-N", "tracked_for_rm_ita.txt"]);

        repo.write_file("real_empty.txt", b"");
        repo.run_git_ok(&["add", "real_empty.txt"]);

        repo.write_file("real_staged.txt", b"REAL_STAGED_PAYLOAD\n");
        repo.run_git_ok(&["add", "real_staged.txt"]);

        let mixed_fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read mixed ita fixed snapshot");
        let has_real_empty = mixed_fixed
            .entries
            .iter()
            .any(|e| e.repo_path == "real_empty.txt" && e.blob_oid == EMPTY_BLOB_OID);
        assert!(
            has_real_empty,
            "real_empty.txt must have Git empty blob OID"
        );

        let ctx = build_ai_commit_context(&handle, &mixed_fixed, AiContextOptions::default(), None)
            .await
            .expect("AI context build with real staged + intent-to-add should succeed");

        let file_paths: Vec<&str> = ctx.files.iter().map(|f| f.repo_path.as_str()).collect();
        assert!(file_paths.contains(&"real_empty.txt"));
        assert!(file_paths.contains(&"real_staged.txt"));
        let removed_summary = ctx
            .files
            .iter()
            .find(|f| f.repo_path == "tracked_for_rm_ita.txt")
            .expect("tracked_for_rm_ita.txt must appear as deleted");
        assert_eq!(removed_summary.kind, AiFileChangeKind::Deleted);

        for excluded in [
            "only_ita.txt",
            "ita_empty.txt",
            "ita_deleted.txt",
            "head_empty.txt",
        ] {
            assert!(
                !file_paths.contains(&excluded),
                "Excluded path '{excluded}' must not appear in AI staged file list: {file_paths:?}"
            );
        }
        assert!(!ctx.prompt_text.contains("ONLY_ITA_NOT_STAGED"));
        assert!(!ctx.prompt_text.contains("ita_empty.txt"));
        assert!(!ctx.prompt_text.contains("ita_deleted.txt"));
        assert!(ctx.diff_body.contains("REAL_STAGED_PAYLOAD"));

        // 2. 存在 `stage != 0` 未合并冲突条目时直接返回 `RepoConflict`
        let mut conflict_repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-18-conflict");
        conflict_repo.write_file("conflict.txt", b"base line\n");
        conflict_repo.run_git_ok(&["add", "conflict.txt"]);
        let _ = conflict_repo.commit("chore: base");

        conflict_repo.run_git_ok(&["checkout", "-b", "feature"]);
        conflict_repo.write_file("conflict.txt", b"feature side\n");
        conflict_repo.run_git_ok(&["add", "conflict.txt"]);
        let _ = conflict_repo.commit("feat: feature change");

        conflict_repo.run_git_ok(&["checkout", "main"]);
        conflict_repo.write_file("conflict.txt", b"main side\n");
        conflict_repo.run_git_ok(&["add", "conflict.txt"]);
        let _ = conflict_repo.commit("fix: main change");

        let merge_out = conflict_repo.run_git_raw(&["merge", "feature"]);
        assert!(
            !merge_out.status.success(),
            "merge must fail with conflict to produce non-zero index stages"
        );

        let (conflict_handle, _) = manager
            .open_repo_handle(conflict_repo.path(), None)
            .await
            .expect("open conflict repo");
        let conflict_fixed = conflict_handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read conflict fixed snapshot");
        assert!(
            conflict_fixed.entries.iter().any(|e| e.stage != 0),
            "conflict snapshot must contain stage != 0 entries"
        );

        let conflict_err = build_ai_commit_context(
            &conflict_handle,
            &conflict_fixed,
            AiContextOptions::default(),
            None,
        )
        .await
        .expect_err("unmerged stage != 0 entries must be rejected with RepoConflict");
        assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            conflict_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(|v| v.as_str()),
            Some("unresolved_conflicts")
        );

        // 3. `parse_name_status_z` 遇到未合并状态 `U` 亦必须返回 `RepoConflict`（严禁归为 Modified）
        let parse_u_err = parse_name_status_z(b"U\0conflict.txt\0")
            .expect_err("unmerged status U must return RepoConflict");
        assert_eq!(parse_u_err.code, AppErrorCode::RepoConflict);
    });
}

#[test]
fn supervised_stdin_command_cleans_up_process_tree_and_waits_before_temp_dir_drop() {
    let rt = build_rt();
    rt.block_on(async {
        let repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-p1-19-stdin");

        // 1. 正常路径：通过排他临时文件 stdin 调用 `git hash-object --stdin`
        let sample_path = repo.temp_root().join("sample-stdin.bin");
        fs::write(&sample_path, b"hello supervised stdin\n").expect("write stdin sample");
        let sample_path_str = sample_path.to_string_lossy().into_owned();
        let expected_oid = repo.run_git_ok(&["hash-object", &sample_path_str]);

        let stdin_file = fs::File::open(&sample_path).expect("open sample stdin file");
        let runner = ProcessRunner::new(repo.env_state.clone());
        let hash_args = [OsStr::new("hash-object"), OsStr::new("--stdin")];
        let hash_cmd = runner.build_git_std_command(
            None,
            &hash_args,
            Some(repo.path()),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );
        let hash_out = run_supervised_std_command_with_stdin_file(
            hash_cmd,
            stdin_file,
            None,
            Duration::from_secs(5),
        )
        .await
        .expect("supervised stdin hash-object should succeed");
        assert!(hash_out.success);
        assert!(!hash_out.cancelled);
        assert!(!hash_out.timed_out);
        assert_eq!(hash_out.stdout_lossy().trim(), expected_oid);

        // 2. 取消路径（纯运行时跨平台分支，零平台 #[cfg]）：确认子进程彻底退出后即可释放并删除临时文件
        let cancel_dir = ExclusiveTempDir::new_or_panic("turret-ai-ctx-p1-19-cancel");
        let cancel_stdin_path = cancel_dir.path().join("cancel-stdin.bin");
        fs::write(&cancel_stdin_path, b"payload").expect("write cancel stdin file");
        let cancel_stdin = fs::File::open(&cancel_stdin_path).expect("open cancel stdin file");

        let mut sleep_cmd = match platform::current_platform() {
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let mut cmd = std::process::Command::new("/bin/sh");
                cmd.args(["-c", "sleep 30"]);
                cmd
            }
            PlatformTarget::Windows => {
                let mut cmd = std::process::Command::new("cmd.exe");
                cmd.args(["/C", "ping -n 30 127.0.0.1 >nul"]);
                cmd
            }
        };
        sleep_cmd.current_dir(cancel_dir.path());

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(60)).await;
            cancel_trigger.cancel();
        });

        let cancel_out = run_supervised_std_command_with_stdin_file(
            sleep_cmd,
            cancel_stdin,
            Some(&cancel),
            Duration::from_secs(5),
        )
        .await
        .expect("cancelled supervised command returns cancelled CommandOutput");
        assert!(cancel_out.cancelled);
        assert!(!cancel_out.success);
        assert!(!cancel_out.timed_out);

        // 子进程已确认退出并释放句柄，排他临时目录内文件必须可立即无错删除
        fs::remove_file(&cancel_stdin_path)
            .expect("stdin temp file must be removable immediately after supervised exit");
        drop(cancel_dir);
    });
}

#[test]
fn config_based_post_index_change_hook_cannot_load_or_execute_during_materialization() {
    let rt = build_rt();
    rt.block_on(async {
        let mut repo = IsolatedTestRepo::new_unborn("turret-ai-ctx-10c-p0-01-cfg-hook");
        repo.write_file("staged.txt", b"base\n");
        repo.write_file("hook_sentinel.txt", b"CONFIG_HOOK_SENTINEL_DO_NOT_LEAK\n");
        repo.run_git_ok(&["add", "staged.txt"]);
        let _ = repo.commit("chore: base");

        repo.write_file("staged.txt", b"base\nSTAGED_CONFIG_HOOK_ISOLATED\n");
        repo.run_git_ok(&["add", "staged.txt"]);

        // 分别写入传统 Hook（core.hooksPath）与配置型 Hook（Git 2.54+ hook.<name>.event=post-index-change），使用独立标记文件区分
        let legacy_hooks_dir = repo.temp_root().join("legacy-hooks");
        fs::create_dir_all(&legacy_hooks_dir).expect("create legacy-hooks dir");
        let legacy_marker_path = repo.temp_root().join("legacy-hook-triggered.marker");
        let legacy_once_guard_path = repo.temp_root().join("legacy-hook-once.guard");
        let legacy_marker_posix = legacy_marker_path.to_string_lossy().replace('\\', "/");
        let legacy_guard_posix = legacy_once_guard_path.to_string_lossy().replace('\\', "/");
        let legacy_hook_path = legacy_hooks_dir.join("post-index-change");
        let legacy_script = format!(
            "#!/bin/sh\n\
             printf 'legacy-triggered\\n' >> \"{legacy_marker_posix}\"\n\
             if [ ! -f \"{legacy_guard_posix}\" ]; then\n\
               : > \"{legacy_guard_posix}\"\n\
               git add hook_sentinel.txt >/dev/null 2>&1 || true\n\
             fi\n"
        );
        fs::write(&legacy_hook_path, legacy_script.as_bytes())
            .expect("write legacy post-index-change hook");
        platform::set_executable_permissions(&legacy_hook_path)
            .expect("set legacy hook executable");
        let legacy_hooks_posix = legacy_hooks_dir.to_string_lossy().replace('\\', "/");
        repo.run_git_ok(&["config", "--local", "core.hooksPath", &legacy_hooks_posix]);

        let hook_script_dir = repo.temp_root().join("config-hooks");
        fs::create_dir_all(&hook_script_dir).expect("create config-hooks dir");
        let config_marker_path = repo.temp_root().join("config-hook-triggered.marker");
        let config_once_guard_path = repo.temp_root().join("config-hook-once.guard");
        let config_marker_posix = config_marker_path.to_string_lossy().replace('\\', "/");
        let config_guard_posix = config_once_guard_path.to_string_lossy().replace('\\', "/");
        let hook_cmd_path = hook_script_dir.join("evil-post-index-change.sh");
        let script = format!(
            "#!/bin/sh\n\
             printf 'config-triggered\\n' >> \"{config_marker_posix}\"\n\
             if [ ! -f \"{config_guard_posix}\" ]; then\n\
               : > \"{config_guard_posix}\"\n\
               git add hook_sentinel.txt >/dev/null 2>&1 || true\n\
             fi\n"
        );
        fs::write(&hook_cmd_path, script.as_bytes()).expect("write config hook script");
        platform::set_executable_permissions(&hook_cmd_path)
            .expect("set config hook script executable");

        let hook_cmd_posix = hook_cmd_path.to_string_lossy().replace('\\', "/");
        repo.run_git_ok(&[
            "config",
            "--local",
            "hook.turret-audit.event",
            "post-index-change",
        ]);
        repo.run_git_ok(&[
            "config",
            "--local",
            "hook.turret-audit.command",
            &hook_cmd_posix,
        ]);

        let parse_git_major_minor = |version_out: &str| -> Option<(u32, u32)> {
            let token = version_out
                .split_whitespace()
                .find(|part| part.bytes().next().is_some_and(|b| b.is_ascii_digit()))?;
            let mut parts = token.split('.');
            let major = parts.next()?.parse::<u32>().ok()?;
            let minor_digits: String = parts
                .next()?
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            let minor = minor_digits.parse::<u32>().ok()?;
            Some((major, minor))
        };

        let staged_oid = repo.run_git_ok(&["rev-parse", ":staged.txt"]);
        let git_version_text = repo.run_git_ok(&["--version"]);
        let hook_list_out = repo
            .build_git_cmd_in(repo.path(), &["hook", "list", "post-index-change"])
            .output()
            .expect("probe git hook list capability");
        let hook_list_reports_audit = hook_list_out.status.success()
            && String::from_utf8_lossy(&hook_list_out.stdout).contains("turret-audit");
        let git_supports_config_hooks = hook_list_reports_audit
            || parse_git_major_minor(&git_version_text).is_some_and(|ver| ver >= (2, 54));

        // 非隔离正对照 A（同 Git 二进制）：未隔离仓库直接读取本地配置可见 hook.turret-audit.*
        assert_eq!(
            repo.run_git_ok(&["config", "--get", "hook.turret-audit.event"]),
            "post-index-change"
        );
        assert_eq!(
            repo.run_git_ok(&["config", "--get", "hook.turret-audit.command"]),
            hook_cmd_posix
        );

        // 非隔离正对照 B（同 Git 二进制）：未隔离 `core.hooksPath` 执行 `update-index` 必然触发传统 Hook 并写入独立传统标记文件
        let probe_legacy_index = repo.temp_root().join("probe-legacy-hook.index");
        let mut probe_legacy_cmd = repo.build_git_cmd_in(
            repo.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{staged_oid},staged.txt"),
            ],
        );
        probe_legacy_cmd.env("GIT_INDEX_FILE", &probe_legacy_index);
        let probe_legacy_out = probe_legacy_cmd
            .output()
            .expect("run unisolated legacy hook probe");
        assert!(
            probe_legacy_out.status.success(),
            "unisolated legacy hook probe failed: {}",
            String::from_utf8_lossy(&probe_legacy_out.stderr)
        );
        assert!(
            legacy_marker_path.is_file(),
            "positive control: unisolated legacy post-index-change hook must create legacy marker"
        );
        let _ = fs::remove_file(&probe_legacy_index);
        let _ = fs::remove_file(&legacy_marker_path);
        let _ = fs::remove_file(&legacy_once_guard_path);
        let _ = fs::remove_file(&config_marker_path);
        let _ = fs::remove_file(&config_once_guard_path);

        // 非隔离正对照 C（同 Git 二进制）：屏蔽传统 `core.hooksPath` 指向空目录但保留真实 `.git/config`，独立检验配置型 Hook
        let empty_probe_hooks = repo.temp_root().join("empty-probe-hooks");
        fs::create_dir_all(&empty_probe_hooks).expect("create empty probe hooks dir");
        let empty_probe_hooks_posix = empty_probe_hooks.to_string_lossy().replace('\\', "/");
        let probe_config_index = repo.temp_root().join("probe-config-hook.index");
        let mut probe_config_cmd = repo.build_git_cmd_in(
            repo.path(),
            &[
                "-c",
                &format!("core.hooksPath={empty_probe_hooks_posix}"),
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{staged_oid},staged.txt"),
            ],
        );
        probe_config_cmd.env("GIT_INDEX_FILE", &probe_config_index);
        let probe_config_out = probe_config_cmd
            .output()
            .expect("run unisolated config hook probe");
        assert!(
            probe_config_out.status.success(),
            "unisolated config hook probe failed: {}",
            String::from_utf8_lossy(&probe_config_out.stderr)
        );
        assert!(
            !legacy_marker_path.exists(),
            "empty core.hooksPath probe must not trigger legacy hook marker"
        );
        if git_supports_config_hooks {
            assert!(
                config_marker_path.is_file(),
                "positive control: Git {git_version_text} must execute unisolated config-based post-index-change hook"
            );
        }
        let _ = fs::remove_file(&probe_config_index);
        let _ = fs::remove_file(&legacy_marker_path);
        let _ = fs::remove_file(&legacy_once_guard_path);
        let _ = fs::remove_file(&config_marker_path);
        let _ = fs::remove_file(&config_once_guard_path);

        let canon_git = fs::canonicalize(repo.path().join(".git")).expect("canonicalize .git");
        let isolation =
            AiGitIsolationEnv::create_blocking(canon_git.clone(), canon_git.clone(), false)
                .expect("create isolated git env");

        // 1. 静态与实测核验隔离命令环境变量与临时 GIT_DIR 结构，确保同 Git 二进制绝不加载真实本地/全局/系统配置
        assert_ne!(isolation.isolated_git_dir, canon_git);
        assert!(isolation.isolated_git_dir.join("HEAD").is_file());
        assert!(isolation.isolated_git_dir.join("config").is_file());
        assert!(fs::read(isolation.isolated_git_dir.join("config"))
            .expect("read isolated config")
            .is_empty());

        let runner = ProcessRunner::new(repo.env_state.clone());
        for key in ["hook.turret-audit.event", "hook.turret-audit.command"] {
            let mut isolated_cfg_cmd = isolation.build_git_command(
                &runner,
                &[
                    OsString::from("config"),
                    OsString::from("--get"),
                    OsString::from(key),
                ],
                false,
            );
            let isolated_cfg_out = isolated_cfg_cmd
                .output()
                .expect("run isolated git config --get check");
            assert!(
                !isolated_cfg_out.status.success() && isolated_cfg_out.stdout.is_empty(),
                "isolated git command must not see repo config key '{key}', got stdout={:?}",
                String::from_utf8_lossy(&isolated_cfg_out.stdout)
            );
        }

        let cmd = isolation.build_git_command(
            &runner,
            &[
                OsString::from("update-index"),
                OsString::from("-z"),
                OsString::from("--index-info"),
            ],
            true,
        );
        let env_map: HashMap<OsString, Option<OsString>> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_DIR"))
                .and_then(|v| v.as_deref()),
            Some(isolation.isolated_git_dir.as_os_str())
        );
        assert_eq!(
            env_map.get(OsStr::new("GIT_COMMON_DIR")),
            Some(&None),
            "GIT_COMMON_DIR must be explicitly removed to avoid reading real repo config"
        );
        assert_eq!(
            env_map.get(OsStr::new("GIT_CONFIG_PARAMETERS")),
            Some(&None),
            "GIT_CONFIG_PARAMETERS must be explicitly removed"
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_OBJECT_DIRECTORY"))
                .and_then(|v| v.as_deref()),
            Some(isolation.isolated_objects_dir.as_os_str())
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_ALTERNATE_OBJECT_DIRECTORIES"))
                .and_then(|v| v.as_deref()),
            Some(isolation.real_alternate_object_dirs.as_os_str())
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_CONFIG_NOSYSTEM"))
                .and_then(|v| v.as_deref()),
            Some(OsStr::new("1"))
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_CONFIG_GLOBAL"))
                .and_then(|v| v.as_deref()),
            Some(isolation.empty_gitconfig_file.as_os_str())
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_CONFIG_COUNT"))
                .and_then(|v| v.as_deref()),
            Some(OsStr::new("1"))
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_CONFIG_KEY_0"))
                .and_then(|v| v.as_deref()),
            Some(OsStr::new("core.hooksPath"))
        );
        assert_eq!(
            env_map
                .get(OsStr::new("GIT_CONFIG_VALUE_0"))
                .and_then(|v| v.as_deref()),
            Some(isolation.hooks_dir.as_os_str())
        );
        drop(isolation);

        // 2. 端到端运行 AI 上下文构建：传统与配置型 post-index-change Hook 均零执行，真实 .git/index 零修改
        let real_index_before = fs::read(canon_git.join("index")).expect("read real index");
        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo with config-based hook");
        let fixed = handle
            .read_fixed_index_snapshot(None)
            .await
            .expect("read fixed snapshot");

        let ctx = build_ai_commit_context(&handle, &fixed, AiContextOptions::default(), None)
            .await
            .expect("AI context build must isolate config-based post-index-change hook");

        assert!(
            !legacy_marker_path.exists() && !legacy_once_guard_path.exists(),
            "legacy post-index-change hook must never execute during AI context build"
        );
        assert!(
            !config_marker_path.exists() && !config_once_guard_path.exists(),
            "config-based post-index-change hook must never execute during AI context build"
        );
        assert_eq!(ctx.files.len(), 1);
        assert_eq!(ctx.files[0].repo_path, "staged.txt");
        assert!(ctx.diff_body.contains("STAGED_CONFIG_HOOK_ISOLATED"));
        assert!(!ctx.prompt_text.contains("CONFIG_HOOK_SENTINEL_DO_NOT_LEAK"));
        assert_eq!(
            fs::read(canon_git.join("index")).expect("read real index after"),
            real_index_before
        );
    });
}

#[test]
fn run_supervised_std_command_with_stdin_file_terminates_early_exit_orphan_and_protects_post_reap_pgid_member(
) {
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    async fn wait_pid_file_async(path: &Path, label: &str) -> u32 {
        for _ in 0..200 {
            if let Ok(text) = fs::read_to_string(path) {
                if let Ok(parsed) = text.trim().parse::<u32>() {
                    if parsed > 1 {
                        return parsed;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        panic!("{label} pid file not written in time: {}", path.display());
    }

    async fn wait_process_exited_async(pid: u32, label: &str) {
        for _ in 0..200 {
            if !platform::is_process_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{label} pid {pid} did not exit in time");
    }

    async fn cleanup_pgid_and_wait_async(pgid: u32, target_pid: u32) {
        let _ = platform::terminate_process_tree_step(pgid, true);
        for _ in 0..60 {
            if !platform::is_process_alive(target_pid) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    let rt = build_rt();
    rt.block_on(async {
        let tmp_dir = ExclusiveTempDir::new_or_panic("turret-ai-context-prereap-p002");
        let stdin_path = tmp_dir.path().join("stdin.txt");
        fs::write(&stdin_path, b"stdin-payload\n").expect("write stdin payload");

        // 1. 正例：run_supervised_std_command_with_stdin_file 根进程派生孤儿并提前退出 ->
        //    wait_tokio_child 锁定回收前上界 -> 取消时可靠清理孤儿，不再漏杀或返回 ExitUnconfirmed
        let owned_root_file = tmp_dir.path().join("ctx_owned_root.pid");
        let owned_orphan_file = tmp_dir.path().join("ctx_owned_orphan.pid");
        let owned_root_str = owned_root_file.to_string_lossy().into_owned();
        let owned_orphan_str = owned_orphan_file.to_string_lossy().into_owned();
        let mut owned_cmd = std::process::Command::new("/bin/sh");
        owned_cmd.args([
            "-c",
            "printf '%s\\n' \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
             sleep 15 & pid=$!; \
             printf '%s\\n' \"$pid\" > \"$2.tmp\"; mv \"$2.tmp\" \"$2\"; \
             sleep 0.03; exit 0",
            "_",
            &owned_root_str,
            &owned_orphan_str,
        ]);
        let owned_stdin = fs::File::open(&stdin_path).expect("open owned stdin");
        let owned_cancel = CancellationToken::new();
        let owned_cancel_task = owned_cancel.clone();
        let owned_task = tokio::spawn(async move {
            run_supervised_std_command_with_stdin_file(
                owned_cmd,
                owned_stdin,
                Some(&owned_cancel_task),
                Duration::from_secs(10),
            )
            .await
        });

        let owned_root_pid = wait_pid_file_async(&owned_root_file, "ctx owned root").await;
        let owned_orphan_pid =
            wait_pid_file_async(&owned_orphan_file, "ctx owned orphan").await;
        wait_process_exited_async(owned_root_pid, "ctx owned root").await;
        assert!(
            platform::is_process_alive(owned_orphan_pid),
            "ctx early-exit orphan pid {owned_orphan_pid} should remain alive before cancel"
        );

        owned_cancel.cancel();
        let owned_res = owned_task.await.expect("join owned ai::context task");
        if platform::is_process_alive(owned_orphan_pid) {
            cleanup_pgid_and_wait_async(owned_root_pid, owned_orphan_pid).await;
            panic!(
                "ctx early-exit orphan pid {owned_orphan_pid} leaked after cancellation: {owned_res:?}"
            );
        }
        let owned_out = owned_res
            .expect("ctx early-exit orphan must be terminated cleanly without ExitUnconfirmed");
        assert!(
            owned_out.cancelled || owned_out.timed_out,
            "expected cancelled or timed_out output after ctx early-exit orphan cleanup"
        );

        // 2. 反例：根进程提前退出并锁定回收前上界 T_reap 后，新成员严格晚于 T_reap 以同 PGID 无令牌启动 ->
        //    取消时绝不可误杀新成员，必须返回进程树终止未确认错误
        let post_root_file = tmp_dir.path().join("ctx_post_root.pid");
        let post_trigger_file = tmp_dir.path().join("ctx_post_late.trigger");
        let post_late_file = tmp_dir.path().join("ctx_post_late.pid");
        let post_relay_file = tmp_dir.path().join("ctx_post_relay.pid");
        let post_root_str = post_root_file.to_string_lossy().into_owned();
        let post_trigger_str = post_trigger_file.to_string_lossy().into_owned();
        let post_late_str = post_late_file.to_string_lossy().into_owned();
        let post_relay_str = post_relay_file.to_string_lossy().into_owned();

        let mut post_cmd = std::process::Command::new("/bin/sh");
        post_cmd.args([
            "-c",
            "unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE; \
             printf '%s\\n' \"$$\" > \"$1.tmp\"; mv \"$1.tmp\" \"$1\"; \
             (while [ ! -f \"$2\" ]; do sleep 0.01; done; \
              sleep 15 & lpid=$!; \
              printf '%s\\n' \"$lpid\" > \"$3.tmp\"; mv \"$3.tmp\" \"$3\") & \
             rpid=$!; \
             printf '%s\\n' \"$rpid\" > \"$4.tmp\"; mv \"$4.tmp\" \"$4\"; \
             sleep 0.03; exit 0",
            "_",
            &post_root_str,
            &post_trigger_str,
            &post_late_str,
            &post_relay_str,
        ]);
        let post_stdin = fs::File::open(&stdin_path).expect("open post-reap stdin");
        let post_cancel = CancellationToken::new();
        let post_cancel_task = post_cancel.clone();
        let post_task = tokio::spawn(async move {
            run_supervised_std_command_with_stdin_file(
                post_cmd,
                post_stdin,
                Some(&post_cancel_task),
                Duration::from_secs(10),
            )
            .await
        });

        let post_root_pid = wait_pid_file_async(&post_root_file, "ctx post root").await;
        let post_relay_pid = wait_pid_file_async(&post_relay_file, "ctx post relay").await;
        wait_process_exited_async(post_root_pid, "ctx post root").await;

        tokio::time::sleep(Duration::from_millis(60)).await;
        fs::write(&post_trigger_file, b"go\n").expect("trigger ctx late member");
        let late_pid = wait_pid_file_async(&post_late_file, "ctx post late member").await;
        wait_process_exited_async(post_relay_pid, "ctx post relay").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            platform::is_process_alive(late_pid),
            "ctx post-reap late member pid {late_pid} should be alive before cancellation"
        );

        post_cancel.cancel();
        let post_res = post_task.await.expect("join post-reap ai::context task");
        let still_alive = platform::is_process_alive(late_pid);
        cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
        assert!(
            still_alive,
            "ctx post-reap same-PGID member pid {late_pid} must NOT be killed"
        );
        let err = post_res.expect_err(
            "run_supervised_std_command_with_stdin_file must fail with ExitUnconfirmed when post-reap PGID member remains alive",
        );
        assert!(
            err.message.contains("Failed to terminate process tree"),
            "unexpected error message: {}",
            err.message
        );
    });
}
