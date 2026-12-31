//! M1.2 Wave 3A 后端完整回归测试套件：
//! - `c05_stash`：Stash 读写、跨进程原子 CAS 删除屏障、未跟踪/忽略覆盖保护、重复 OID、第二父独有暂存、文件目录转换与三阈值大 Diff；
//! - `c06_history`：History 分离头 Checkout/Reset、Revert 脏 Index 保护/Hook 分类/post-commit OID 归属、Hard Reset 工作区指纹与子模块保护、临写前屏障；
//! - `c07_force_push`：独立显式租约安全 Force-Push、唯一远端与 URL 锁定、冻结源 OID、fetch refspec 与配置防越权、up-to-date 过期、在途取消对账、零重试与唯一终态。
//!
//! 严守 D0 隔离红线（含独立诱饵目录前后字节与 SHA-256 核验）与零新增平台 `#[cfg]` 约束；全部使用 `tokio::runtime::Builder`。

use super::*;
use super::clone_crypto::Sha256Hasher;

mod c05_stash;
mod c05_stash_hardening;
mod c06_history;
mod c06_history_hardening;
mod c07_force_push;
mod r3_c05_stash_regressions;
mod r3_c06_history_regressions;
mod r3_c07_force_push_regressions;
mod r3_shared_concurrency_d0;
mod r5_final_closure_regressions;
mod r6_final_closure_regressions;
mod r7_final_closure_regressions;
mod r8_final_closure_regressions;

/// D0 运行时隔离实证守卫：在互不相交的 `decoy-app-data` 目录布置书签与布局哨兵文件并注册诱饵读写监测，
/// 测试前后严格核验诱饵读/写命中均为 0 且全部哨兵文件存在性、字节长度与 SHA-256 摘要零变动，同时验证 `active-app-data` 生效路径独立。
pub(super) struct D0IsolatedAppDataPair {
    _root: ExclusiveTempDir,
    pub active_dir: PathBuf,
    pub decoy_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    expected_decoy_len: usize,
    expected_decoy_sha256: String,
    decoy_layout_store_path: PathBuf,
    expected_decoy_layout_store_len: usize,
    expected_decoy_layout_store_sha256: String,
    decoy_layout_path: PathBuf,
    expected_decoy_layout_len: usize,
    expected_decoy_layout_sha256: String,
    decoy_monitor_token: u64,
}

impl Drop for D0IsolatedAppDataPair {
    fn drop(&mut self) {
        crate::AppState::unregister_test_decoy_dir(self.decoy_monitor_token);
    }
}

fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256Hasher::new();
    hasher.update(bytes);
    hasher.finalize_hex()
}

fn assert_sentinel_file_unchanged(
    path: &Path,
    label: &str,
    expected_len: usize,
    expected_sha256: &str,
) {
    assert!(
        path.exists(),
        "诱饵哨兵文件 {label} ('{}') 必须持续存在",
        path.display()
    );
    let bytes = fs::read(path).unwrap_or_else(|err| {
        panic!(
            "读取诱饵哨兵文件 {label} ('{}') 失败: {err}",
            path.display()
        )
    });
    assert_eq!(
        bytes.len(),
        expected_len,
        "诱饵哨兵文件 {label} 字节长度不得发生变化"
    );
    assert_eq!(
        sha256_hex_bytes(&bytes),
        expected_sha256,
        "诱饵哨兵文件 {label} SHA-256 摘要不得发生变化"
    );
}

impl D0IsolatedAppDataPair {
    pub fn new(prefix: &str) -> Self {
        let root = ExclusiveTempDir::new_or_panic(prefix);
        let active_dir = root.path().join("active-app-data");
        let decoy_dir = root.path().join("decoy-app-data");
        fs::create_dir_all(&active_dir).expect("create active-app-data");
        fs::create_dir_all(&decoy_dir).expect("create decoy-app-data");

        let decoy_bookmarks_path = decoy_dir.join("bookmarks.json");
        let bookmarks_sentinel = br#"{"schemaVersion":1,"folders":[{"id":"turret-d0-decoy-sentinel","name":"DO NOT TOUCH DECOY","parentId":null,"sortOrder":0}],"bookmarks":[],"recents":[]}"#;
        fs::write(&decoy_bookmarks_path, bookmarks_sentinel).expect("write decoy bookmarks.json");
        let expected_decoy_sha256 = sha256_hex_bytes(bookmarks_sentinel);

        // 同时布置真实布局存储文件名 `layout-store.json` 与 `layout.json` 哨兵
        let mut decoy_layout_snap = crate::ipc::LayoutSnapshot::default_main();
        decoy_layout_snap.width = 1444;
        let layout_store_json = serde_json::json!({
            "version": 1,
            "entries": {
                "main::__global__": decoy_layout_snap,
            },
            "writeSequences": {},
            "writeEpochs": {},
            "writerIds": {},
        });
        let layout_store_sentinel =
            serde_json::to_vec(&layout_store_json).expect("serialize decoy layout-store.json");
        let decoy_layout_store_path = decoy_dir.join("layout-store.json");
        fs::write(&decoy_layout_store_path, &layout_store_sentinel)
            .expect("write decoy layout-store.json");
        let expected_decoy_layout_store_sha256 = sha256_hex_bytes(&layout_store_sentinel);

        let decoy_layout_path = decoy_dir.join("layout.json");
        let layout_sentinel = br#"{"sentinel":"turret-d0-decoy-layout","doNotTouch":true}"#;
        fs::write(&decoy_layout_path, layout_sentinel).expect("write decoy layout.json");
        let expected_decoy_layout_sha256 = sha256_hex_bytes(layout_sentinel);

        // 哨兵写入完成后再注册诱饵读写监测，确保初始命中数为 0
        let decoy_monitor_token = crate::AppState::register_test_decoy_dir(&decoy_dir);

        Self {
            _root: root,
            active_dir,
            decoy_dir,
            decoy_bookmarks_path,
            expected_decoy_len: bookmarks_sentinel.len(),
            expected_decoy_sha256,
            decoy_layout_store_path,
            expected_decoy_layout_store_len: layout_store_sentinel.len(),
            expected_decoy_layout_store_sha256,
            decoy_layout_path,
            expected_decoy_layout_len: layout_sentinel.len(),
            expected_decoy_layout_sha256,
            decoy_monitor_token,
        }
    }

    /// 构造绑定隔离 `active-app-data` 的 `AppState` 并核对实际配置路径严格指向 `active_dir`（与 `decoy_dir` 互不相交）
    pub fn create_app_state(&self, git_envs: Vec<(OsString, OsString)>) -> crate::AppState {
        let app_state = crate::AppState::with_data_dir(&self.active_dir);
        let configured = app_state
            .repo_manager
            .configured_data_dir()
            .expect("configured active data dir");
        assert_eq!(configured, self.active_dir);
        assert_ne!(configured, self.decoy_dir);
        app_state.repo_manager.set_git_env_overrides(git_envs);
        app_state
    }

    /// 断言诱饵目录读/写命中均为 0，且全部哨兵文件存在性、字节长度与 SHA-256 摘要完全未变（W3A-R3-P1-12）
    pub fn assert_decoy_untouched(&self) {
        let (read_hits, write_hits) =
            crate::AppState::snapshot_test_decoy_hits(self.decoy_monitor_token);
        assert!(
            read_hits.is_empty(),
            "检测到诱饵应用数据目录发生意外只读访问（read_hits={}）: {:?}",
            read_hits.len(),
            read_hits
        );
        assert!(
            write_hits.is_empty(),
            "检测到诱饵应用数据目录发生意外写入访问（write_hits={}）: {:?}",
            write_hits.len(),
            write_hits
        );
        assert_sentinel_file_unchanged(
            &self.decoy_bookmarks_path,
            "bookmarks.json",
            self.expected_decoy_len,
            &self.expected_decoy_sha256,
        );
        assert_sentinel_file_unchanged(
            &self.decoy_layout_store_path,
            "layout-store.json",
            self.expected_decoy_layout_store_len,
            &self.expected_decoy_layout_store_sha256,
        );
        assert_sentinel_file_unchanged(
            &self.decoy_layout_path,
            "layout.json",
            self.expected_decoy_layout_len,
            &self.expected_decoy_layout_sha256,
        );
    }

    /// 检测错误选址与意外读取诱饵目录：向给定 `app_state` 发起 `bookmarks_list`，若返回包含诱饵哨兵文件夹则立刻失败（W3A-R2-P1-15）
    pub async fn assert_no_accidental_decoy_read(&self, app_state: &crate::AppState) {
        let snap = crate::commands::bookmarks_list_in_state(app_state)
            .await
            .expect("list bookmarks on isolated state");
        assert!(
            !snap
                .folders
                .iter()
                .any(|f| f.id == "turret-d0-decoy-sentinel" || f.name == "DO NOT TOUCH DECOY"),
            "isolated AppState MUST NOT read decoy bookmarks sentinel: {snap:?}"
        );
    }
}

/// 工作区单条盘面真值记录（不跟随符号链接，区分普通文件原始字节、符号链接目标字节与目录，W3A-R3-P1-12）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WorktreeTruthEntryKind {
    File(Vec<u8>),
    Symlink(Vec<u8>),
    Dir,
}

/// 独立只读 Git 仓库完整真值快照（强制 `GIT_OPTIONAL_LOCKS=0` 与 `--no-optional-locks`，W3A-R3-P1-12）
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReadonlyGitTruthSnapshot {
    pub status_v2_z: Vec<u8>,
    pub ls_files_stage_z: Vec<u8>,
    pub head_oid: String,
    pub head_raw_bytes: Vec<u8>,
    pub all_refs: Vec<u8>,
    pub stash_reflog: Option<Vec<u8>>,
    pub raw_index_bytes: Option<Vec<u8>>,
    pub worktree_entries: Vec<(Vec<u8>, WorktreeTruthEntryKind)>,
}

/// 递归采集工作区盘面完整真值：跳过 `.git`、不跟随符号链接，按相对路径原始字节升序排序（零平台条件编译）
fn collect_worktree_truth_entries(
    dir: &Path,
    rel_prefix: &[u8],
    out: &mut Vec<(Vec<u8>, WorktreeTruthEntryKind)>,
) {
    let entries = fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("遍历工作区目录 '{}' 失败: {err}", dir.display()));
    for entry_res in entries {
        let entry = entry_res.expect("read worktree dir entry");
        let name_os = entry.file_name();
        if name_os == std::ffi::OsStr::new(".git") {
            continue;
        }
        let mut rel_bytes = Vec::with_capacity(
            rel_prefix.len() + usize::from(!rel_prefix.is_empty()) + name_os.len(),
        );
        if !rel_prefix.is_empty() {
            rel_bytes.extend_from_slice(rel_prefix);
            rel_bytes.push(b'/');
        }
        rel_bytes.extend_from_slice(name_os.as_encoded_bytes());

        let entry_path = entry.path();
        let meta = fs::symlink_metadata(&entry_path).unwrap_or_else(|err| {
            panic!(
                "读取工作区条目 '{}' 元数据失败: {err}",
                entry_path.display()
            )
        });
        let ft = meta.file_type();
        if ft.is_symlink() {
            let target = fs::read_link(&entry_path).unwrap_or_else(|err| {
                panic!("读取符号链接 '{}' 目标失败: {err}", entry_path.display())
            });
            out.push((
                rel_bytes,
                WorktreeTruthEntryKind::Symlink(target.as_os_str().as_encoded_bytes().to_vec()),
            ));
        } else if ft.is_dir() {
            out.push((rel_bytes.clone(), WorktreeTruthEntryKind::Dir));
            collect_worktree_truth_entries(&entry_path, &rel_bytes, out);
        } else {
            let bytes = fs::read(&entry_path).unwrap_or_else(|err| {
                panic!(
                    "读取工作区文件 '{}' 原始字节失败: {err}",
                    entry_path.display()
                )
            });
            out.push((rel_bytes, WorktreeTruthEntryKind::File(bytes)));
        }
    }
}

/// 独立只读 Git 完整真值探针（强制 `GIT_OPTIONAL_LOCKS=0` 与 `--no-optional-locks`，兼容 linked worktree，W3A-R3-P1-12）
pub(super) fn readonly_git_truth_probe(
    env_state: &EnvFixState,
    repo_dir: &Path,
    isolated_envs: &[(OsString, OsString)],
) -> ReadonlyGitTruthSnapshot {
    let mut envs = isolated_envs.to_vec();
    envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
    let run_checked = |args: &[&str]| {
        let out = build_isolated_test_git_cmd(env_state, repo_dir, args, &envs)
            .output()
            .expect("run readonly git truth probe");
        assert!(
            out.status.success(),
            "readonly probe git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };

    let status_v2_z = run_checked(&[
        "--no-optional-locks",
        "status",
        "--porcelain=v2",
        "-z",
        "--branch",
    ]);
    let ls_files_stage_z = run_checked(&["--no-optional-locks", "ls-files", "--stage", "-z"]);
    let head_oid =
        String::from_utf8_lossy(&run_checked(&["--no-optional-locks", "rev-parse", "HEAD"]))
            .trim()
            .to_string();

    let git_paths = crate::git::state::resolve_git_paths(repo_dir)
        .expect("resolve git_dir for readonly truth probe");
    let head_raw_bytes =
        fs::read(git_paths.git_dir.join("HEAD")).expect("read <git_dir>/HEAD raw bytes");
    let all_refs = run_checked(&[
        "--no-optional-locks",
        "for-each-ref",
        "--format=%(refname)%00%(objectname)%00%(symref)",
    ]);

    let has_stash_ref = build_isolated_test_git_cmd(
        env_state,
        repo_dir,
        &[
            "--no-optional-locks",
            "show-ref",
            "--verify",
            "--quiet",
            "refs/stash",
        ],
        &envs,
    )
    .output()
    .expect("check refs/stash existence")
    .status
    .success();
    let stash_reflog = if has_stash_ref {
        Some(run_checked(&[
            "--no-optional-locks",
            "log",
            "-g",
            "--format=%H%x00%gd%x00%gs",
            "refs/stash",
        ]))
    } else {
        None
    };

    let index_path = git_paths.git_dir.join("index");
    let raw_index_bytes = match fs::read(&index_path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => panic!("读取原始 index 文件 '{}' 失败: {err}", index_path.display()),
    };

    let mut worktree_entries = Vec::new();
    collect_worktree_truth_entries(repo_dir, &[], &mut worktree_entries);
    worktree_entries.sort_by(|a, b| a.0.cmp(&b.0));

    ReadonlyGitTruthSnapshot {
        status_v2_z,
        ls_files_stage_z,
        head_oid,
        head_raw_bytes,
        all_refs,
        stash_reflog,
        raw_index_bytes,
        worktree_entries,
    }
}

/// 在隔离临时根下构造带本地 bare 远端的双克隆环境 `(bare_dir, clone_a, clone_b)`
pub(super) struct DualCloneBareFixture {
    _guard: ExclusiveTempDir,
    pub bare_dir: PathBuf,
    pub clone_a: PathBuf,
    pub clone_b: PathBuf,
    home_dir: PathBuf,
    xdg_dir: PathBuf,
    empty_gitconfig: PathBuf,
    pub env_state: EnvFixState,
}

impl DualCloneBareFixture {
    pub fn new(prefix: &str) -> Self {
        let guard = ExclusiveTempDir::new_or_panic(prefix);
        let bare_dir = guard.path().join("remote.git");
        let clone_a = guard.path().join("clone-a");
        let clone_b = guard.path().join("clone-b");
        let home_dir = guard.path().join("iso-home");
        let xdg_dir = guard.path().join("iso-xdg");
        let empty_gitconfig = guard.path().join("empty.gitconfig");
        fs::create_dir_all(&bare_dir).expect("create bare_dir");
        fs::create_dir_all(&home_dir).expect("create home_dir");
        fs::create_dir_all(&xdg_dir).expect("create xdg_dir");
        fs::write(&empty_gitconfig, b"").expect("create empty.gitconfig");
        let env_state = EnvFixState::new();

        let fx = Self {
            _guard: guard,
            bare_dir,
            clone_a,
            clone_b,
            home_dir,
            xdg_dir,
            empty_gitconfig,
            env_state,
        };

        fx.git_ok_in(&fx.bare_dir, &["init", "--bare", "--template=", "-b", "main"]);
        let bare_str = fx.bare_dir.to_string_lossy().into_owned();
        let a_str = fx.clone_a.to_string_lossy().into_owned();
        let b_str = fx.clone_b.to_string_lossy().into_owned();

        fx.git_ok_in(
            fx._guard.path(),
            &["clone", "--template=", &bare_str, &a_str],
        );
        fx.configure_clone(&fx.clone_a);
        fx.git_ok_in(&fx.clone_a, &["checkout", "-b", "main"]);
        fs::write(fx.clone_a.join("app.txt"), b"v1-base\n").expect("write app.txt");
        fx.git_ok_in(&fx.clone_a, &["add", "app.txt"]);
        fx.git_ok_in(&fx.clone_a, &["commit", "-m", "feat: base commit X"]);
        fx.git_ok_in(&fx.clone_a, &["push", "-u", "origin", "main"]);

        fx.git_ok_in(
            fx._guard.path(),
            &["clone", "--template=", "-b", "main", &bare_str, &b_str],
        );
        fx.configure_clone(&fx.clone_b);
        fx
    }

    pub fn origin_push_url(&self, clone_dir: &Path) -> String {
        self.git_readonly_stdout_in(clone_dir, &["remote", "get-url", "--push", "origin"])
    }

    /// 显式使用 `--no-optional-locks` 与 `GIT_OPTIONAL_LOCKS=0` 执行只读 Git 探针（W3A-R2-P1-15）
    pub fn git_readonly_stdout_in(&self, cwd: &Path, args: &[&str]) -> String {
        let mut envs = self.isolated_git_envs();
        envs.push((OsString::from("GIT_OPTIONAL_LOCKS"), OsString::from("0")));
        let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 1);
        if !args.contains(&"--no-optional-locks") {
            full_args.push("--no-optional-locks");
        }
        full_args.extend_from_slice(args);
        let out = build_isolated_test_git_cmd(&self.env_state, cwd, &full_args, &envs)
            .output()
            .expect("run isolated readonly git probe in dual clone");
        assert!(
            out.status.success(),
            "readonly git {full_args:?} in {} failed:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn configure_clone(&self, repo_dir: &Path) {
        self.git_ok_in(repo_dir, &["config", "--local", "user.name", "Turret Test"]);
        self.git_ok_in(
            repo_dir,
            &["config", "--local", "user.email", "test@turret.local"],
        );
        self.git_ok_in(repo_dir, &["config", "--local", "core.autocrlf", "false"]);
        self.git_ok_in(repo_dir, &["config", "--local", "commit.gpgsign", "false"]);
        self.git_ok_in(repo_dir, &["config", "--local", "tag.gpgsign", "false"]);
        self.git_ok_in(
            repo_dir,
            &["config", "--local", "core.hooksPath", ".git/hooks"],
        );
    }

    pub fn isolated_git_envs(&self) -> Vec<(OsString, OsString)> {
        vec![
            (OsString::from("HOME"), path_for_git_env(&self.home_dir)),
            (
                OsString::from("USERPROFILE"),
                path_for_git_env(&self.home_dir),
            ),
            (
                OsString::from("XDG_CONFIG_HOME"),
                path_for_git_env(&self.xdg_dir),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                path_for_git_env(&self.empty_gitconfig),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                path_for_git_env(&self.empty_gitconfig),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (OsString::from("GIT_ATTR_NOSYSTEM"), OsString::from("1")),
            (
                OsString::from("GIT_AUTHOR_NAME"),
                OsString::from("Turret Test"),
            ),
            (
                OsString::from("GIT_AUTHOR_EMAIL"),
                OsString::from("test@turret.local"),
            ),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_NAME"),
                OsString::from("Turret Test"),
            ),
            (
                OsString::from("GIT_COMMITTER_EMAIL"),
                OsString::from("test@turret.local"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ]
    }

    pub fn git_ok_in(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        let envs = self.isolated_git_envs();
        let out = build_isolated_test_git_cmd(&self.env_state, cwd, args, &envs)
            .output()
            .expect("run isolated git in dual clone");
        assert!(
            out.status.success(),
            "git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    pub fn git_stdout_in(&self, cwd: &Path, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.git_ok_in(cwd, args).stdout)
            .trim()
            .to_string()
    }
}
