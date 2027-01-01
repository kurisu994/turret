use super::*;

mod branch_track_r3_regressions;
mod branch_track_r4_regressions;
mod branch_track_upstream;
mod branch_track_upstream_edge;
mod clone_b06_b08_regressions;
mod identity_guard;
mod m12_wave2a;
mod m12_wave3a;
mod m12_wave4a;

fn build_test_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime")
}

/// 判断测试 Git 命令参数是否属于只读查询子命令（自动附加 `--no-optional-locks` 与 `GIT_OPTIONAL_LOCKS=0`，RES-R1-P2-03 / W3A-R2-P1-15）
fn is_readonly_test_git_subcommand(args: &[&str]) -> bool {
    let mut idx = 0usize;
    while idx < args.len() {
        let tok = args[idx];
        if matches!(
            tok,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
        ) {
            idx += 2;
            continue;
        }
        if tok.starts_with('-') {
            idx += 1;
            continue;
        }
        let rest = &args[idx + 1..];
        return matches!(
            tok,
            "rev-parse"
                | "ls-files"
                | "symbolic-ref"
                | "show-ref"
                | "log"
                | "status"
                | "diff"
                | "diff-tree"
                | "cat-file"
                | "for-each-ref"
                | "ls-tree"
                | "merge-base"
                | "fsck"
                | "rev-list"
                | "check-attr"
                | "check-ignore"
                | "check-ref-format"
                | "describe"
                | "ls-remote"
                | "show"
                | "var"
        ) || (tok == "worktree" && rest.first() == Some(&"list"))
            || (tok == "stash" && matches!(rest.first(), Some(&"list" | &"show")))
            || (tok == "remote"
                && (rest.is_empty()
                    || rest
                        .iter()
                        .all(|a| matches!(*a, "-v" | "--verbose"))
                    || matches!(rest.first(), Some(&"get-url" | &"show"))))
            || (tok == "tag"
                && (rest.is_empty()
                    || rest.iter().any(|a| matches!(*a, "-l" | "--list"))))
            || (tok == "branch"
                && (rest.is_empty()
                    || rest.iter().any(|a| {
                        matches!(*a, "-l" | "--list" | "--show-current" | "-a" | "-r" | "-v")
                    })))
            || (tok == "config"
                && rest.iter().any(|a| {
                    matches!(
                        *a,
                        "--get" | "--get-all" | "--list" | "-l" | "--get-regexp" | "--get-urlmatch"
                    )
                }));
    }
    false
}

/// 统一构造经平台进程策略（Windows `CREATE_NO_WINDOW` 与后台非交互隔离）封装的隔离测试 Git 命令（RES-R1-P1-15 / P2-03）：
/// 仅在 `build_std_command_os` 内剥离一次继承 `GIT_*`，随后注入受控隔离变量，并在未显式测试自定义认证时保持后台非交互保护；只读探针自动附加 `GIT_OPTIONAL_LOCKS=0`。
fn build_isolated_test_git_cmd(
    env_state: &EnvFixState,
    cwd: &Path,
    args: &[&str],
    extra_envs: &[(OsString, OsString)],
) -> std::process::Command {
    let git_bin = env_state.resolve_git_program(None);
    let template_spec = platform::build_git_command_spec(
        platform::current_platform(),
        Some(&git_bin),
        &[],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let is_readonly = is_readonly_test_git_subcommand(args);
    let mut final_args: Vec<OsString> = Vec::with_capacity(args.len() + 1);
    if is_readonly && !args.contains(&"--no-optional-locks") {
        final_args.push(OsString::from("--no-optional-locks"));
    }
    final_args.extend(args.iter().map(OsString::from));
    let os_spec = platform::OsCommandSpec {
        program: OsString::from(git_bin),
        args: final_args,
        cwd: Some(cwd.to_path_buf()),
        policy: template_spec.policy,
    };
    let mut cmd = platform::build_std_command_os(&os_spec);
    let mut has_custom_ssh = false;
    let mut has_custom_askpass = false;
    for (k, v) in extra_envs {
        if k.to_string_lossy().eq_ignore_ascii_case("GIT_SSH_COMMAND") {
            has_custom_ssh = true;
        }
        if k.to_string_lossy().eq_ignore_ascii_case("GIT_ASKPASS") {
            has_custom_askpass = true;
        }
        cmd.env(k, v);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    if !has_custom_askpass {
        cmd.env("GIT_ASKPASS", "").env("SSH_ASKPASS", "");
    }
    if !has_custom_ssh {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    if is_readonly {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    }
    cmd
}

/// 跨平台（POSIX + Windows）编译零依赖原生 `git` / `git.exe` 透明审计间谍二进制并缓存字节（零平台 `#[cfg]`；I-R2-P1-13 内层真 Git 在 Windows 上同样强制 `CREATE_NO_WINDOW`）
fn build_cross_platform_git_spy_binary_bytes() -> &'static [u8] {
    static SPY_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    SPY_BYTES.get_or_init(|| {
            let build_dir = ExclusiveTempDir::new_or_panic("turret-git-spy-build");
            let src_path = build_dir.path().join("git_spy.rs");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let out_name = if is_windows { "git.exe" } else { "git" };
            let out_path = build_dir.path().join(out_name);
            let inner_imports = if is_windows {
                "use std::os::windows::process::CommandExt;\n"
            } else {
                ""
            };
            let inner_flag_snippet = if is_windows {
                "    const CREATE_NO_WINDOW: u32 = 0x0800_0000;\n    inner_cmd.creation_flags(CREATE_NO_WINDOW);\n"
            } else {
                ""
            };
            let inner_cnw_json = if is_windows { "true" } else { "false" };
            let spy_source = format!(
                r#"use std::env;
use std::fs::{{self, OpenOptions}};
use std::io::Write;
{inner_imports}use std::process::{{Command, Stdio}};

fn esc(s: &str) -> String {{
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {{
        match ch {{
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {{
                out.push_str(&format!("\\u{{:04x}}", c as u32));
            }}
            c => out.push(c),
        }}
    }}
    out.push('"');
    out
}}

fn main() {{
    let exe = env::current_exe().expect("resolve spy exe path");
    let cfg_path = exe.parent().expect("spy parent").join("git_spy.cfg");
    let cfg_raw = fs::read_to_string(&cfg_path).expect("read git_spy.cfg");
    let mut lines = cfg_raw.lines();
    let real_git = lines.next().expect("real_git line in git_spy.cfg").trim().to_string();
    let log_path = lines.next().expect("log_path line in git_spy.cfg").trim().to_string();

    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let argv_json: Vec<String> = args_os
        .iter()
        .map(|a| esc(&a.to_string_lossy()))
        .collect();
    let get_var = |k: &str| env::var(k).unwrap_or_default();
    let record = format!(
        "{{{{ \"cwd\":{{}},\"argv\":[{{}}],\"home\":{{}},\"userprofile\":{{}},\"xdg\":{{}},\"global\":{{}},\"system\":{{}},\"nosystem\":{{}},\"optionalLocks\":{{}},\"innerCreateNoWindow\":{inner_cnw_json}}}}}\n",
        esc(&cwd),
        argv_json.join(","),
        esc(&get_var("HOME")),
        esc(&get_var("USERPROFILE")),
        esc(&get_var("XDG_CONFIG_HOME")),
        esc(&get_var("GIT_CONFIG_GLOBAL")),
        esc(&get_var("GIT_CONFIG_SYSTEM")),
        esc(&get_var("GIT_CONFIG_NOSYSTEM")),
        esc(&get_var("GIT_OPTIONAL_LOCKS")),
    );
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .expect("open git spy log");
    file.write_all(record.as_bytes()).expect("write git spy log");
    let _ = file.flush();

    let mut inner_cmd = Command::new(&real_git);
    inner_cmd
        .args(&args_os)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
{inner_flag_snippet}    let status = inner_cmd
        .status()
        .expect("spawn real git from spy");
    std::process::exit(status.code().unwrap_or(1));
}}
"#
            );
            fs::write(&src_path, spy_source).expect("write git_spy.rs");

            let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
                if platform::current_platform() == PlatformTarget::Windows {
                    OsString::from("rustc.exe")
                } else {
                    OsString::from("rustc")
                }
            });
            let template_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let compile_spec = platform::OsCommandSpec {
                program: rustc_bin,
                args: vec![
                    OsString::from("--edition=2021"),
                    src_path.as_os_str().to_os_string(),
                    OsString::from("-o"),
                    out_path.as_os_str().to_os_string(),
                ],
                cwd: Some(build_dir.path().to_path_buf()),
                policy: template_spec.policy,
            };
            let out = platform::build_std_command_os(&compile_spec)
                .output()
                .expect("compile cross-platform git spy binary via rustc");
            assert!(
                out.status.success(),
                "rustc failed compiling git spy binary:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read(&out_path).expect("read compiled git spy binary bytes")
        })
}

struct TempGitRepo {
    _guard: ExclusiveTempDir,
    repo_dir: PathBuf,
    home_dir: PathBuf,
    xdg_dir: PathBuf,
    empty_gitconfig: PathBuf,
    env_state: EnvFixState,
}

impl TempGitRepo {
    fn new(prefix: &str, with_initial_commit: bool) -> Self {
        let guard = ExclusiveTempDir::new_or_panic(prefix);
        let repo_dir = guard.path().join("repo");
        let home_dir = guard.path().join("iso-home");
        let xdg_dir = guard.path().join("iso-xdg");
        let empty_gitconfig = guard.path().join("empty.gitconfig");
        fs::create_dir_all(&repo_dir).expect("create repo dir");
        fs::create_dir_all(&home_dir).expect("create iso-home dir");
        fs::create_dir_all(&xdg_dir).expect("create iso-xdg dir");
        fs::write(&empty_gitconfig, b"").expect("create isolated gitconfig");
        let env_state = EnvFixState::new();

        let repo = Self {
            _guard: guard,
            repo_dir,
            home_dir,
            xdg_dir,
            empty_gitconfig,
            env_state,
        };
        repo.git_ok(&["init", "--template=", "-b", "main"]);
        repo.git_ok(&["config", "--local", "user.name", "Turret Writer Test"]);
        repo.git_ok(&["config", "--local", "user.email", "writer@turret.local"]);
        repo.git_ok(&["config", "--local", "core.autocrlf", "false"]);
        repo.git_ok(&["config", "--local", "commit.gpgsign", "false"]);
        repo.git_ok(&["config", "--local", "tag.gpgsign", "false"]);
        repo.git_ok(&["config", "--local", "core.hooksPath", ".git/hooks"]);
        if with_initial_commit {
            repo.write_file("README.md", b"# Initial\n");
            repo.write_file("tracked.txt", b"base line\n");
            repo.git_ok(&["add", "README.md", "tracked.txt"]);
            repo.git_ok(&["commit", "-m", "chore: initial commit"]);
        }
        repo
    }

    fn path(&self) -> &Path {
        &self.repo_dir
    }

    fn isolated_git_envs(&self) -> Vec<(OsString, OsString)> {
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
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ]
    }

    fn new_isolated_manager(&self, data_dir: &Path) -> RepoManager {
        let mgr = RepoManager::new_with_data_dir(self.env_state.clone(), data_dir);
        mgr.set_git_env_overrides(self.isolated_git_envs());
        mgr
    }

    fn write_file(&self, rel: &str, bytes: &[u8]) {
        let full = self.repo_dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, bytes).expect("write repo file");
    }

    fn read_file(&self, rel: &str) -> Vec<u8> {
        fs::read(self.repo_dir.join(rel)).expect("read repo file")
    }

    fn git_raw(&self, args: &[&str]) -> std::process::Output {
        let extra_envs = vec![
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
            (
                OsString::from("GIT_AUTHOR_NAME"),
                OsString::from("Turret Writer Test"),
            ),
            (
                OsString::from("GIT_AUTHOR_EMAIL"),
                OsString::from("writer@turret.local"),
            ),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_NAME"),
                OsString::from("Turret Writer Test"),
            ),
            (
                OsString::from("GIT_COMMITTER_EMAIL"),
                OsString::from("writer@turret.local"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ];
        build_isolated_test_git_cmd(&self.env_state, &self.repo_dir, args, &extra_envs)
            .output()
            .expect("run isolated git command")
    }

    fn git_ok(&self, args: &[&str]) -> std::process::Output {
        let out = self.git_raw(args);
        assert!(
            out.status.success(),
            "git {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn git_stdout(&self, args: &[&str]) -> String {
        String::from_utf8_lossy(&self.git_ok(args).stdout).into_owned()
    }
}

#[test]
fn validate_write_paths_rejects_unsafe_inputs_and_accepts_safe_relative_paths() {
    let dir = ExclusiveTempDir::new_or_panic("turret-writer-path-check");
    let root = fs::canonicalize(dir.path()).expect("canonicalize temp root");

    assert_eq!(
        validate_write_repo_paths_sync(&root, &[])
            .expect_err("empty list must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    let unsafe_cases = [
        "",
        "gitraw:",
        "gitraw:lit:",
        "gitraw:zz",
        "gitraw:abc",
        "foo\0bar",
        "gitraw:666f6f00626172",
        "/etc/passwd",
        "\\etc\\passwd",
        "\\\\server\\share\\file.txt",
        "C:\\Windows\\System32\\cmd.exe",
        "c:/repo/file.txt",
        "..",
        "../secret.txt",
        "src/../secret.txt",
        "src/..",
        "src\\..\\secret.txt",
        ".",
        "./README.md",
        "src/./main.rs",
        "src//main.rs",
        "src/",
        ".git",
        ".GIT",
        ".git/config",
        ".git/hooks/pre-commit",
        "sub/.git",
        "sub/.git/HEAD",
        "sub\\.git\\config",
    ];

    for bad in unsafe_cases {
        let err = match validate_single_write_path(&root, bad) {
            Ok(_) => panic!("unsafe path '{bad}' must be rejected"),
            Err(err) => err,
        };
        assert_eq!(err.code, AppErrorCode::InvalidInput);
    }

    let safe_cases = [
        "README.md",
        "src/main.rs",
        ".gitignore",
        ".gitattributes",
        ".gitmodules",
        ".github/workflows/ci.yml",
        "docs/中文 路径/说明 文件.md",
        "-leading-dash.txt",
        "glob[1]*.txt",
        "gitraw:lit:gitraw:ff",
    ];
    let owned: Vec<String> = safe_cases.iter().map(|s| (*s).to_string()).collect();
    let validated =
        validate_write_repo_paths_sync(&root, &owned).expect("all safe paths must pass");
    assert_eq!(validated.len(), safe_cases.len());
}

#[test]
fn stage_and_unstage_paths_cover_normal_unborn_partial_deleted_and_external_lock() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 正常仓：新增、修改、已删除跟踪文件、半选与撤暂存不改工作区
        let repo = TempGitRepo::new("turret-writer-stage-normal", true);
        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open normal repo");

        repo.write_file("new_file.txt", b"new content\n");
        repo.write_file("tracked.txt", b"modified v1\n");
        fs::remove_file(repo.path().join("README.md")).expect("delete README.md");

        let snap1 = handle.refresh_snapshot(None).await.expect("refresh");
        assert!(snap1.state_version > snap0.state_version);

        // 过期版本必须被拒并返回 StaleState
        let stale_err = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["new_file.txt".to_string()],
                operation_id: "op-stage-stale".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("stale stage must fail");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        assert_eq!(stale_err.latest_state_version, Some(snap1.state_version));

        // 外部 index.lock 存在时返回 ExternalLock 且绝不删除锁文件
        let lock_path = handle.git_dir().join("index.lock");
        fs::write(&lock_path, b"external-lock-sentinel").expect("write external index.lock");
        let lock_err = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["new_file.txt".to_string()],
                operation_id: "op-stage-locked".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("external lock must block stage");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert_eq!(
            fs::read(&lock_path).expect("lock file must remain"),
            b"external-lock-sentinel"
        );
        fs::remove_file(&lock_path).expect("remove test index.lock");

        // 暂存新增、修改、已删除跟踪文件
        let snap2 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec![
                    "new_file.txt".to_string(),
                    "tracked.txt".to_string(),
                    "README.md".to_string(),
                ],
                operation_id: "op-stage-all".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("stage new/modified/deleted should succeed");

        fn find<'a>(s: &'a RepoSnapshot, p: &str) -> &'a crate::ipc::FileStatusEntry {
            s.files
                .iter()
                .find(|f| f.repo_path == p)
                .expect("expected entry")
        }
        assert_eq!(
            find(&snap2, "new_file.txt").index_status,
            FileChangeStatus::Added
        );
        assert_eq!(
            find(&snap2, "tracked.txt").index_status,
            FileChangeStatus::Modified
        );
        assert_eq!(
            find(&snap2, "README.md").index_status,
            FileChangeStatus::Deleted
        );

        // 撤暂存 tracked.txt 与 new_file.txt：工作区字节必须原样保留
        repo.write_file("tracked.txt", b"modified v2 worktree\n");
        let snap2_wt = handle.refresh_snapshot(None).await.expect("refresh wt");
        let snap3 = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["tracked.txt".to_string(), "new_file.txt".to_string()],
                operation_id: "op-unstage-normal".to_string(),
                expected_state_version: snap2_wt.state_version,
                expected_index_version: snap2_wt.index_version,
            },
            None,
        )
        .await
        .expect("unstage on normal repo should succeed");

        assert_eq!(repo.read_file("tracked.txt"), b"modified v2 worktree\n");
        assert_eq!(repo.read_file("new_file.txt"), b"new content\n");
        assert_eq!(
            find(&snap3, "tracked.txt").index_status,
            FileChangeStatus::Unmodified
        );
        assert_eq!(
            find(&snap3, "tracked.txt").worktree_status,
            FileChangeStatus::Modified
        );
        assert_eq!(
            find(&snap3, "new_file.txt").worktree_status,
            FileChangeStatus::Untracked
        );

        // 2. Unborn 空仓：撤暂存使用 `git update-index --force-remove -z --stdin`，不改工作区，重复撤暂存幂等安全
        let unborn = TempGitRepo::new("turret-writer-stage-unborn", false);
        let (u_handle, _) = manager
            .open_repo_handle(unborn.path(), None)
            .await
            .expect("open unborn repo");

        unborn.write_file("alpha.txt", b"alpha bytes\n");
        unborn.write_file("beta.txt", b"beta bytes\n");
        unborn.write_file("unselected.txt", b"untouched worktree\n");
        let u_snap0 = u_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh unborn");
        assert_eq!(u_snap0.head_kind, HeadKind::Unborn);

        let u_snap1 = stage_paths(
            &u_handle,
            StagePathsRequest {
                repo_id: u_handle.repo_id().to_string(),
                paths: vec!["alpha.txt".to_string(), "beta.txt".to_string()],
                operation_id: "op-unborn-stage".to_string(),
                expected_state_version: u_snap0.state_version,
                expected_index_version: u_snap0.index_version,
            },
            None,
        )
        .await
        .expect("stage in unborn repo");

        let u_snap2 = unstage_paths(
            &u_handle,
            UnstagePathsRequest {
                repo_id: u_handle.repo_id().to_string(),
                paths: vec!["alpha.txt".to_string()],
                operation_id: "op-unborn-unstage-1".to_string(),
                expected_state_version: u_snap1.state_version,
                expected_index_version: u_snap1.index_version,
            },
            None,
        )
        .await
        .expect("first unstage in unborn repo");
        assert_eq!(unborn.read_file("alpha.txt"), b"alpha bytes\n");
        assert_eq!(unborn.read_file("unselected.txt"), b"untouched worktree\n");
        assert_eq!(
            find(&u_snap2, "alpha.txt").worktree_status,
            FileChangeStatus::Untracked
        );
        assert_eq!(
            find(&u_snap2, "beta.txt").index_status,
            FileChangeStatus::Added
        );

        // 重复撤暂存已撤的 alpha.txt（beta.txt 仍暂存）：幂等成功且工作区文件零修改
        let u_snap3 = unstage_paths(
            &u_handle,
            UnstagePathsRequest {
                repo_id: u_handle.repo_id().to_string(),
                paths: vec!["alpha.txt".to_string()],
                operation_id: "op-unborn-unstage-repeat".to_string(),
                expected_state_version: u_snap2.state_version,
                expected_index_version: u_snap2.index_version,
            },
            None,
        )
        .await
        .expect("duplicate unstage in unborn repo must be idempotent");
        assert_eq!(unborn.read_file("alpha.txt"), b"alpha bytes\n");
        assert_eq!(unborn.read_file("unselected.txt"), b"untouched worktree\n");
        assert_eq!(
            find(&u_snap3, "beta.txt").index_status,
            FileChangeStatus::Added
        );
    });
}

#[test]
fn commit_preserves_long_message_handles_amend_hooks_and_no_verify_honestly() {
    let rt = build_test_rt();
    rt.block_on(async {
            // 1. Unborn HEAD 禁止 amend
            let unborn = TempGitRepo::new("turret-writer-commit-unborn", false);
            let manager = RepoManager::new(unborn.env_state.clone());
            let (u_handle, _) = manager
                .open_repo_handle(unborn.path(), None)
                .await
                .expect("open unborn");
            unborn.write_file("init.txt", b"hello\n");
            let u_snap = u_handle.refresh_snapshot(None).await.expect("refresh");
            let u_staged = stage_paths(
                &u_handle,
                StagePathsRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    paths: vec!["init.txt".to_string()],
                    operation_id: "op-u-stage".to_string(),
                    expected_state_version: u_snap.state_version,
                    expected_index_version: u_snap.index_version,
                },
                None,
            )
            .await
            .expect("stage init.txt");

            let amend_unborn_err = commit(
                &u_handle,
                CommitRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    subject: "feat: invalid amend".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-u-amend".to_string(),
                    expected_state_version: u_staged.state_version,
                    expected_index_version: u_staged.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("amend on unborn HEAD must return InvalidInput");
            assert_eq!(amend_unborn_err.code, AppErrorCode::InvalidInput);

            // 2. 长标题 (>100 字符) + 多段长正文 (>100 字符含 # 行) 完整无截断保留
            let repo = TempGitRepo::new("turret-writer-commit-full", true);
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open commit repo");
            repo.write_file("feature.txt", b"feature payload\n");
            let snap1 = handle.refresh_snapshot(None).await.expect("refresh");
            let snap2 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["feature.txt".to_string()],
                    operation_id: "op-c-stage".to_string(),
                    expected_state_version: snap1.state_version,
                    expected_index_version: snap1.index_version,
                },
                None,
            )
            .await
            .expect("stage feature.txt");

            let long_subject = format!("feat(writer): {}", "x".repeat(95));
            let long_body = format!(
                "First paragraph with more than seventy-two characters: {}\n\n# Keep Hash Heading\nSecond paragraph intact.",
                "y".repeat(90)
            );
            let commit_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: long_subject.clone(),
                    body: long_body.clone(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-c-long".to_string(),
                    expected_state_version: snap2.state_version,
                    expected_index_version: snap2.index_version,
                },
                None,
                None,
            )
            .await
            .expect("long commit should succeed");
            assert!(!commit_out.commit_oid.is_empty());
            assert!(commit_out.skipped_hooks.is_empty());
            assert!(commit_out.skipped_hooks_note.is_none());

            let recorded_msg = repo.git_stdout(&["log", "-1", "--format=%B"]);
            assert_eq!(recorded_msg.trim_end(), format!("{long_subject}\n\n{long_body}"));

            // 3. 仅改提交消息的 --amend 成功
            let amend_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat(writer): amended message only".to_string(),
                    body: String::new(),
                    amend: true,
                    no_verify: false,
                    operation_id: "op-c-amend".to_string(),
                    expected_state_version: commit_out.snapshot.state_version,
                    expected_index_version: commit_out.snapshot.index_version,
                },
                None,
                None,
            )
            .await
            .expect("message-only amend should succeed");
            assert_ne!(amend_out.commit_oid, commit_out.commit_oid);
            assert_eq!(
                repo.git_stdout(&["log", "-1", "--format=%s"]).trim(),
                "feat(writer): amended message only"
            );

            // 4. pre-commit Hook 改 Index 后失败：实时转发输出、脱敏 stderr、返回 HookFailed 并推进最新版本号
            let hook_path = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(hook_path.parent().expect("hooks dir")).expect("create hooks dir");
            fs::write(
                &hook_path,
                "#!/bin/sh\necho 'hook-stdout: scanning'\nprintf 'hook-mutated\\n' > hook_added.txt\ngit add hook_added.txt\necho 'hook-stderr: failed Bearer secret_hook_tok_123' >&2\nexit 1\n",
            )
            .expect("write pre-commit hook");
            platform::set_executable_permissions(&hook_path).expect("chmod pre-commit");

            repo.write_file("next.txt", b"next\n");
            let snap_next = handle.refresh_snapshot(None).await.expect("refresh next");
            let snap_next_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["next.txt".to_string()],
                    operation_id: "op-stage-next".to_string(),
                    expected_state_version: snap_next.state_version,
                    expected_index_version: snap_next.index_version,
                },
                None,
            )
            .await
            .expect("stage next.txt");

            let streamed_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let sink_capture = Arc::clone(&streamed_lines);
            let sink: HookOutputSink = Arc::new(move |line: &str| {
                sink_capture
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });

            let hook_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: trigger hook".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-c-hook-fail".to_string(),
                    expected_state_version: snap_next_staged.state_version,
                    expected_index_version: snap_next_staged.index_version,
                },
                Some(sink),
                None,
            )
            .await
            .expect_err("failing pre-commit hook must return HookFailed");

            assert_eq!(hook_err.code, AppErrorCode::HookFailed);
            assert!(hook_err.latest_state_version.unwrap_or(0) > snap_next_staged.state_version);
            assert!(hook_err.latest_index_version.unwrap_or(0) > snap_next_staged.index_version);
            assert!(!hook_err.message.contains("secret_hook_tok_123"));
            let captured = streamed_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            assert!(captured.iter().any(|l| l.contains("hook-stdout: scanning")));
            assert!(captured
                .iter()
                .all(|l| !l.contains("secret_hook_tok_123")));
            assert!(handle
                .latest_snapshot()
                .files
                .iter()
                .any(|f| f.repo_path == "hook_added.txt"));

            // 5. no_verify 跳过 pre-commit 与 commit-msg 并如实记录跳过范围说明
            let cur_snap = handle.latest_snapshot();
            let nv_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: bypass verify hooks".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: true,
                    operation_id: "op-c-no-verify".to_string(),
                    expected_state_version: cur_snap.state_version,
                    expected_index_version: cur_snap.index_version,
                },
                None,
                None,
            )
            .await
            .expect("no_verify should bypass pre-commit hook");
            assert_eq!(
                nv_out.skipped_hooks,
                vec!["pre-commit".to_string(), "commit-msg".to_string()]
            );
            assert!(nv_out
                .skipped_hooks_note
                .as_deref()
                .is_some_and(|n| n.contains("pre-commit") && n.contains("commit-msg")));

            // 6. no_verify 不可绕过签名失败，仍如实返回 GitCliFailed（非 HookFailed）
            repo.git_ok(&["config", "--local", "commit.gpgsign", "true"]);
            repo.git_ok(&[
                "config",
                "--local",
                "gpg.program",
                "nonexistent-turret-gpg-bin-404",
            ]);
            repo.write_file("signed.txt", b"signed\n");
            let s_pre = handle.refresh_snapshot(None).await.expect("refresh signed");
            let s_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["signed.txt".to_string()],
                    operation_id: "op-stage-signed".to_string(),
                    expected_state_version: s_pre.state_version,
                    expected_index_version: s_pre.index_version,
                },
                None,
            )
            .await
            .expect("stage signed.txt");

            let sign_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: signing must fail".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: true,
                    operation_id: "op-c-sign-fail".to_string(),
                    expected_state_version: s_staged.state_version,
                    expected_index_version: s_staged.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("signing failure must not be skipped by no_verify");
            assert_eq!(sign_err.code, AppErrorCode::GitCliFailed);
        });
}

#[test]
fn create_branch_at_head_keeps_detached_head_and_validates_names() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-branch", true);
        let head_oid = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
        repo.git_ok(&["checkout", "--detach", &head_oid]);

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open detached repo");
        assert_eq!(snap.head_kind, HeadKind::Detached);

        for bad_name in [
            "", "   ", "-bad", "HEAD", "@", "a..b", "foo.lock", "foo@{1}", "a b",
        ] {
            let err = match create_branch_at_head(
                &handle,
                CreateBranchAtHeadRequest::new(bad_name, "op-bad-branch"),
                None,
            )
            .await
            {
                Ok(_) => panic!("invalid branch name '{bad_name}' must fail"),
                Err(err) => err,
            };
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }

        let created = create_branch_at_head(
            &handle,
            CreateBranchAtHeadRequest::new("feature/keep-detached", "op-good-branch"),
            None,
        )
        .await
        .expect("create branch at detached HEAD should succeed");
        assert_eq!(created.branch_name, "feature/keep-detached");
        assert_eq!(created.target_oid, head_oid);
        assert_eq!(created.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(
            created.snapshot.head_oid.as_deref(),
            Some(head_oid.as_str())
        );
        assert_eq!(
            repo.git_stdout(&["rev-parse", "refs/heads/feature/keep-detached"])
                .trim(),
            head_oid
        );
    });
}

#[test]
fn execute_operation_exit_handles_merge_rebase_cherry_pick_revert_and_forbids_merge_skip() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-op-exit", true);
        repo.git_ok(&["checkout", "-b", "topic"]);
        repo.write_file("tracked.txt", b"topic line\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: topic change"]);

        repo.git_ok(&["checkout", "main"]);
        repo.write_file("tracked.txt", b"main line\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: main change"]);

        // 1. 触发 Merge 冲突
        let merge_out = repo.git_raw(&["merge", "topic"]);
        assert!(!merge_out.status.success());

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap_merge) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open merging repo");
        assert_eq!(snap_merge.operation_kind, RepoOperationKind::Merging);
        assert_eq!(snap_merge.conflict_count, 1);

        // Merge 绝不伪造 Skip
        let skip_err = execute_operation_exit(
            &handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-merge-skip"),
            None,
        )
        .await
        .expect_err("merge skip must be rejected");
        assert_eq!(skip_err.code, AppErrorCode::InvalidInput);

        // 未解决冲突 Continue 返回 RepoConflict 且保留 Merging 状态
        let cont_err = execute_operation_exit(
            &handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-merge-cont-conflict"),
            None,
        )
        .await
        .expect_err("merge continue with conflict must return RepoConflict");
        assert_eq!(cont_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            handle.latest_snapshot().operation_kind,
            RepoOperationKind::Merging
        );

        // 解决冲突并暂存后 Continue 正常完成（不阻塞编辑器）
        repo.write_file("tracked.txt", b"resolved line\n");
        let s_res = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh resolved");
        let _ = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["tracked.txt".to_string()],
                operation_id: "op-stage-resolved".to_string(),
                expected_state_version: s_res.state_version,
                expected_index_version: s_res.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved conflict");

        let after_cont = execute_operation_exit(
            &handle,
            OperationExitRequest::new(OperationExitAction::Continue, "op-merge-cont-ok"),
            None,
        )
        .await
        .expect("merge continue after resolving conflict should succeed");
        assert_eq!(after_cont.operation_kind, RepoOperationKind::None);
        assert_eq!(after_cont.conflict_count, 0);

        // 无进行中操作时返回 InvalidInput
        let none_err = execute_operation_exit(
            &handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-none-abort"),
            None,
        )
        .await
        .expect_err("abort when no operation active must fail");
        assert_eq!(none_err.code, AppErrorCode::InvalidInput);

        // 2. Rebase 冲突 -> Skip 与 Abort 验证
        let rb_repo = TempGitRepo::new("turret-writer-op-rebase", true);
        rb_repo.git_ok(&["checkout", "-b", "rb-topic"]);
        rb_repo.write_file("tracked.txt", b"rb topic\n");
        rb_repo.git_ok(&["add", "tracked.txt"]);
        rb_repo.git_ok(&["commit", "-m", "feat: rb topic"]);
        rb_repo.git_ok(&["checkout", "main"]);
        rb_repo.write_file("tracked.txt", b"rb main\n");
        rb_repo.git_ok(&["add", "tracked.txt"]);
        rb_repo.git_ok(&["commit", "-m", "feat: rb main"]);
        rb_repo.git_ok(&["checkout", "rb-topic"]);
        let rb_out = rb_repo.git_raw(&["rebase", "main"]);
        assert!(!rb_out.status.success());

        let (rb_handle, rb_snap) = manager
            .open_repo_handle(rb_repo.path(), None)
            .await
            .expect("open rebasing repo");
        assert_eq!(rb_snap.operation_kind, RepoOperationKind::Rebasing);

        let after_skip = execute_operation_exit(
            &rb_handle,
            OperationExitRequest::new(OperationExitAction::Skip, "op-rb-skip"),
            None,
        )
        .await
        .expect("rebase skip should succeed");
        assert_eq!(after_skip.operation_kind, RepoOperationKind::None);

        // 3. CherryPick 冲突 -> Abort 验证
        let cp_repo = TempGitRepo::new("turret-writer-op-cp", true);
        cp_repo.git_ok(&["checkout", "-b", "cp-topic"]);
        cp_repo.write_file("tracked.txt", b"cp topic\n");
        cp_repo.git_ok(&["add", "tracked.txt"]);
        cp_repo.git_ok(&["commit", "-m", "feat: cp topic"]);
        let cp_oid = cp_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        cp_repo.git_ok(&["checkout", "main"]);
        cp_repo.write_file("tracked.txt", b"cp main\n");
        cp_repo.git_ok(&["add", "tracked.txt"]);
        cp_repo.git_ok(&["commit", "-m", "feat: cp main"]);
        let cp_out = cp_repo.git_raw(&["cherry-pick", &cp_oid]);
        assert!(!cp_out.status.success());

        let (cp_handle, cp_snap) = manager
            .open_repo_handle(cp_repo.path(), None)
            .await
            .expect("open cherry-picking repo");
        assert_eq!(cp_snap.operation_kind, RepoOperationKind::CherryPicking);

        let after_cp_abort = execute_operation_exit(
            &cp_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-cp-abort"),
            None,
        )
        .await
        .expect("cherry-pick abort should succeed");
        assert_eq!(after_cp_abort.operation_kind, RepoOperationKind::None);

        // 4. Revert 冲突 -> Abort 验证
        let rv_repo = TempGitRepo::new("turret-writer-op-revert", true);
        rv_repo.write_file("tracked.txt", b"v2\n");
        rv_repo.git_ok(&["add", "tracked.txt"]);
        rv_repo.git_ok(&["commit", "-m", "feat: v2"]);
        let v2_oid = rv_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        rv_repo.write_file("tracked.txt", b"v3\n");
        rv_repo.git_ok(&["add", "tracked.txt"]);
        rv_repo.git_ok(&["commit", "-m", "feat: v3"]);
        let rv_out = rv_repo.git_raw(&["revert", "--no-edit", &v2_oid]);
        assert!(!rv_out.status.success());

        let (rv_handle, rv_snap) = manager
            .open_repo_handle(rv_repo.path(), None)
            .await
            .expect("open reverting repo");
        assert_eq!(rv_snap.operation_kind, RepoOperationKind::Reverting);

        let after_rv_abort = execute_operation_exit(
            &rv_handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-rv-abort"),
            None,
        )
        .await
        .expect("revert abort should succeed");
        assert_eq!(after_rv_abort.operation_kind, RepoOperationKind::None);
    });
}

#[test]
fn classify_error_helpers_distinguish_locks_signing_and_hooks() {
    let fake_git_dir = PathBuf::from("/tmp/fake-repo/.git");
    let lock_output = CommandOutput {
        status_code: Some(128),
        success: false,
        stdout: Vec::new(),
        stderr: b"fatal: Unable to create '/tmp/fake-repo/.git/index.lock': File exists.\n"
            .to_vec(),
        cancelled: false,
        timed_out: false,
        stream_drain_timed_out: false,
    };
    let lock_err = classify_commit_error(
        &lock_output,
        &fake_git_dir,
        "op-lock",
        &HookFailureEvidence::Trace2NoHookFailure,
    );
    assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
    assert!(lock_err.retryable);

    let sign_output = CommandOutput {
        status_code: Some(128),
        success: false,
        stdout: Vec::new(),
        stderr: b"error: gpg failed to sign the data\nfatal: failed to write commit object\n"
            .to_vec(),
        cancelled: false,
        timed_out: false,
        stream_drain_timed_out: false,
    };
    let sign_err = classify_commit_error(
        &sign_output,
        &fake_git_dir,
        "op-sign",
        &HookFailureEvidence::Trace2NoHookFailure,
    );
    assert_eq!(sign_err.code, AppErrorCode::GitCliFailed);

    // 未知或本地化 Git 错误即使曾执行过成功的 Hook，也绝不误报为 HookFailed
    let unknown_localized_output = CommandOutput {
        status_code: Some(128),
        success: false,
        stdout: Vec::new(),
        stderr: "致命错误：无法写入对象库 https://alice:topsecret@example.com/r.git\n"
            .as_bytes()
            .to_vec(),
        cancelled: false,
        timed_out: false,
        stream_drain_timed_out: false,
    };
    let unknown_no_hook_err = classify_commit_error(
        &unknown_localized_output,
        &fake_git_dir,
        "op-unknown-1",
        &HookFailureEvidence::Trace2NoHookFailure,
    );
    assert_eq!(unknown_no_hook_err.code, AppErrorCode::GitCliFailed);
    assert!(!unknown_no_hook_err.message.contains("topsecret"));

    let unknown_unavailable_err = classify_commit_error(
        &unknown_localized_output,
        &fake_git_dir,
        "op-unknown-2",
        &HookFailureEvidence::Unavailable,
    );
    assert_eq!(unknown_unavailable_err.code, AppErrorCode::GitCliFailed);
    assert!(!unknown_unavailable_err.message.contains("topsecret"));

    // 仅当存在可验证的 Hook 失败证据时才归类为 HookFailed 并脱敏诊断
    let hook_output = CommandOutput {
        status_code: Some(1),
        success: false,
        stdout: Vec::new(),
        stderr: b"lint error https://alice:topsecret@example.com/r.git\n".to_vec(),
        cancelled: false,
        timed_out: false,
        stream_drain_timed_out: false,
    };
    let hook_err = classify_commit_error(
        &hook_output,
        &fake_git_dir,
        "op-hook",
        &HookFailureEvidence::VerifiedTrace2 {
            hook_name: Some("pre-commit".to_string()),
            exit_code: Some(1),
        },
    );
    assert_eq!(hook_err.code, AppErrorCode::HookFailed);
    assert!(!hook_err.message.contains("topsecret"));

    // 验证 trace2 NDJSON 解析器区分顶层 Hook 失败、Hook 成功后普通失败以及嵌套子进程
    let trace_hook_fail = concat!(
            "{\"event\":\"version\",\"sid\":\"root-1\"}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-1\",\"child_id\":0,\"child_class\":\"hook\",\"argv\":[\".git/hooks/pre-commit\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-1\",\"child_id\":0,\"code\":1}\n"
        );
    assert_eq!(
        parse_trace2_hook_failure_evidence(trace_hook_fail.as_bytes()),
        HookFailureEvidence::VerifiedTrace2 {
            hook_name: Some("pre-commit".to_string()),
            exit_code: Some(1),
        }
    );

    let trace_hook_ok_then_gpg_fail = concat!(
            "{\"event\":\"version\",\"sid\":\"root-2\"}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-2\",\"child_id\":0,\"child_class\":\"hook\",\"argv\":[\".git/hooks/pre-commit\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-2\",\"child_id\":0,\"code\":0}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-2\",\"child_id\":1,\"argv\":[\"gpg\",\"--status-fd=2\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-2\",\"child_id\":1,\"code\":2}\n"
        );
    assert_eq!(
        parse_trace2_hook_failure_evidence(trace_hook_ok_then_gpg_fail.as_bytes()),
        HookFailureEvidence::Trace2NoHookFailure
    );
}

#[test]
fn stage_and_unstage_forbid_directory_recursion_and_handle_file_replaced_by_dir() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-p1-01-dir-guard", true);
        repo.write_file("d", b"original tracked file d\n");
        repo.write_file("nested/keep.txt", b"tracked inside nested\n");
        repo.git_ok(&["add", "d", "nested/keep.txt"]);
        repo.git_ok(&["commit", "-m", "chore: add file d and nested dir"]);

        // 1. 已追踪文件 `d` 被删除且工作区被同名目录 `d/private.txt` 取代
        fs::remove_file(repo.path().join("d")).expect("remove tracked file d");
        repo.write_file("d/private.txt", b"private secret must never be staged\n");
        // 2. 新建普通未追踪目录 `untracked_dir/secret.txt` 以及修改已追踪目录内文件
        repo.write_file("untracked_dir/secret.txt", b"untracked secret\n");
        repo.write_file("nested/keep.txt", b"modified inside nested\n");

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open p1-01 repo");

        // 直接 stage 未追踪目录或已追踪子目录必须立即拒绝
        for bad_dir in ["untracked_dir", "nested"] {
            let latest = handle.latest_snapshot();
            let err = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec![bad_dir.to_string()],
                    operation_id: format!("op-stage-dir-{bad_dir}"),
                    expected_state_version: latest.state_version,
                    expected_index_version: latest.index_version,
                },
                None,
            )
            .await
            .expect_err("staging a directory path must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
        let cur_snap = handle.latest_snapshot();
        assert!(!cur_snap.allowed_actions.has_staged_changes);

        // 仅选择删除项 `d`：必须走精确索引移除，绝不可递归暂存 `d/private.txt`
        let snap1 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["d".to_string()],
                operation_id: "op-stage-df-delete".to_string(),
                expected_state_version: cur_snap.state_version,
                expected_index_version: cur_snap.index_version,
            },
            None,
        )
        .await
        .expect("staging deleted tracked file replaced by directory must succeed");

        let staged_paths: Vec<String> = repo
            .git_stdout(&["diff", "--cached", "--name-only"])
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(staged_paths, vec!["d".to_string()]);
        assert_eq!(
            repo.read_file("d/private.txt"),
            b"private secret must never be staged\n"
        );
        let d_entry = snap1
            .files
            .iter()
            .find(|f| f.repo_path == "d")
            .expect("d entry present");
        assert_eq!(d_entry.index_status, FileChangeStatus::Deleted);
        let private_entry = snap1
            .files
            .iter()
            .find(|f| f.repo_path == "d/private.txt")
            .expect("d/private.txt must remain untracked");
        assert_eq!(private_entry.index_status, FileChangeStatus::Untracked);
        assert_eq!(private_entry.worktree_status, FileChangeStatus::Untracked);

        // `d` 已从 Index 移除后，再次对同名目录 `d` 执行 stage 必须被拒（绝不回退到递归 git add）
        let second_stage_err = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["d".to_string()],
                operation_id: "op-stage-df-second".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("staging directory d once no longer tracked in index must fail");
        assert_eq!(second_stage_err.code, AppErrorCode::InvalidInput);

        // 暂存 `nested/keep.txt` 后，对目录 `nested` 执行 unstage 必须被拒（绝不递归撤销目录）
        let cur_snap2 = handle.latest_snapshot();
        let snap2 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["nested/keep.txt".to_string()],
                operation_id: "op-stage-nested-file".to_string(),
                expected_state_version: cur_snap2.state_version,
                expected_index_version: cur_snap2.index_version,
            },
            None,
        )
        .await
        .expect("stage nested/keep.txt");

        let unstage_dir_err = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["nested".to_string()],
                operation_id: "op-unstage-nested-dir".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect_err("unstaging a directory path must be rejected");
        assert_eq!(unstage_dir_err.code, AppErrorCode::InvalidInput);

        // Unborn 仓库同样禁止对目录执行 unstage（无 `git rm -r`）
        let unborn = TempGitRepo::new("turret-writer-p1-01-unborn-dir", false);
        unborn.write_file("pkg/a.txt", b"a\n");
        unborn.write_file("pkg/b.txt", b"b\n");
        let (u_handle, u_snap0) = manager
            .open_repo_handle(unborn.path(), None)
            .await
            .expect("open unborn dir repo");
        let u_snap1 = stage_paths(
            &u_handle,
            StagePathsRequest {
                repo_id: u_handle.repo_id().to_string(),
                paths: vec!["pkg/a.txt".to_string(), "pkg/b.txt".to_string()],
                operation_id: "op-unborn-stage-pkg".to_string(),
                expected_state_version: u_snap0.state_version,
                expected_index_version: u_snap0.index_version,
            },
            None,
        )
        .await
        .expect("stage pkg files");

        let u_dir_err = unstage_paths(
            &u_handle,
            UnstagePathsRequest {
                repo_id: u_handle.repo_id().to_string(),
                paths: vec!["pkg".to_string()],
                operation_id: "op-unborn-unstage-dir".to_string(),
                expected_state_version: u_snap1.state_version,
                expected_index_version: u_snap1.index_version,
            },
            None,
        )
        .await
        .expect_err("unstaging directory on unborn repo must be rejected");
        assert_eq!(u_dir_err.code, AppErrorCode::InvalidInput);
    });
}

#[test]
fn unborn_half_staged_file_unstages_preserving_worktree_bytes_and_empty_index() {
    let rt = build_test_rt();
    rt.block_on(async {
        let unborn = TempGitRepo::new("turret-writer-p1-02-unborn-partial", false);
        let manager = RepoManager::new(unborn.env_state.clone());
        let (handle, snap0) = manager
            .open_repo_handle(unborn.path(), None)
            .await
            .expect("open unborn repo");

        // 写入 A 并暂存，再将工作区修改为 B（Index 内容同时不同于工作区与空 HEAD）
        unborn.write_file("a.txt", b"version A staged\n");
        let snap1 = handle.refresh_snapshot(None).await.expect("refresh A");
        assert!(snap1.state_version >= snap0.state_version);

        let _snap2 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["a.txt".to_string()],
                operation_id: "op-p1-02-stage-a".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("stage version A in unborn repo");

        unborn.write_file("a.txt", b"version B modified in worktree\n");
        let snap3 = handle.refresh_snapshot(None).await.expect("refresh B");

        let snap4 = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["a.txt".to_string()],
                operation_id: "op-p1-02-unstage-partial".to_string(),
                expected_state_version: snap3.state_version,
                expected_index_version: snap3.index_version,
            },
            None,
        )
        .await
        .expect("unstage half-staged file on unborn HEAD must succeed");

        assert_eq!(snap4.head_kind, HeadKind::Unborn);
        assert!(snap4.head_oid.is_none());
        assert!(!snap4.allowed_actions.has_staged_changes);
        assert_eq!(
            unborn.read_file("a.txt"),
            b"version B modified in worktree\n"
        );
        assert!(unborn.git_stdout(&["ls-files"]).trim().is_empty());
        let a_entry = snap4
            .files
            .iter()
            .find(|f| f.repo_path == "a.txt")
            .expect("a.txt entry present");
        assert_eq!(a_entry.index_status, FileChangeStatus::Untracked);
        assert_eq!(a_entry.worktree_status, FileChangeStatus::Untracked);
    });
}

#[test]
fn unstage_renamed_old_and_new_paths_atomically_clears_staged_index() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-p1-03-rename", true);
        repo.write_file("old_dir/old.ts", b"export const answer = 42;\n");
        repo.git_ok(&["add", "old_dir/old.ts"]);
        repo.git_ok(&["commit", "-m", "feat: add old.ts"]);

        // 执行真实 git mv 触发暂存区重命名（old_dir/old.ts 在工作区不存在但存于 HEAD，new_dir/new.ts 存于 Index/工作区）
        fs::create_dir_all(repo.path().join("new_dir")).expect("create new_dir");
        repo.git_ok(&["mv", "old_dir/old.ts", "new_dir/new.ts"]);

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open rename repo");
        let rename_entry = snap0
            .files
            .iter()
            .find(|f| f.repo_path == "new_dir/new.ts")
            .expect("renamed entry present");
        assert_eq!(rename_entry.index_status, FileChangeStatus::Renamed);
        assert_eq!(rename_entry.old_path.as_deref(), Some("old_dir/old.ts"));

        // 传入新旧双路径并携带重复项，验证去重并原子恢复干净 Index
        let snap1 = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec![
                    "old_dir/old.ts".to_string(),
                    "new_dir/new.ts".to_string(),
                    "old_dir/old.ts".to_string(),
                ],
                operation_id: "op-p1-03-unstage-rename".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("unstaging renamed old+new paths should succeed");

        assert!(!snap1.allowed_actions.has_staged_changes);
        assert!(repo
            .git_stdout(&["diff", "--cached", "--name-only"])
            .trim()
            .is_empty());
        assert_eq!(
            repo.read_file("new_dir/new.ts"),
            b"export const answer = 42;\n"
        );
        let old_entry = snap1
            .files
            .iter()
            .find(|f| f.repo_path == "old_dir/old.ts")
            .expect("old path restored in index as worktree-deleted");
        assert_eq!(old_entry.index_status, FileChangeStatus::Unmodified);
        assert_eq!(old_entry.worktree_status, FileChangeStatus::Deleted);
        let new_entry = snap1
            .files
            .iter()
            .find(|f| f.repo_path == "new_dir/new.ts")
            .expect("new path now untracked");
        assert_eq!(new_entry.index_status, FileChangeStatus::Untracked);
        assert_eq!(new_entry.worktree_status, FileChangeStatus::Untracked);
    });
}

#[test]
fn write_entry_rejects_mismatched_repo_id_and_binds_git_identity_env() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-p1-04-repo-id", true);
        repo.write_file("candidate.txt", b"payload\n");
        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo");

        for bad_id in ["", "   ", "repo-mismatched-other-id"] {
            let stage_err = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: bad_id.to_string(),
                    paths: vec!["candidate.txt".to_string()],
                    operation_id: "op-p1-04-stage".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect_err("stage_paths with mismatched repo_id must fail immediately");
            assert_eq!(stage_err.code, AppErrorCode::InvalidInput);

            let unstage_err = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: bad_id.to_string(),
                    paths: vec!["candidate.txt".to_string()],
                    operation_id: "op-p1-04-unstage".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect_err("unstage_paths with mismatched repo_id must fail immediately");
            assert_eq!(unstage_err.code, AppErrorCode::InvalidInput);

            let commit_err = commit(
                &handle,
                CommitRequest {
                    repo_id: bad_id.to_string(),
                    subject: "feat: wrong repo".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p1-04-commit".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("commit with mismatched repo_id must fail immediately");
            assert_eq!(commit_err.code, AppErrorCode::InvalidInput);
        }

        // 验证 build_write_git_command 显式绑定 GIT_DIR / GIT_WORK_TREE 及 linked worktree 的 GIT_COMMON_DIR
        let runner = ProcessRunner::new(repo.env_state.clone());
        let normal_ctx = WriteContext {
            repo_id: handle.repo_id().to_string(),
            operation_id: "op-env-normal".to_string(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: false,
            env_state: repo.env_state.clone(),
            git_env_overrides: Vec::new(),
            cancel: None,
            base_state_version: snap0.state_version,
            base_index_version: snap0.index_version,
        };
        let normal_cmd =
            build_write_git_command(&runner, &normal_ctx, &[OsString::from("status")], false)
                .expect("build normal write git cmd");
        let expected_gd = path_for_git_env(&normal_ctx.git_dir);
        let expected_wt = path_for_git_env(&normal_ctx.worktree_root);
        assert!(normal_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("GIT_DIR") && v == Some(expected_gd.as_os_str())));
        assert!(normal_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("GIT_WORK_TREE") && v == Some(expected_wt.as_os_str())));
        assert!(normal_cmd
            .get_envs()
            .all(|(k, v)| k != OsStr::new("GIT_COMMON_DIR") || v.is_none()));

        let linked_ctx = WriteContext {
            repo_id: "repo-linked".to_string(),
            operation_id: "op-env-linked".to_string(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().join("worktrees").join("wt1"),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: true,
            env_state: repo.env_state.clone(),
            git_env_overrides: Vec::new(),
            cancel: None,
            base_state_version: 1,
            base_index_version: 1,
        };
        let linked_cmd =
            build_write_git_command(&runner, &linked_ctx, &[OsString::from("status")], false)
                .expect("build linked write git cmd");
        let expected_common = path_for_git_env(&linked_ctx.common_dir);
        assert!(linked_cmd.get_envs().any(|(k, v)| {
            k == OsStr::new("GIT_COMMON_DIR") && v == Some(expected_common.as_os_str())
        }));
    });
}

#[test]
fn commit_rejects_external_index_change_right_before_spawn_with_stale_state() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-p1-05-race", true);
        repo.write_file("selected_a.txt", b"A payload\n");
        repo.write_file("external_b.txt", b"B external payload\n");
        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open race repo");
        let head_before = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();

        let snap_staged = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["selected_a.txt".to_string()],
                operation_id: "op-p1-05-stage-a".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect("stage selected_a.txt");

        // 在临时消息文件写完之后、`git commit` 启动前的最后复核前注入外部 `git add external_b.txt`
        let repo_dir_for_hook = repo.path().to_path_buf();
        let empty_cfg_for_hook = repo.empty_gitconfig.clone();
        let git_bin_for_hook = repo.env_state.resolve_git_program(None);
        let race_err = commit_internal(
            &handle,
            CommitRequest {
                repo_id: handle.repo_id().to_string(),
                subject: "feat: must reject external index race".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p1-05-commit-race".to_string(),
                expected_state_version: snap_staged.state_version,
                expected_index_version: snap_staged.index_version,
            },
            None,
            None,
            Some(Box::new(move || {
                let mut cmd = std::process::Command::new(&git_bin_for_hook);
                platform::strip_inherited_git_env(&mut cmd);
                let out = cmd
                    .current_dir(&repo_dir_for_hook)
                    .env("GIT_CONFIG_GLOBAL", &empty_cfg_for_hook)
                    .env("GIT_CONFIG_SYSTEM", &empty_cfg_for_hook)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .args(["add", "external_b.txt"])
                    .output()
                    .expect("external git add");
                assert!(out.status.success(), "external git add must succeed");
            })),
        )
        .await
        .expect_err("external index mutation before git commit spawn must return StaleState");

        assert_eq!(race_err.code, AppErrorCode::StaleState);
        assert_eq!(repo.git_stdout(&["rev-parse", "HEAD"]).trim(), head_before);
        assert!(handle
            .latest_snapshot()
            .files
            .iter()
            .any(|f| f.repo_path == "external_b.txt" && f.index_status == FileChangeStatus::Added));
    });
}

#[test]
fn stage_and_unstage_handle_large_batch_over_500_paths_via_pathspec_file() {
    let rt = build_test_rt();
    rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p1-06-large-batch", true);
            const BATCH_COUNT: usize = 520;
            let mut batch_paths = Vec::with_capacity(BATCH_COUNT);
            let mut total_chars = 0usize;
            for i in 0..BATCH_COUNT {
                let rel = format!(
                    "batch_paths/group_{:02}/file_{:04}_long_segment_for_windows_cmdline_limit_test.txt",
                    i / 50,
                    i
                );
                total_chars += rel.len() + 1;
                repo.write_file(&rel, b"batch payload\n");
                batch_paths.push(rel);
            }
            // 确保若直接拼接命令行参数将远超 Windows CreateProcessW 32,767 字符上限
            assert!(total_chars > 40_000);

            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, snap0) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open large batch repo");

            let snap_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: batch_paths.clone(),
                    operation_id: "op-p1-06-stage-520".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_index_version: snap0.index_version,
                },
                None,
            )
            .await
            .expect("staging 520 paths via --pathspec-from-file should succeed");

            let staged_count = repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .lines()
                .count();
            assert_eq!(staged_count, BATCH_COUNT);

            let snap_unstaged = unstage_paths(
                &handle,
                UnstagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: batch_paths,
                    operation_id: "op-p1-06-unstage-520".to_string(),
                    expected_state_version: snap_staged.state_version,
                    expected_index_version: snap_staged.index_version,
                },
                None,
            )
            .await
            .expect("unstaging 520 paths via --pathspec-from-file should succeed");

            assert!(!snap_unstaged.allowed_actions.has_staged_changes);
            assert!(repo
                .git_stdout(&["diff", "--cached", "--name-only"])
                .trim()
                .is_empty());
        });
}

#[test]
fn commit_distinguishes_created_oid_from_post_commit_moved_head_and_tightens_hook_error() {
    let rt = build_test_rt();
    rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-p2-02-04", true);
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open repo");

            // 验证 P2-16 夹具已隔离本地 core.hooksPath
            assert_eq!(
                repo.git_stdout(&["config", "--local", "--get", "core.hooksPath"])
                    .trim(),
                ".git/hooks"
            );

            // 1. P2-02: 存在执行成功的 pre-commit Hook 时，后续 GPG 签名失败必须归类为 GitCliFailed 而非 HookFailed
            let pre_hook = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");
            fs::write(&pre_hook, "#!/bin/sh\nexit 0\n").expect("write succeeding pre-commit");
            platform::set_executable_permissions(&pre_hook).expect("chmod pre-commit");

            repo.git_ok(&["config", "--local", "commit.gpgsign", "true"]);
            repo.git_ok(&[
                "config",
                "--local",
                "gpg.program",
                "nonexistent-turret-gpg-p2-02",
            ]);
            repo.write_file("p2_02.txt", b"payload\n");
            let s0 = handle.refresh_snapshot(None).await.expect("refresh");
            let s1 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["p2_02.txt".to_string()],
                    operation_id: "op-p2-02-stage".to_string(),
                    expected_state_version: s0.state_version,
                    expected_index_version: s0.index_version,
                },
                None,
            )
            .await
            .expect("stage p2_02.txt");

            let gpg_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: pre-commit ok but gpg fails".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p2-02-gpg-fail".to_string(),
                    expected_state_version: s1.state_version,
                    expected_index_version: s1.index_version,
                },
                None,
                None,
            )
            .await
            .expect_err("gpg failure after succeeding pre-commit must fail");
            assert_eq!(gpg_err.code, AppErrorCode::GitCliFailed);

            // 2. P2-04: post-commit Hook 创建新提交移动 HEAD 时，commit_oid 仍必须指向本次新建提交，
            //    而 snapshot.head_oid 如实反映重扫时的当前 HEAD
            repo.git_ok(&["config", "--local", "commit.gpgsign", "false"]);
            let post_hook = handle.common_dir().join("hooks").join("post-commit");
            fs::write(
                &post_hook,
                "#!/bin/sh\nif [ -n \"$TURRET_POST_COMMIT_MOVED\" ]; then exit 0; fi\nTURRET_POST_COMMIT_MOVED=1 git commit --allow-empty --no-verify -m \"post-commit moved HEAD\" >/dev/null 2>&1\n",
            )
            .expect("write post-commit hook");
            platform::set_executable_permissions(&post_hook).expect("chmod post-commit");

            let s2 = handle.latest_snapshot();
            let out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat: primary commit before post-commit move".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p2-04-post-move".to_string(),
                    expected_state_version: s2.state_version,
                    expected_index_version: s2.index_version,
                },
                None,
                None,
            )
            .await
            .expect("commit with post-commit hook should succeed");

            let current_head = repo.git_stdout(&["rev-parse", "HEAD"]).trim().to_string();
            assert_eq!(out.snapshot.head_oid.as_deref(), Some(current_head.as_str()));
            assert_ne!(out.commit_oid, current_head);
            assert_eq!(
                repo.git_stdout(&["log", "-1", "--format=%s", &out.commit_oid])
                    .trim(),
                "feat: primary commit before post-commit move"
            );
            assert_eq!(
                repo.git_stdout(&["log", "-1", "--format=%s", "HEAD"]).trim(),
                "post-commit moved HEAD"
            );
            assert_eq!(
                repo.git_stdout(&["rev-parse", "HEAD^"]).trim(),
                out.commit_oid
            );
        });
}

#[test]
fn hook_line_sink_timeout_aborts_forwarder_and_blocks_late_callbacks() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime");

    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-p2-03-sink-timeout", true);
        for idx in 0..25usize {
            repo.write_file(&format!("f_{idx:02}.txt"), b"x\n");
        }
        repo.git_ok(&["add", "-A"]);

        let runner = ProcessRunner::new(repo.env_state.clone());
        let cmd = runner.build_git_std_command(
            None,
            &[OsStr::new("ls-files")],
            Some(repo.path()),
            AuthMode::BackgroundNonInteractive,
            PathResolutionMode::BuiltinFastPaths,
        );

        let seen = Arc::new(StdMutex::new(Vec::<String>::new()));
        let after_return = Arc::new(AtomicBool::new(false));
        let late_callbacks = Arc::new(AtomicUsize::new(0));

        let seen_cb = Arc::clone(&seen);
        let after_cb = Arc::clone(&after_return);
        let late_cb = Arc::clone(&late_callbacks);
        let slow_sink: HookOutputSink = Arc::new(move |line: &str| {
            if after_cb.load(Ordering::SeqCst) {
                late_cb.fetch_add(1, Ordering::SeqCst);
            }
            seen_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line.to_string());
            std::thread::sleep(Duration::from_millis(20));
        });

        let outcome = run_command_with_line_sink_with_drain_timeout(
            &repo.env_state,
            cmd,
            slow_sink,
            None,
            Some(Duration::from_secs(10)),
            Duration::from_millis(30),
        )
        .await
        .expect("bounded line sink command should return cleanly");

        after_return.store(true, Ordering::SeqCst);
        let count_at_return = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();

        tokio::time::sleep(Duration::from_millis(120)).await;

        let count_after_wait = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();

        assert!(outcome.forward_timed_out);
        assert!(outcome.output.success);
        assert_eq!(outcome.output.stdout_lossy().lines().count(), 27);
        assert!(count_at_return < 27);
        assert_eq!(count_after_wait, count_at_return);
        assert_eq!(late_callbacks.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn stage_paths_rejects_bidirectional_file_directory_ancestor_conflicts_without_mutating_index() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-10c-p101-df-conflict", true);
        repo.write_file("d", b"tracked file d\n");
        repo.write_file("dir_item/file.txt", b"tracked child 1\n");
        repo.write_file("dir_item/sub/other.txt", b"tracked child 2\n");
        repo.git_ok(&["add", "d", "dir_item/file.txt", "dir_item/sub/other.txt"]);
        repo.git_ok(&["commit", "-m", "chore: seed bidirectional d/f fixtures"]);

        // 方向 A：Index/HEAD 中已有文件 `d`，工作区替换为目录 `d/private.txt`
        fs::remove_file(repo.path().join("d")).expect("remove file d");
        repo.write_file("d/private.txt", b"new child under dir d\n");

        // 方向 B：Index/HEAD 中已有目录内文件 `dir_item/*`，工作区替换为普通文件 `dir_item`
        fs::remove_dir_all(repo.path().join("dir_item")).expect("remove dir_item");
        repo.write_file("dir_item", b"replacement regular file\n");

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open bidirectional df conflict repo");

        // 1. 仅请求暂存 `d/private.txt`（未选中祖先文件 `d`）必须被拒且绝不改写 Index
        let err_a = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["d/private.txt".to_string()],
                operation_id: "op-df-dir-a-reject".to_string(),
                expected_state_version: snap0.state_version,
                expected_index_version: snap0.index_version,
            },
            None,
        )
        .await
        .expect_err("staging child under tracked index file without selecting parent must fail");
        assert_eq!(err_a.code, AppErrorCode::RepoConflict);
        let details_a = err_a.details.as_ref().expect("dir-a conflict details");
        assert_eq!(
            details_a.get("reason").and_then(serde_json::Value::as_str),
            Some("file_directory_ancestor_conflict")
        );
        assert_eq!(
            details_a
                .get("direction")
                .and_then(serde_json::Value::as_str),
            Some("ancestor_file_in_index")
        );
        assert_eq!(
            details_a.get("inHead").and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert!(repo
            .git_stdout(&["ls-files", "--", "d"])
            .lines()
            .any(|l| l == "d"));
        assert!(repo
            .git_stdout(&["ls-files", "--", "d/private.txt"])
            .trim()
            .is_empty());

        // 2. 仅请求暂存普通文件 `dir_item`（未选中 Index 子项 `dir_item/*`）必须被拒且绝不改写 Index
        let snap_cur = handle.latest_snapshot();
        let err_b = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["dir_item".to_string()],
                operation_id: "op-df-dir-b-reject".to_string(),
                expected_state_version: snap_cur.state_version,
                expected_index_version: snap_cur.index_version,
            },
            None,
        )
        .await
        .expect_err(
            "staging file replacing tracked directory without selecting children must fail",
        );
        assert_eq!(err_b.code, AppErrorCode::RepoConflict);
        let details_b = err_b.details.as_ref().expect("dir-b conflict details");
        assert_eq!(
            details_b.get("reason").and_then(serde_json::Value::as_str),
            Some("file_directory_ancestor_conflict")
        );
        assert_eq!(
            details_b
                .get("direction")
                .and_then(serde_json::Value::as_str),
            Some("descendant_files_in_index")
        );
        assert_eq!(
            details_b
                .get("totalConflictingCount")
                .and_then(serde_json::Value::as_u64),
            Some(2)
        );
        assert!(repo
            .git_stdout(&["ls-files", "--", "dir_item/file.txt"])
            .lines()
            .any(|l| l == "dir_item/file.txt"));

        // 3. 显式同时选中冲突双方（`["d", "d/private.txt"]` 与 `["dir_item", "dir_item/file.txt", "dir_item/sub/other.txt"]`）允许正常暂存
        let snap_cur2 = handle.latest_snapshot();
        let snap_after_a = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["d".to_string(), "d/private.txt".to_string()],
                operation_id: "op-df-dir-a-joint".to_string(),
                expected_state_version: snap_cur2.state_version,
                expected_index_version: snap_cur2.index_version,
            },
            None,
        )
        .await
        .expect("explicit joint staging of parent delete and child add must succeed");
        assert!(repo
            .git_stdout(&["ls-files", "--", "d/private.txt"])
            .lines()
            .any(|l| l == "d/private.txt"));

        let _snap_after_b = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec![
                    "dir_item".to_string(),
                    "dir_item/file.txt".to_string(),
                    "dir_item/sub/other.txt".to_string(),
                ],
                operation_id: "op-df-dir-b-joint".to_string(),
                expected_state_version: snap_after_a.state_version,
                expected_index_version: snap_after_a.index_version,
            },
            None,
        )
        .await
        .expect("explicit joint staging of file add and all child deletes must succeed");
        let index_dir_item = repo.git_stdout(&["ls-files", "--", "dir_item"]);
        assert_eq!(index_dir_item.trim(), "dir_item");
    });
}

#[test]
fn unstage_paths_auto_pairs_renamed_entry_when_only_new_or_old_path_is_provided() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-10f-p0n01-rename-pair", true);
        repo.write_file(
            "src/old_name.rs",
            b"pub fn greet() -> &'static str {\n    \"turret rename pair test\"\n}\n",
        );
        repo.git_ok(&["add", "src/old_name.rs"]);
        repo.git_ok(&["commit", "-m", "chore: add src/old_name.rs"]);

        // 暂存重命名 `src/old_name.rs` -> `src/new_name.rs`
        repo.git_ok(&["mv", "src/old_name.rs", "src/new_name.rs"]);

        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, snap1) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open rename pair repo");
        let renamed_entry = snap1
            .files
            .iter()
            .find(|f| f.repo_path == "src/new_name.rs")
            .expect("renamed entry must appear in snapshot");
        assert_eq!(renamed_entry.index_status, FileChangeStatus::Renamed);
        assert_eq!(renamed_entry.old_path.as_deref(), Some("src/old_name.rs"));

        // 1. 仅传入新路径：后端自动补全 `[old_path, new_path]` 撤销，绝不遗留孤立已暂存删除
        let snap_after_new_only = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["src/new_name.rs".to_string()],
                operation_id: "op-unstage-rename-new-only".to_string(),
                expected_state_version: snap1.state_version,
                expected_index_version: snap1.index_version,
            },
            None,
        )
        .await
        .expect("unstaging rename by new path only must auto-pair old path");
        assert!(!snap_after_new_only.allowed_actions.has_staged_changes);
        assert!(repo
            .git_stdout(&["diff", "--cached", "--name-only"])
            .trim()
            .is_empty());
        assert!(repo.path().join("src/new_name.rs").is_file());

        // 2. 重新暂存重命名后仅传入旧路径：后端自动补全 `[old_path, new_path]` 撤销，绝不遗留孤立已暂存新增
        repo.git_ok(&["rm", "--cached", "src/old_name.rs"]);
        repo.git_ok(&["add", "src/new_name.rs"]);
        let snap2 = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh re-staged rename");
        let snap_after_old_only = unstage_paths(
            &handle,
            UnstagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["src/old_name.rs".to_string()],
                operation_id: "op-unstage-rename-old-only".to_string(),
                expected_state_version: snap2.state_version,
                expected_index_version: snap2.index_version,
            },
            None,
        )
        .await
        .expect("unstaging rename by old path only must auto-pair new path");
        assert!(!snap_after_old_only.allowed_actions.has_staged_changes);
        assert!(repo
            .git_stdout(&["diff", "--cached", "--name-only"])
            .trim()
            .is_empty());

        // 3. 校验去重保序辅助函数
        let pairs = vec![(b"a/old.rs".to_vec(), b"b/new.rs".to_vec())];
        let expanded = expand_unstage_paths_with_rename_pairs(
            vec![
                b"keep.txt".to_vec(),
                b"b/new.rs".to_vec(),
                b"a/old.rs".to_vec(),
                b"tail.txt".to_vec(),
            ],
            &pairs,
        );
        assert_eq!(
            expanded,
            vec![
                b"keep.txt".to_vec(),
                b"a/old.rs".to_vec(),
                b"b/new.rs".to_vec(),
                b"tail.txt".to_vec(),
            ]
        );
    });
}

#[test]
fn commit_hook_output_sink_and_diagnostics_sanitize_env_and_header_secrets_on_success_and_failure()
{
    let rt = build_test_rt();
    rt.block_on(async {
            let repo = TempGitRepo::new("turret-writer-10d-hook-sanitize", true);
            let manager = RepoManager::new(repo.env_state.clone());
            let (handle, _) = manager
                .open_repo_handle(repo.path(), None)
                .await
                .expect("open hook sanitize repo");

            let pre_hook = handle.common_dir().join("hooks").join("pre-commit");
            fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");

            // 1. 成功路径：Hook 向 stdout 与 stderr 输出环境变量与连字符头凭据，全部路径均必须脱敏
            fs::write(
                &pre_hook,
                "#!/bin/sh\necho \"OPENAI_API_KEY=sk-live-secret-11111\"\necho \"X-Api-Key: hdr-secret-22222\" >&2\nexit 0\n",
            )
            .expect("write succeeding secret-emitting pre-commit");
            platform::set_executable_permissions(&pre_hook).expect("chmod pre-commit");

            repo.write_file("hook_ok.txt", b"ok\n");
            let s0 = handle.refresh_snapshot(None).await.expect("refresh");
            let s1 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["hook_ok.txt".to_string()],
                    operation_id: "op-hook-san-stage-1".to_string(),
                    expected_state_version: s0.state_version,
                    expected_index_version: s0.index_version,
                },
                None,
            )
            .await
            .expect("stage hook_ok.txt");

            let ok_sink_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let ok_sink_cb = Arc::clone(&ok_sink_lines);
            let sink1: HookOutputSink = Arc::new(move |line: &str| {
                ok_sink_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });
            let ok_out = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject:
                        "chore: verify hook stdout sanitization OPENAI_API_KEY=sk-subj-secret-99999"
                            .to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-hook-san-commit-1".to_string(),
                    expected_state_version: s1.state_version,
                    expected_index_version: s1.index_version,
                },
                Some(sink1),
                None,
            )
            .await
            .expect("commit with succeeding hook should succeed");

            let ok_joined_sink = ok_sink_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            for text in [&ok_joined_sink, &ok_out.hook_stdout, &ok_out.hook_stderr] {
                assert!(!text.contains("sk-live-secret-11111"));
                assert!(!text.contains("hdr-secret-22222"));
                assert!(!text.contains("sk-subj-secret-99999"));
            }
            assert!(ok_out.hook_stdout.contains("[REDACTED]"));
            assert!(ok_out.hook_stderr.contains("[REDACTED]"));
            assert!(ok_joined_sink.contains("[REDACTED]"));

            // 直接校验仅 stdout 输出凭据时的失败诊断组装同样经过统一脱敏
            let stdout_only_detail = assemble_sanitized_hook_failure_detail(
                "",
                "OPENAI_API_KEY=sk-stdout-only-55555\nX-Api-Key: hdr-stdout-only-66666\n",
            )
            .expect("stdout-only hook diagnostic must be preserved after sanitization");
            assert!(!stdout_only_detail.contains("sk-stdout-only-55555"));
            assert!(!stdout_only_detail.contains("hdr-stdout-only-66666"));
            assert!(stdout_only_detail.contains("[REDACTED]"));

            // 2. 失败路径：Hook 输出敏感环境变量与连字符认证头后非零退出，实时回调与 AppError 均必须脱敏
            fs::write(
                &pre_hook,
                "#!/bin/sh\necho \"OPENAI_API_KEY_PROD=sk-fail-secret-33333\" >&2\necho \"X-Api-Key: hdr-fail-secret-44444\" >&2\nexit 1\n",
            )
            .expect("write failing secret-emitting pre-commit");
            platform::set_executable_permissions(&pre_hook).expect("chmod failing pre-commit");

            repo.write_file("hook_fail.txt", b"fail\n");
            let s2 = handle.refresh_snapshot(None).await.expect("refresh 2");
            let s3 = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["hook_fail.txt".to_string()],
                    operation_id: "op-hook-san-stage-2".to_string(),
                    expected_state_version: s2.state_version,
                    expected_index_version: s2.index_version,
                },
                None,
            )
            .await
            .expect("stage hook_fail.txt");

            let fail_sink_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
            let fail_sink_cb = Arc::clone(&fail_sink_lines);
            let sink2: HookOutputSink = Arc::new(move |line: &str| {
                fail_sink_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_string());
            });
            let fail_err = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "chore: verify hook output sanitization on failure".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-hook-san-commit-2".to_string(),
                    expected_state_version: s3.state_version,
                    expected_index_version: s3.index_version,
                },
                Some(sink2),
                None,
            )
            .await
            .expect_err("commit with failing hook must return HookFailed");

            assert_eq!(fail_err.code, AppErrorCode::HookFailed);
            let fail_joined_sink = fail_sink_lines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            let err_stderr = fail_err
                .details
                .as_ref()
                .and_then(|d| d.get("stderr"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            for text in [&fail_joined_sink, fail_err.message.as_str(), err_stderr] {
                assert!(!text.contains("sk-fail-secret-33333"));
                assert!(!text.contains("hdr-fail-secret-44444"));
            }
            assert!(fail_err.message.contains("[REDACTED]"));
            assert!(err_stderr.contains("[REDACTED]"));
            assert!(fail_joined_sink.contains("[REDACTED]"));
        });
}

#[test]
fn commit_hook_stream_and_diagnostics_redact_shared_key_colon_headers_idempotently() {
    // 1. 直接验证 Hook 脱敏入口对 SharedKey 含冒号多词元值及自定义连字符敏感头的 1/2/3 轮严格幂等性
    let direct_samples = [
        (
            "X-Auth-Token: SharedKey demo:YWJjZA==",
            "X-Auth-Token: [REDACTED]",
        ),
        (
            "Authorization: SharedKey account:YWJjZA==",
            "Authorization: [REDACTED]",
        ),
        (
            "X-Custom-Secret: CustomScheme svc:c2VjcmV0PQ==",
            "X-Custom-Secret: [REDACTED]",
        ),
        (
            "X-Service-Credential: SharedKeyLite acct:YWJjZA== extra_part",
            "X-Service-Credential: [REDACTED]",
        ),
        (
            "X-Custom-Key: MyScheme kid:a2V5X3ZhbA==",
            "X-Custom-Key: [REDACTED]",
        ),
        (
            "X-Service-Auth: SharedKey tenant:YXV0aF92YWw=",
            "X-Service-Auth: [REDACTED]",
        ),
    ];
    for (raw, expected) in direct_samples {
        let p1 = sanitize_hook_diagnostic(raw);
        let p2 = sanitize_hook_diagnostic(&p1);
        let p3 = sanitize_hook_diagnostic(&p2);
        assert_eq!(
            p1, expected,
            "hook diagnostic redaction mismatch for {raw:?}"
        );
        assert_eq!(
            p2, p1,
            "hook diagnostic 2nd pass must be idempotent for {raw:?}"
        );
        assert_eq!(
            p3, p1,
            "hook diagnostic 3rd pass must be idempotent for {raw:?}"
        );
    }

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-writer-p0-06-sharedkey-hook", true);
        let manager = RepoManager::new(repo.env_state.clone());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open sharedkey hook repo");

        let pre_hook = handle.common_dir().join("hooks").join("pre-commit");
        fs::create_dir_all(pre_hook.parent().expect("hooks dir")).expect("create hooks dir");

        let leaked_fragments = [
            "demo:YWJjZA==",
            "account:YWJjZA==",
            "YWJjZA==",
            "demo:",
            "account:",
            "c2VjcmV0PQ==",
            "extra_part",
            "a2V5X3ZhbA==",
        ];

        // 2. 成功路径（含分片写入与无末尾换行尾行）：实时 Hook 输出流与 CommitOutcome 均完整脱敏且 1/2/3 轮幂等
        fs::write(
            &pre_hook,
            concat!(
                "#!/bin/sh\n",
                "printf 'X-Auth-Token: SharedKey '\n",
                "printf 'demo:YWJjZA==\\n'\n",
                "echo 'Authorization: SharedKey account:YWJjZA==' >&2\n",
                "echo 'X-Custom-Secret: CustomScheme svc:c2VjcmV0PQ==' >&2\n",
                "printf 'X-Service-Credential: SharedKeyLite acct:YWJjZA== extra_part' >&2\n",
                "exit 0\n",
            ),
        )
        .expect("write succeeding sharedkey pre-commit hook");
        platform::set_executable_permissions(&pre_hook).expect("chmod pre-commit");

        repo.write_file("sharedkey_ok.txt", b"ok\n");
        let s0 = handle.refresh_snapshot(None).await.expect("refresh ok");
        let s1 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["sharedkey_ok.txt".to_string()],
                operation_id: "op-p0-06-stage-ok".to_string(),
                expected_state_version: s0.state_version,
                expected_index_version: s0.index_version,
            },
            None,
        )
        .await
        .expect("stage sharedkey_ok.txt");

        let ok_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
        let ok_lines_cb = Arc::clone(&ok_lines);
        let ok_sink: HookOutputSink = Arc::new(move |line: &str| {
            ok_lines_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line.to_string());
        });

        let ok_outcome = commit(
            &handle,
            CommitRequest {
                repo_id: handle.repo_id().to_string(),
                subject: "chore: verify colon-header hook stream redaction".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p0-06-commit-ok".to_string(),
                expected_state_version: s1.state_version,
                expected_index_version: s1.index_version,
            },
            Some(ok_sink),
            None,
        )
        .await
        .expect("commit with succeeding sharedkey hook must succeed");

        let ok_stream_joined = ok_lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join("\n");
        for surface in [
            ok_stream_joined.as_str(),
            ok_outcome.hook_stdout.as_str(),
            ok_outcome.hook_stderr.as_str(),
        ] {
            for secret in leaked_fragments {
                assert!(
                    !surface.contains(secret),
                    "SharedKey secret fragment {secret:?} leaked in success surface: {surface:?}"
                );
            }
            let r2 = sanitize_hook_diagnostic(surface);
            let r3 = sanitize_hook_diagnostic(&r2);
            assert_eq!(
                r2, surface,
                "2nd pass must be idempotent on success surface"
            );
            assert_eq!(
                r3, surface,
                "3rd pass must be idempotent on success surface"
            );
        }
        assert!(ok_stream_joined.contains("X-Auth-Token: [REDACTED]"));
        assert!(ok_stream_joined.contains("Authorization: [REDACTED]"));
        assert!(ok_stream_joined.contains("X-Custom-Secret: [REDACTED]"));
        assert!(ok_stream_joined.contains("X-Service-Credential: [REDACTED]"));

        // 3. 失败路径：实时回调、AppError.message 与 AppError.details.stderr 全部完整脱敏且 1/2/3 轮幂等
        fs::write(
            &pre_hook,
            concat!(
                "#!/bin/sh\n",
                "echo 'X-Auth-Token: SharedKey demo:YWJjZA==' >&2\n",
                "echo 'Authorization: SharedKey account:YWJjZA==' >&2\n",
                "echo 'X-Custom-Key: MyScheme kid:a2V5X3ZhbA==' >&2\n",
                "exit 1\n",
            ),
        )
        .expect("write failing sharedkey pre-commit hook");
        platform::set_executable_permissions(&pre_hook).expect("chmod failing pre-commit");

        repo.write_file("sharedkey_fail.txt", b"fail\n");
        let s2 = handle.refresh_snapshot(None).await.expect("refresh fail");
        let s3 = stage_paths(
            &handle,
            StagePathsRequest {
                repo_id: handle.repo_id().to_string(),
                paths: vec!["sharedkey_fail.txt".to_string()],
                operation_id: "op-p0-06-stage-fail".to_string(),
                expected_state_version: s2.state_version,
                expected_index_version: s2.index_version,
            },
            None,
        )
        .await
        .expect("stage sharedkey_fail.txt");

        let fail_lines = Arc::new(StdMutex::new(Vec::<String>::new()));
        let fail_lines_cb = Arc::clone(&fail_lines);
        let fail_sink: HookOutputSink = Arc::new(move |line: &str| {
            fail_lines_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(line.to_string());
        });

        let fail_err = commit(
            &handle,
            CommitRequest {
                repo_id: handle.repo_id().to_string(),
                subject: "chore: verify colon-header hook failure redaction".to_string(),
                body: String::new(),
                amend: false,
                no_verify: false,
                operation_id: "op-p0-06-commit-fail".to_string(),
                expected_state_version: s3.state_version,
                expected_index_version: s3.index_version,
            },
            Some(fail_sink),
            None,
        )
        .await
        .expect_err("failing sharedkey hook must return HookFailed");

        assert_eq!(fail_err.code, AppErrorCode::HookFailed);
        let fail_stream_joined = fail_lines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join("\n");
        let fail_err_stderr = fail_err
            .details
            .as_ref()
            .and_then(|d| d.get("stderr"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        for surface in [
            fail_stream_joined.as_str(),
            fail_err.message.as_str(),
            fail_err_stderr,
        ] {
            for secret in leaked_fragments {
                assert!(
                    !surface.contains(secret),
                    "SharedKey secret fragment {secret:?} leaked in failure surface: {surface:?}"
                );
            }
            let r2 = sanitize_hook_diagnostic(surface);
            let r3 = sanitize_hook_diagnostic(&r2);
            assert_eq!(
                r2, surface,
                "2nd pass must be idempotent on failure surface"
            );
            assert_eq!(
                r3, surface,
                "3rd pass must be idempotent on failure surface"
            );
        }
        assert!(fail_stream_joined.contains("X-Auth-Token: [REDACTED]"));
        assert!(fail_stream_joined.contains("Authorization: [REDACTED]"));
        assert!(fail_stream_joined.contains("X-Custom-Key: [REDACTED]"));
        assert!(fail_err_stderr.contains("X-Auth-Token: [REDACTED]"));
        assert!(fail_err_stderr.contains("Authorization: [REDACTED]"));
        assert!(fail_err_stderr.contains("X-Custom-Key: [REDACTED]"));
    });
}

#[test]
fn run_command_with_stdin_file_terminates_early_exit_orphan_and_protects_post_reap_pgid_member() {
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

    let rt = build_test_rt();
    rt.block_on(async {
            let tmp_dir = ExclusiveTempDir::new_or_panic("turret-cli-writer-prereap-p002");
            let env_state = EnvFixState::new();
            let stdin_path = tmp_dir.path().join("stdin.txt");
            fs::write(&stdin_path, b"stdin-payload\n").expect("write stdin payload");

            // 1. 正例：run_command_with_stdin_file 根进程派生孤儿（持管）并提前退出 ->
            //    wait_tokio_child 精确锁定回收前上界 -> 取消/排流终止时可靠清理孤儿（不再漏杀或返回 ExitUnconfirmed）
            let owned_root_file = tmp_dir.path().join("owned_root.pid");
            let owned_orphan_file = tmp_dir.path().join("owned_orphan.pid");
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
            let owned_env = env_state.clone();
            let owned_task = tokio::spawn(async move {
                run_command_with_stdin_file(
                    &owned_env,
                    owned_cmd,
                    owned_stdin,
                    Some(&owned_cancel_task),
                    Some(Duration::from_secs(10)),
                )
                .await
            });

            let owned_root_pid = wait_pid_file_async(&owned_root_file, "writer owned root").await;
            let owned_orphan_pid =
                wait_pid_file_async(&owned_orphan_file, "writer owned orphan").await;
            wait_process_exited_async(owned_root_pid, "writer owned root").await;
            assert!(
                platform::is_process_alive(owned_orphan_pid),
                "early-exit orphan pid {owned_orphan_pid} should still hold pipes before cancel"
            );

            owned_cancel.cancel();
            let owned_res = owned_task.await.expect("join owned cli_writer task");
            if platform::is_process_alive(owned_orphan_pid) {
                cleanup_pgid_and_wait_async(owned_root_pid, owned_orphan_pid).await;
                panic!(
                    "early-exit orphan pid {owned_orphan_pid} leaked after run_command_with_stdin_file cancellation: {owned_res:?}"
                );
            }
            let owned_out = owned_res
                .expect("early-exit orphan must be cleaned cleanly without ExitUnconfirmed");
            assert!(
                owned_out.cancelled || owned_out.timed_out,
                "expected cancelled or timed_out output after early-exit orphan cleanup"
            );

            // 2. 反例：根进程提前退出并经 wait_tokio_child 锁定回收前上界 T_reap 后，
            //    新成员严格晚于 T_reap 以同 PGID 无令牌启动 -> 取消进入终止流程时绝不可误杀新成员
            let post_root_file = tmp_dir.path().join("post_root.pid");
            let post_trigger_file = tmp_dir.path().join("post_late.trigger");
            let post_late_file = tmp_dir.path().join("post_late.pid");
            let post_relay_file = tmp_dir.path().join("post_relay.pid");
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
            let post_env = env_state.clone();
            let post_task = tokio::spawn(async move {
                run_command_with_stdin_file(
                    &post_env,
                    post_cmd,
                    post_stdin,
                    Some(&post_cancel_task),
                    Some(Duration::from_secs(10)),
                )
                .await
            });

            let post_root_pid = wait_pid_file_async(&post_root_file, "writer post root").await;
            let post_relay_pid = wait_pid_file_async(&post_relay_file, "writer post relay").await;
            wait_process_exited_async(post_root_pid, "writer post root").await;

            // 严格跨越回收时刻 T_reap 后再派生同 PGID 新成员
            tokio::time::sleep(Duration::from_millis(60)).await;
            fs::write(&post_trigger_file, b"go\n").expect("trigger late member");
            let late_pid = wait_pid_file_async(&post_late_file, "writer post late member").await;
            wait_process_exited_async(post_relay_pid, "writer post relay").await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                platform::is_process_alive(late_pid),
                "post-reap late member pid {late_pid} should be alive before cancellation"
            );

            post_cancel.cancel();
            let post_res = post_task.await.expect("join post-reap cli_writer task");
            let still_alive = platform::is_process_alive(late_pid);
            cleanup_pgid_and_wait_async(post_root_pid, late_pid).await;
            assert!(
                still_alive,
                "post-reap same-PGID member pid {late_pid} must NOT be killed by run_command_with_stdin_file"
            );
            let err = post_res.expect_err(
                "run_command_with_stdin_file must fail with ExitUnconfirmed when post-reap PGID member remains alive",
            );
            assert!(
                err.message.contains("Failed to terminate process tree"),
                "unexpected error message: {}",
                err.message
            );
        });
}

// ========================================================================
// M1.1（11A.3）b01 / b04 / b08 单元测试：init_repo、clone_repo、cancel_clone 与 Amend 加固
// ========================================================================

/// 构造多线程 Tokio 测试运行时（用于并发克隆与取消/交付竞争测试，零 tokio 宏依赖）
fn build_multi_thread_test_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

/// 跨平台零 `#[cfg]` 链接创建结果（I-R2-P1-10：显式区分文件符号链接与目录重解析点，禁止回退到无关随机空目录）
#[derive(Debug, Clone)]
enum CreatedTestLink {
    FileSymlink(PathBuf),
    DirectoryReparse(PathBuf),
}

/// 创建指向指定真实目录的符号链接或 Windows 目录重解析点（`mklink /J`，强制 `CREATE_NO_WINDOW`）
fn create_test_directory_reparse_or_symlink(
    target_dir: &Path,
    link_path: &Path,
) -> CreatedTestLink {
    assert!(
        target_dir.is_dir(),
        "directory reparse target '{}' must be an existing directory",
        target_dir.display()
    );
    platform::create_dir_reparse_or_symlink_for_test(target_dir, link_path).unwrap_or_else(|err| {
        panic!(
            "create_dir_reparse_or_symlink_for_test failed for '{}' -> '{}': {err}",
            link_path.display(),
            target_dir.display()
        )
    });
    CreatedTestLink::DirectoryReparse(target_dir.to_path_buf())
}

/// RES-R1-P1-05（裁定二）：强制创建指向指定真实文件的符号链接；创建失败立即测试失败，绝不返回 `None` 静默跳过或退化为目录联接
fn create_test_file_symlink(target_file: &Path, link_path: &Path) -> CreatedTestLink {
    platform::create_file_symlink_for_test(target_file, link_path).unwrap_or_else(|err| {
        panic!(
            "create_file_symlink_for_test failed for '{}' -> '{}': {err}",
            link_path.display(),
            target_file.display()
        )
    });
    CreatedTestLink::FileSymlink(target_file.to_path_buf())
}

/// 移除测试创建的符号链接或 Windows 目录联接
fn remove_test_link_entry(path: &Path) {
    if fs::remove_file(path).is_err() {
        fs::remove_dir(path).expect("remove test link/junction entry");
    }
}

/// 隔离本地 bare 远端夹具（含多提交与双分支，全程隔离 HOME/XDG 与 Git 全局/系统配置）
struct TempBareRemote {
    _guard: ExclusiveTempDir,
    bare_dir: PathBuf,
    env_state: EnvFixState,
    iso_envs: Vec<(OsString, OsString)>,
    main_head_oid: String,
    release_head_oid: String,
}

impl TempBareRemote {
    fn new(prefix: &str) -> Self {
        let guard = ExclusiveTempDir::new_or_panic(prefix);
        let bare_dir = guard.path().join("origin.git");
        let seed_dir = guard.path().join("seed");
        let home_dir = guard.path().join("iso-home");
        let xdg_dir = guard.path().join("iso-xdg");
        let empty_cfg = guard.path().join("empty.gitconfig");
        fs::create_dir_all(&bare_dir).expect("create bare dir");
        fs::create_dir_all(&seed_dir).expect("create seed dir");
        fs::create_dir_all(&home_dir).expect("create bare iso-home dir");
        fs::create_dir_all(&xdg_dir).expect("create bare iso-xdg dir");
        fs::write(&empty_cfg, b"").expect("write isolated gitconfig");

        let env_state = EnvFixState::new();
        let iso_envs = vec![
            (OsString::from("HOME"), path_for_git_env(&home_dir)),
            (OsString::from("USERPROFILE"), path_for_git_env(&home_dir)),
            (
                OsString::from("XDG_CONFIG_HOME"),
                path_for_git_env(&xdg_dir),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                path_for_git_env(&empty_cfg),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                path_for_git_env(&empty_cfg),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ];

        let run_git = |cwd: &Path, args: &[&str]| -> String {
            let mut cmd = build_isolated_test_git_cmd(&env_state, cwd, args, &iso_envs);
            let out = cmd
                .env("GIT_AUTHOR_NAME", "Turret Bare Seed")
                .env("GIT_AUTHOR_EMAIL", "seed@turret.local")
                .env("GIT_AUTHOR_DATE", "1700000000 +0000")
                .env("GIT_COMMITTER_NAME", "Turret Bare Seed")
                .env("GIT_COMMITTER_EMAIL", "seed@turret.local")
                .env("GIT_COMMITTER_DATE", "1700000000 +0000")
                .output()
                .expect("run seed git");
            assert!(
                out.status.success(),
                "git {args:?} failed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        run_git(&bare_dir, &["init", "--bare", "--template=", "-b", "main"]);
        run_git(&seed_dir, &["init", "--template=", "-b", "main"]);
        run_git(
            &seed_dir,
            &["config", "--local", "user.name", "Turret Bare Seed"],
        );
        run_git(
            &seed_dir,
            &["config", "--local", "user.email", "seed@turret.local"],
        );
        run_git(&seed_dir, &["config", "--local", "commit.gpgsign", "false"]);

        fs::write(seed_dir.join("README.md"), b"# Turret Clone Fixture\n").expect("write README");
        fs::create_dir_all(seed_dir.join("src")).expect("create src");
        fs::write(
            seed_dir.join("src/lib.rs"),
            b"pub fn version() -> u32 { 1 }\n",
        )
        .expect("write lib.rs");
        run_git(&seed_dir, &["add", "."]);
        run_git(&seed_dir, &["commit", "-m", "chore: initial bare seed"]);

        fs::write(seed_dir.join("notes.txt"), b"second commit payload\n").expect("write notes");
        run_git(&seed_dir, &["add", "notes.txt"]);
        run_git(&seed_dir, &["commit", "-m", "feat: add notes on main"]);
        let main_head_oid = run_git(&seed_dir, &["rev-parse", "HEAD"]);

        let bare_str = path_for_git_env(&bare_dir).to_string_lossy().into_owned();
        run_git(&seed_dir, &["remote", "add", "origin", &bare_str]);
        run_git(&seed_dir, &["push", "-u", "origin", "main"]);

        run_git(&seed_dir, &["checkout", "-b", "release/v1"]);
        fs::write(seed_dir.join("RELEASE.md"), b"release v1\n").expect("write RELEASE.md");
        run_git(&seed_dir, &["add", "RELEASE.md"]);
        run_git(&seed_dir, &["commit", "-m", "chore: cut release v1"]);
        let release_head_oid = run_git(&seed_dir, &["rev-parse", "HEAD"]);
        run_git(&seed_dir, &["push", "-u", "origin", "release/v1"]);

        Self {
            _guard: guard,
            bare_dir,
            env_state,
            iso_envs,
            main_head_oid,
            release_head_oid,
        }
    }

    fn file_url(&self) -> String {
        let canonical = fs::canonicalize(&self.bare_dir).expect("canonicalize bare dir");
        let norm = normalize_canonical_path_string(&canonical);
        if norm.starts_with('/') {
            format!("file://{norm}")
        } else {
            format!("file:///{norm}")
        }
    }

    /// 创建预注入本夹具全量隔离 Git 环境变量的持久化 `RepoManager`（I-R2-P1-06）
    fn new_isolated_manager(&self, data_dir: impl Into<PathBuf>) -> RepoManager {
        let manager = RepoManager::new_with_data_dir(self.env_state.clone(), data_dir);
        manager.set_git_env_overrides(self.iso_envs.clone());
        manager
    }

    /// 创建预注入本夹具全量隔离 Git 环境变量的内存 `RepoManager`（I-R2-P1-06）
    fn new_isolated_mem_manager(&self) -> RepoManager {
        let manager = RepoManager::new(self.env_state.clone());
        manager.set_git_env_overrides(self.iso_envs.clone());
        manager
    }

    fn has_leftover_staging_dirs(parent: &Path) -> bool {
        fs::read_dir(parent).is_ok_and(|entries| {
            entries.filter_map(Result::ok).any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".turret-clone-tmp-")
            })
        })
    }
}

/// 通用克隆帧流契约断言：每帧通过 `validate_clone_stream_frame`、`seq` 严格递增、终态帧恰 1 个且位于末尾
fn assert_clone_stream_invariants(
    frames: &[CloneStreamFrame],
    expected_op_id: &str,
) -> CloneTerminalKind {
    assert!(
        !frames.is_empty(),
        "clone stream must emit at least one frame"
    );
    let mut prev_seq = 0u64;
    let mut terminal_positions = Vec::new();
    let mut terminal_kind = None;

    for (idx, frame) in frames.iter().enumerate() {
        validate_clone_stream_frame(frame)
            .unwrap_or_else(|err| panic!("invalid CloneStreamFrame #{idx} {frame:?}: {err}"));
        let (op_id, seq) = match frame {
            CloneStreamFrame::Progress {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq),
            CloneStreamFrame::Completed {
                operation_id, seq, ..
            } => {
                terminal_positions.push(idx);
                terminal_kind = Some(CloneTerminalKind::Completed);
                (operation_id.as_str(), *seq)
            }
            CloneStreamFrame::Failed {
                operation_id, seq, ..
            } => {
                terminal_positions.push(idx);
                terminal_kind = Some(CloneTerminalKind::Failed);
                (operation_id.as_str(), *seq)
            }
            CloneStreamFrame::Cancelled {
                operation_id, seq, ..
            } => {
                terminal_positions.push(idx);
                terminal_kind = Some(CloneTerminalKind::Cancelled);
                (operation_id.as_str(), *seq)
            }
        };
        assert_eq!(op_id, expected_op_id, "frame operation_id mismatch");
        assert!(
            seq > prev_seq,
            "CloneStreamFrame seq must strictly increase (prev={prev_seq}, cur={seq})"
        );
        prev_seq = seq;
    }

    assert_eq!(
        terminal_positions,
        vec![frames.len() - 1],
        "CloneStreamFrame stream must contain strictly one terminal frame at the tail: {frames:?}"
    );
    terminal_kind.expect("terminal kind captured")
}

#[test]
fn init_repo_validates_paths_branches_registers_repo_and_protects_existing_dirs() {
    let rt = build_test_rt();
    rt.block_on(async {
        let tmp = ExclusiveTempDir::new_or_panic("turret-writer-11a3-init");
        let env_state = EnvFixState::new();
        let manager = RepoManager::new(env_state);

        // 1. 不存在目标路径 + 指定 default_branch = "main" -> 初始化并自动登记
        let main_target = tmp.path().join("new-main-repo");
        let main_resp = init_repo(
            &manager,
            InitRepoRequest {
                target_path: main_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-init-unit-main".to_string(),
            },
        )
        .await
        .expect("init_repo on fresh path with default_branch=main must succeed");
        assert_eq!(main_resp.default_branch, "main");
        assert_eq!(main_resp.snapshot.repo_id, main_resp.repo_id);
        assert_eq!(main_resp.snapshot.head_kind, HeadKind::Unborn);
        assert_eq!(main_resp.snapshot.head_branch.as_deref(), Some("main"));
        assert!(main_target.join(".git").is_dir());
        assert!(manager.get_handle(&main_resp.repo_id).is_ok());

        // 2. 已存在空目录 + 指定 default_branch = "trunk"
        let empty_dir = tmp.path().join("existing-empty-dir");
        fs::create_dir_all(&empty_dir).expect("create empty dir");
        let trunk_resp = init_repo(
            &manager,
            InitRepoRequest {
                target_path: empty_dir.to_string_lossy().into_owned(),
                default_branch: Some("trunk".to_string()),
                operation_id: "op-init-unit-trunk".to_string(),
            },
        )
        .await
        .expect("init_repo on existing empty dir must succeed");
        assert_eq!(trunk_resp.default_branch, "trunk");
        assert_eq!(trunk_resp.snapshot.head_branch.as_deref(), Some("trunk"));
        assert!(manager.get_handle(&trunk_resp.repo_id).is_ok());

        // 3. 嵌套未创建父目录 + default_branch = None
        let nested_target = tmp.path().join("nested").join("auto-branch-repo");
        let auto_resp = init_repo(
            &manager,
            InitRepoRequest {
                target_path: nested_target.to_string_lossy().into_owned(),
                default_branch: None,
                operation_id: "op-init-unit-auto".to_string(),
            },
        )
        .await
        .expect("init_repo with nested parent and default_branch=None must succeed");
        assert!(!auto_resp.default_branch.trim().is_empty());
        assert!(nested_target.join(".git").is_dir());

        // 4. 保护既有非空目录、已有 .git 仓库与非法参数/分支名
        let non_empty = tmp.path().join("non-empty-dir");
        fs::create_dir_all(&non_empty).expect("create non-empty dir");
        let sentinel = non_empty.join("sentinel.txt");
        fs::write(&sentinel, b"must remain intact\n").expect("write sentinel");

        let non_empty_err = init_repo(
            &manager,
            InitRepoRequest {
                target_path: non_empty.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-init-unit-nonempty".to_string(),
            },
        )
        .await
        .expect_err("init_repo on non-empty dir must fail");
        assert_eq!(non_empty_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            fs::read(&sentinel).expect("sentinel must survive"),
            b"must remain intact\n"
        );
        assert!(!non_empty.join(".git").exists());

        // 已有 .git 仓库必须拒绝
        let existing_git_err = init_repo(
            &manager,
            InitRepoRequest {
                target_path: main_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-init-unit-existing-git".to_string(),
            },
        )
        .await
        .expect_err("init_repo on existing git repo must fail");
        assert_eq!(existing_git_err.code, AppErrorCode::InvalidInput);

        // 符号链接目标必须拒绝且绝不污染链接目标目录
        let symlink_real = tmp.path().join("symlink-real-empty");
        let symlink_alias = tmp.path().join("symlink-alias");
        fs::create_dir_all(&symlink_real).expect("create symlink real target");
        let _ = create_test_directory_reparse_or_symlink(&symlink_real, &symlink_alias);
        {
            let sym_err = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: symlink_alias.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-init-unit-symlink".to_string(),
                },
            )
            .await
            .expect_err("init_repo on symlink target must fail");
            assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
            assert!(!symlink_real.join(".git").exists());
        }

        // 非法路径与非法分支名一律返回 InvalidInput
        for bad_req in [
            InitRepoRequest {
                target_path: "   ".to_string(),
                default_branch: None,
                operation_id: "op-bad-1".to_string(),
            },
            InitRepoRequest {
                target_path: format!("{}/../escape", tmp.path().display()),
                default_branch: None,
                operation_id: "op-bad-2".to_string(),
            },
            InitRepoRequest {
                target_path: tmp.path().join(".git").to_string_lossy().into_owned(),
                default_branch: None,
                operation_id: "op-bad-3".to_string(),
            },
            InitRepoRequest {
                target_path: tmp.path().join("bad-op-id").to_string_lossy().into_owned(),
                default_branch: None,
                operation_id: "   ".to_string(),
            },
            InitRepoRequest {
                target_path: tmp.path().join("bad-br-1").to_string_lossy().into_owned(),
                default_branch: Some("--evil".to_string()),
                operation_id: "op-bad-4".to_string(),
            },
            InitRepoRequest {
                target_path: tmp.path().join("bad-br-2").to_string_lossy().into_owned(),
                default_branch: Some("a..b".to_string()),
                operation_id: "op-bad-5".to_string(),
            },
            InitRepoRequest {
                target_path: tmp.path().join("bad-br-3").to_string_lossy().into_owned(),
                default_branch: Some("HEAD".to_string()),
                operation_id: "op-bad-6".to_string(),
            },
        ] {
            let err = init_repo(&manager, bad_req)
                .await
                .expect_err("invalid init_repo request must fail");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
    });
}

#[test]
fn clone_progress_stream_parser_and_emitter_handle_fragmented_cr_unknown_total_and_terminal_mutex()
{
    let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
    let frames_cb = Arc::clone(&frames);
    let emitter = CloneFrameEmitter::new("op-parser-stream".to_string(), move |frame| {
        lock_std_mutex(&frames_cb).push(frame);
    });

    let raw_stderr = concat!(
        "Cloning into '/tmp/中文仓库'...\n",
        "remote: Enumerating objects: 18, done.\n",
        "remote: Counting objects:  50% (9/18)\x1b[K\r",
        "remote: Counting objects: 100% (18/18), done.\n",
        "remote: Compressing objects:  75% (6/8)\r",
        "Receiving objects: 12, 128.00 KiB | 64.00 KiB/s\r",
        "Receiving objects: -1% (1/100)\r",
        "Receiving objects: 100% (0/0)\r",
        "Receiving objects: 50% (101/100)\r",
        "Receiving objects: 50%\r",
        "Receiving objects:  64% (64/100), 1.25 MiB | 2.50 MiB/s\r",
        "Resolving deltas: 100% (10/10), done.\n",
        "Checking out files:  40% (4/10)\r",
        "Updating files: 100% (10/10), done.\n",
        "Checking connectivity: 18, done."
    );

    let mut acc = CloneProgressStreamAccumulator::new();
    // 按 2 字节步长硬切片，刻意切断中文多字节 UTF-8、ANSI CSI 与 `\r` 边界
    for chunk in raw_stderr.as_bytes().chunks(2) {
        for parsed in acc.push_bytes(chunk) {
            emitter.emit_progress(
                parsed.phase,
                parsed.percent,
                parsed.received,
                parsed.total,
                parsed.message,
            );
        }
    }
    for parsed in acc.finish() {
        emitter.emit_progress(
            parsed.phase,
            parsed.percent,
            parsed.received,
            parsed.total,
            parsed.message,
        );
    }

    // 终态严格互斥：Completed 后再发 Failed / Cancelled / Progress 必须全部被静默屏蔽
    emitter.emit_completed(
        "repo-parser-1".to_string(),
        "/tmp/中文仓库".to_string(),
        "/tmp/中文仓库/.git".to_string(),
        1,
    );
    emitter.emit_failed(
        AppError::io_error("late failure must be ignored"),
        CloneCleanupStatus::Cleaned,
        None,
    );
    emitter.emit_cancelled(CloneCleanupStatus::Cleaned, None);
    emitter.emit_progress(
        ClonePhase::Receiving,
        Some(99),
        Some(99),
        Some(100),
        Some("late progress must be ignored".to_string()),
    );

    let captured = lock_std_mutex(&frames).clone();
    let terminal = assert_clone_stream_invariants(&captured, "op-parser-stream");
    assert_eq!(terminal, CloneTerminalKind::Completed);

    let progress_frames: Vec<_> = captured
        .iter()
        .filter_map(|f| match f {
            CloneStreamFrame::Progress {
                phase,
                percent,
                received,
                total,
                message,
                ..
            } => Some((*phase, *percent, *received, *total, message.as_deref())),
            _ => None,
        })
        .collect();

    // 合法 11 条进度全部保留、4 条畸形行与终态后迟到帧全部丢弃
    assert_eq!(progress_frames.len(), 11);
    assert_eq!(progress_frames[0].0, ClonePhase::Preparing);
    assert!(progress_frames[0].4.unwrap_or("").contains("中文仓库"));
    assert_eq!(progress_frames[1].0, ClonePhase::Enumerating);
    assert_eq!(progress_frames[1].1, None);
    assert_eq!(progress_frames[1].2, Some(18));
    assert_eq!(progress_frames[2].0, ClonePhase::Counting);
    assert_eq!(progress_frames[2].1, Some(50));
    assert_eq!(progress_frames[3].0, ClonePhase::Counting);
    assert_eq!(progress_frames[3].1, Some(100));
    assert_eq!(progress_frames[4].0, ClonePhase::Compressing);
    assert_eq!(progress_frames[4].1, Some(75));
    // 未知总量绝不伪造百分比
    assert_eq!(progress_frames[5].0, ClonePhase::Receiving);
    assert_eq!(progress_frames[5].1, None);
    assert_eq!(progress_frames[5].2, Some(12));
    assert_eq!(progress_frames[5].3, None);
    assert_eq!(progress_frames[6].0, ClonePhase::Receiving);
    assert_eq!(progress_frames[6].1, Some(64));
    assert_eq!(progress_frames[7].0, ClonePhase::Resolving);
    assert_eq!(progress_frames[7].1, Some(100));
    assert_eq!(progress_frames[8].0, ClonePhase::CheckingOut);
    assert_eq!(progress_frames[8].1, Some(40));
    assert_eq!(progress_frames[9].0, ClonePhase::CheckingOut);
    assert_eq!(progress_frames[9].1, Some(100));
    assert_eq!(progress_frames[10].0, ClonePhase::Verifying);
    assert_eq!(progress_frames[10].1, None);
}

#[test]
fn clone_repo_succeeds_from_local_bare_remote_and_enforces_locale_and_auth_env() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-11a3-bare-ok");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-clone-dest");
        let manager = remote.new_isolated_mem_manager();

        // 1. 校验 build_clone_git_command 强制 LC_ALL=C / LANG=C 及前后台认证策略环境变量
        let runner = ProcessRunner::new(remote.env_state.clone());
        let staging_probe = dest_root.path().join("probe-staging");
        let work_probe = staging_probe.join("repo");
        let non_interactive_cmd = build_clone_git_command(
            &runner,
            &CloneGitCommandParams {
                remote_url: &remote.file_url(),
                branch: Some("main"),
                auth_mode: SyncAuthMode::NonInteractive,
                staging_dir: &staging_probe,
                clone_work_dir: &work_probe,
                extra_clone_args: &[],
                extra_envs: &[],
            },
        )
        .expect("build non-interactive clone cmd");
        assert!(non_interactive_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("LC_ALL") && v == Some(OsStr::new("C"))));
        assert!(non_interactive_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("LANG") && v == Some(OsStr::new("C"))));
        assert!(non_interactive_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("GIT_TERMINAL_PROMPT") && v == Some(OsStr::new("0"))));
        let cmd_args: Vec<String> = non_interactive_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(cmd_args.iter().any(|a| a == "clone"));
        assert!(cmd_args.iter().any(|a| a == "--progress"));
        assert!(cmd_args.iter().any(|a| a == "--branch"));

        let interactive_cmd = build_clone_git_command(
            &runner,
            &CloneGitCommandParams {
                remote_url: &remote.file_url(),
                branch: None,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                staging_dir: &staging_probe,
                clone_work_dir: &work_probe,
                extra_clone_args: &[],
                extra_envs: &[],
            },
        )
        .expect("build interactive clone cmd");
        assert!(interactive_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("LC_ALL") && v == Some(OsStr::new("C"))));
        assert!(interactive_cmd
            .get_envs()
            .all(|(k, v)| k != OsStr::new("GIT_TERMINAL_PROMPT") || v != Some(OsStr::new("0"))));

        // 2. 真实克隆 main 分支：验证帧流、无归属标记污染工作区、无暂存目录残留、已登记 RepoManager
        let main_target = dest_root.path().join("cloned-main");
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let resp = clone_repo(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: main_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-clone-main".to_string(),
            },
            move |frame| {
                lock_std_mutex(&frames_cb).push(frame);
            },
        )
        .await
        .expect("clone_repo main must succeed");

        assert_eq!(resp.operation_id, "op-unit-clone-main");
        assert_eq!(resp.terminal_kind, CloneTerminalKind::Completed);
        assert_eq!(resp.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(resp.retained_temp_path.is_none());
        let repo_id = resp.repo_id.clone().expect("completed clone repo_id");
        let handle = manager
            .get_handle(&repo_id)
            .expect("cloned repo must be registered in RepoManager");
        assert_eq!(
            handle.latest_snapshot().head_oid.as_deref(),
            Some(remote.main_head_oid.as_str())
        );
        assert_eq!(
            fs::read(main_target.join("notes.txt")).expect("read notes.txt"),
            b"second commit payload\n"
        );
        assert!(!main_target.join(CLONE_OWNER_MARKER_FILE).exists());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));

        let captured = lock_std_mutex(&frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured, "op-unit-clone-main"),
            CloneTerminalKind::Completed
        );
        for expected_phase in [
            ClonePhase::Preparing,
            ClonePhase::Verifying,
            ClonePhase::Delivering,
        ] {
            assert!(
                captured.iter().any(|f| matches!(
                    f,
                    CloneStreamFrame::Progress { phase, .. } if *phase == expected_phase
                )),
                "expected phase {expected_phase:?} in clone stream: {captured:?}"
            );
        }

        // 3. 真实克隆非默认分支 release/v1
        let release_target = dest_root.path().join("cloned-release");
        let rel_resp = clone_repo(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: release_target.to_string_lossy().into_owned(),
                branch: Some("release/v1".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-clone-release".to_string(),
            },
            |_frame| {},
        )
        .await
        .expect("clone_repo release/v1 must succeed");
        assert_eq!(rel_resp.terminal_kind, CloneTerminalKind::Completed);
        let rel_id = rel_resp.repo_id.expect("release repo_id");
        assert_eq!(
            manager
                .get_handle(&rel_id)
                .expect("release handle")
                .latest_snapshot()
                .head_oid
                .as_deref(),
            Some(remote.release_head_oid.as_str())
        );
        assert_eq!(
            fs::read(release_target.join("RELEASE.md")).expect("read RELEASE.md"),
            b"release v1\n"
        );
    });
}

#[test]
fn clone_repo_protects_existing_targets_enforces_path_mutex_and_never_registers_on_failure() {
    let rt = build_test_rt();
    rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-11a3-guard");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-guard-dest");
            let manager = remote.new_isolated_mem_manager();

            // 1. 已有非空目录保护：拒收且哨兵文件完好、不登记仓库
            let existing_dir = dest_root.path().join("existing-target");
            fs::create_dir_all(&existing_dir).expect("create existing dir");
            let sentinel = existing_dir.join("keep.txt");
            fs::write(&sentinel, b"DO NOT TOUCH\n").expect("write sentinel");

            let existing_err = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: existing_dir.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-existing".to_string(),
                },
                |_frame| {},
            )
            .await
            .expect_err("clone_repo into existing directory must fail");
            assert_eq!(existing_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                fs::read(&sentinel).expect("sentinel preserved"),
                b"DO NOT TOUCH\n"
            );
            assert!(manager.list_open_repo_ids().is_empty());

            // 2. 符号链接目标保护
            let symlink_real = dest_root.path().join("symlink-real-dir");
            let symlink_target = dest_root.path().join("symlink-clone-target");
            fs::create_dir_all(&symlink_real).expect("create symlink real dir");
            fs::write(symlink_real.join("safe.txt"), b"safe\n").expect("write safe.txt");
            let _ = create_test_directory_reparse_or_symlink(&symlink_real, &symlink_target);
            {
                let sym_err = clone_repo(
                    &manager,
                    CloneRepoRequest {
                        remote_url: remote.file_url(),
                        target_path: symlink_target.to_string_lossy().into_owned(),
                        branch: Some("main".to_string()),
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-unit-clone-symlink".to_string(),
                    },
                    |_frame| {},
                )
                .await
                .expect_err("clone_repo onto symlink target must fail");
                assert_eq!(sym_err.code, AppErrorCode::InvalidInput);
                assert_eq!(
                    fs::read(symlink_real.join("safe.txt")).expect("symlink target safe"),
                    b"safe\n"
                );
            }

            // 3. 目标路径并发互斥：已有活跃操作锁定同一规范父目录 + 叶子名时立即返回 RepoConflict
            let locked_target = dest_root.path().join("mutex-target");
            let resolved_lock = resolve_and_validate_repo_target_path(
                &locked_target.to_string_lossy(),
                false,
            )
            .expect("resolve mutex target");
            let _holder = TargetPathMutexGuard::try_acquire(
                resolved_lock.mutex_key.clone(),
                "op-existing-holder",
                &resolved_lock.target_path,
            )
            .expect("acquire holder lock");

            let conflict_err = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: locked_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-conflict".to_string(),
                },
                |_frame| {},
            )
            .await
            .expect_err("concurrent clone to same target path must return RepoConflict");
            assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
            assert!(manager.list_open_repo_ids().is_empty());
            drop(_holder);

            // 4. 克隆执行失败（请求不存在的远端分支）：干净清理暂存目录、唯一 Failed 终态帧且绝不登记仓库
            let fail_target = dest_root.path().join("fail-missing-branch");
            let fail_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
            let fail_frames_cb = Arc::clone(&fail_frames);
            let fail_resp = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: fail_target.to_string_lossy().into_owned(),
                    branch: Some("nonexistent/branch-404".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-unit-clone-fail-branch".to_string(),
                },
                move |frame| {
                    lock_std_mutex(&fail_frames_cb).push(frame);
                },
            )
            .await
            .expect("runtime clone failure returns structured Failed CloneRepoResponse");

            assert_eq!(fail_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(fail_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(fail_resp.retained_temp_path.is_none());
            assert!(fail_resp.repo_id.is_none());
            assert!(fail_resp.worktree_path.is_none());
            assert!(!fail_target.exists());
            assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
            assert!(manager.list_open_repo_ids().is_empty());

            let captured_fail = lock_std_mutex(&fail_frames).clone();
            assert_eq!(
                assert_clone_stream_invariants(&captured_fail, "op-unit-clone-fail-branch"),
                CloneTerminalKind::Failed
            );

            // 5. 校验 classify_clone_error 将认证失败归类为 AuthFailed 并脱敏敏感凭据
            let auth_out = CommandOutput {
                status_code: Some(128),
                success: false,
                stdout: Vec::new(),
                stderr: b"fatal: Authentication failed for 'https://alice:ghp_superSecret123456@example.com/org/repo.git/'\n".to_vec(),
                cancelled: false,
                timed_out: false,
                stream_drain_timed_out: false,
            };
            let auth_err = classify_clone_error(&auth_out, "op-auth-check", None);
            assert_eq!(auth_err.code, AppErrorCode::AuthFailed);
            assert!(!auth_err.message.contains("ghp_superSecret123456"));
        });
}

#[test]
fn cancel_clone_terminates_whole_process_tree_before_cleanup_and_is_idempotent() {
    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        // 1. 空白 operation_id 拒收；未知 operation_id 幂等返回 accepted=false, already_terminal=true
        let blank_err = cancel_clone(CloneCancelRequest {
            operation_id: "   ".to_string(),
        })
        .await
        .expect_err("blank cancel operation_id must fail");
        assert_eq!(blank_err.code, AppErrorCode::InvalidInput);

        let unknown = cancel_clone(CloneCancelRequest {
            operation_id: "op-cancel-unknown-unit".to_string(),
        })
        .await
        .expect("unknown cancel operation_id must succeed idempotently");
        assert!(!unknown.accepted);
        assert!(unknown.already_terminal);
        assert_eq!(unknown.cleanup_status, CloneCleanupStatus::NotNeeded);

        if !matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            return;
        }

        // 2. 真实慢速 --upload-pack 派生孙进程持管，收到进度帧后执行 cancel_clone，验证整树彻底退出后再清理
        let remote = TempBareRemote::new("turret-writer-11a3-cancel-tree");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-cancel-dest");
        let script_path = dest_root.path().join("slow-upload-pack.sh");
        let wrapper_pid_file = dest_root.path().join("wrapper.pid");
        let child_pid_file = dest_root.path().join("grandchild.pid");

        let script = concat!(
            "#!/bin/sh\n",
            "printf '%s\\n' \"$$\" > \"$TURRET_TEST_WRAPPER_PID.tmp\"\n",
            "mv \"$TURRET_TEST_WRAPPER_PID.tmp\" \"$TURRET_TEST_WRAPPER_PID\"\n",
            "sleep 20 &\n",
            "cpid=$!\n",
            "printf '%s\\n' \"$cpid\" > \"$TURRET_TEST_GRANDCHILD_PID.tmp\"\n",
            "mv \"$TURRET_TEST_GRANDCHILD_PID.tmp\" \"$TURRET_TEST_GRANDCHILD_PID\"\n",
            "printf 'remote: Counting objects:  25%% (5/20)\\r' >&2\n",
            "sleep 20\n",
            "exit 0\n"
        );
        fs::write(&script_path, script).expect("write slow upload-pack script");
        platform::set_executable_permissions(&script_path).expect("chmod slow upload-pack");

        let target_dir = dest_root.path().join("cancelled-tree-repo");
        let manager = Arc::new(remote.new_isolated_mem_manager());
        let manager_task = Arc::clone(&manager);
        let op_id = "op-unit-clone-cancel-tree".to_string();

        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let saw_counting = Arc::new(AtomicBool::new(false));
        let saw_counting_cb = Arc::clone(&saw_counting);

        let req = CloneRepoRequest {
            remote_url: remote.file_url(),
            target_path: target_dir.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: op_id.clone(),
        };
        let opts = CloneInternalOptions {
            env_state: Some(remote.env_state.clone()),
            extra_clone_args: vec![OsString::from(format!(
                "--upload-pack={}",
                script_path.display()
            ))],
            extra_envs: vec![
                (
                    OsString::from("TURRET_TEST_WRAPPER_PID"),
                    wrapper_pid_file.as_os_str().to_os_string(),
                ),
                (
                    OsString::from("TURRET_TEST_GRANDCHILD_PID"),
                    child_pid_file.as_os_str().to_os_string(),
                ),
            ],
            ..CloneInternalOptions::default()
        };

        let clone_task = tokio::spawn(async move {
            clone_repo_internal(
                &manager_task,
                req,
                move |frame| {
                    if matches!(
                        frame,
                        CloneStreamFrame::Progress {
                            phase: ClonePhase::Counting,
                            ..
                        }
                    ) {
                        saw_counting_cb.store(true, Ordering::Release);
                    }
                    lock_std_mutex(&frames_cb).push(frame);
                },
                opts,
            )
            .await
        });

        // 等待真实进度帧到达且包装脚本与孙进程 PID 均就绪
        let mut wrapper_pid = None;
        let mut grandchild_pid = None;
        for _ in 0..400 {
            if wrapper_pid.is_none() {
                wrapper_pid = fs::read_to_string(&wrapper_pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
            }
            if grandchild_pid.is_none() {
                grandchild_pid = fs::read_to_string(&child_pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok());
            }
            if saw_counting.load(Ordering::Acquire)
                && wrapper_pid.is_some()
                && grandchild_pid.is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(
            saw_counting.load(Ordering::Acquire),
            "must observe real Counting progress frame before invoking cancel_clone"
        );
        let wrapper_pid = wrapper_pid.expect("slow upload-pack wrapper pid recorded");
        let grandchild_pid = grandchild_pid.expect("slow upload-pack grandchild pid recorded");
        assert!(
            platform::is_process_alive(grandchild_pid),
            "grandchild pid {grandchild_pid} must be alive prior to cancel_clone"
        );

        let cancel_resp = cancel_clone(CloneCancelRequest {
            operation_id: op_id.clone(),
        })
        .await
        .expect("cancel_clone must succeed");
        assert!(cancel_resp.accepted);
        assert!(!cancel_resp.already_terminal);
        assert_eq!(cancel_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(cancel_resp.retained_temp_path.is_none());

        // 整棵进程树（含孙进程）必须在 cancel_clone 返回清理状态时已完全退出
        assert!(
            !platform::is_process_alive(wrapper_pid),
            "wrapper pid {wrapper_pid} leaked after cancel_clone"
        );
        assert!(
            !platform::is_process_alive(grandchild_pid),
            "grandchild pid {grandchild_pid} leaked after cancel_clone"
        );

        let clone_resp = clone_task
            .await
            .expect("join cancelled clone task")
            .expect("cancelled clone returns structured Cancelled response");
        assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert_eq!(clone_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(clone_resp.retained_temp_path.is_none());
        assert!(clone_resp.repo_id.is_none());
        assert!(!target_dir.exists());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
        assert!(manager.list_open_repo_ids().is_empty());

        let captured = lock_std_mutex(&frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured, &op_id),
            CloneTerminalKind::Cancelled
        );

        // 重复取消严格幂等并回报同一清理结果
        let repeat_cancel = cancel_clone(CloneCancelRequest {
            operation_id: op_id,
        })
        .await
        .expect("duplicate cancel_clone must be idempotent");
        assert!(!repeat_cancel.accepted);
        assert!(repeat_cancel.already_terminal);
        assert_eq!(repeat_cancel.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(repeat_cancel.retained_temp_path.is_none());
    });
}

#[test]
fn clone_cleanup_retains_staging_dir_as_uncertain_on_foreign_files_or_tampered_marker() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-11a3-foreign");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-foreign-dest");
        let manager = remote.new_isolated_mem_manager();

        // 场景 A：暂存包装目录顶层出现未授权外来文件 -> 保留目录并上报 RetainedUncertain
        let top_target = dest_root.path().join("foreign-top-target");
        let top_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let top_frames_cb = Arc::clone(&top_frames);
        let top_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: top_target.to_string_lossy().into_owned(),
                branch: Some("nonexistent/trigger-cleanup".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-foreign-top".to_string(),
            },
            move |frame| lock_std_mutex(&top_frames_cb).push(frame),
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                before_cleanup_hook: Some(Box::new(|staging_dir| {
                    fs::write(
                        staging_dir.join("foreign_user_file.txt"),
                        b"precious foreign data\n",
                    )
                    .expect("inject foreign top file");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("failed clone with foreign file returns structured response");

        assert_eq!(top_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            top_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        let retained_top = top_resp
            .retained_temp_path
            .clone()
            .expect("RetainedUncertain must expose retained_temp_path");
        let retained_top_dir = PathBuf::from(&retained_top);
        assert_eq!(
            fs::read(retained_top_dir.join("foreign_user_file.txt"))
                .expect("foreign top file must remain untouched"),
            b"precious foreign data\n"
        );
        assert!(manager.list_open_repo_ids().is_empty());
        let captured_top_frames = lock_std_mutex(&top_frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured_top_frames, "op-unit-foreign-top"),
            CloneTerminalKind::Failed
        );

        // 终态后重复查询 cancel_clone 同样幂等返回 RetainedUncertain 与同一保留路径
        let repeat_top = cancel_clone(CloneCancelRequest {
            operation_id: "op-unit-foreign-top".to_string(),
        })
        .await
        .expect("repeat cancel_clone after RetainedUncertain");
        assert!(!repeat_top.accepted);
        assert!(repeat_top.already_terminal);
        assert_eq!(
            repeat_top.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        assert_eq!(
            repeat_top.retained_temp_path.as_deref(),
            Some(retained_top.as_str())
        );

        // 场景 B：暂存仓库工作树内出现不在 `.git/index` 追踪集合内的外来文件 -> 保留并上报 RetainedUncertain
        let wt_target = dest_root.path().join("foreign-wt-target");
        let wt_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: wt_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-foreign-wt".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                // 在交付瞬间占位目标路径迫使交付失败进入安全清理，并向 repo 工作树注入未追踪外来文件
                before_deliver_hook: Some(Box::new(|target| {
                    fs::create_dir_all(target).expect("create colliding target");
                })),
                before_cleanup_hook: Some(Box::new(|staging_dir| {
                    fs::write(
                        staging_dir.join("repo").join("foreign_untracked.txt"),
                        b"untracked foreign payload\n",
                    )
                    .expect("inject foreign worktree file");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("delivery failure with foreign worktree file returns structured response");
        assert_eq!(wt_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            wt_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        let retained_wt = PathBuf::from(
            wt_resp
                .retained_temp_path
                .expect("retained worktree temp path"),
        );
        assert_eq!(
            fs::read(retained_wt.join("repo").join("foreign_untracked.txt"))
                .expect("foreign worktree file must be preserved"),
            b"untracked foreign payload\n"
        );
        assert!(manager.list_open_repo_ids().is_empty());

        // 场景 C：归属标记文件被篡改 -> 绝不删除，返回 RetainedUncertain
        let marker_target = dest_root.path().join("tampered-marker-target");
        let marker_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: marker_target.to_string_lossy().into_owned(),
                branch: Some("nonexistent/trigger-tamper".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-tampered-marker".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                before_cleanup_hook: Some(Box::new(|staging_dir| {
                    fs::write(
                        staging_dir.join(CLONE_OWNER_MARKER_FILE),
                        b"{\"tampered\":true}",
                    )
                    .expect("tamper owner marker");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("failed clone with tampered marker returns structured response");
        assert_eq!(marker_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            marker_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        let retained_marker_dir = PathBuf::from(
            marker_resp
                .retained_temp_path
                .expect("retained tampered marker dir"),
        );
        assert!(retained_marker_dir.is_dir());
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

#[test]
fn clone_cancel_during_delivery_returns_already_terminal_and_target_race_never_overwrites() {
    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-11a3-deliver-race");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-11a3-deliver-dest");
        let manager = Arc::new(remote.new_isolated_mem_manager());

        // 1. 取消与交付竞争：任务已进入 Delivering 阶段后调用 cancel_clone 必须立即无死锁返回 already_terminal=true，
        //    且交付完成后仅发射唯一 Completed 终态帧并成功登记仓库
        let deliver_target = dest_root.path().join("deliver-vs-cancel");
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let mgr_task = Arc::clone(&manager);
        let op_id = "op-unit-deliver-race".to_string();

        let req = CloneRepoRequest {
            remote_url: remote.file_url(),
            target_path: deliver_target.to_string_lossy().into_owned(),
            branch: Some("main".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: op_id.clone(),
        };
        let opts = CloneInternalOptions {
            env_state: Some(remote.env_state.clone()),
            before_deliver_hook: Some(Box::new(move |_target| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            })),
            ..CloneInternalOptions::default()
        };

        let clone_task = tokio::spawn(async move {
            clone_repo_internal(
                &mgr_task,
                req,
                move |frame| lock_std_mutex(&frames_cb).push(frame),
                opts,
            )
            .await
        });

        tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("clone task must enter Delivering phase");
        })
        .await
        .expect("join entered_rx wait");

        let cancel_resp = cancel_clone(CloneCancelRequest {
            operation_id: op_id.clone(),
        })
        .await
        .expect("cancel_clone during Delivering must return immediately");
        assert!(!cancel_resp.accepted);
        assert!(cancel_resp.already_terminal);
        assert_eq!(cancel_resp.cleanup_status, CloneCleanupStatus::NotNeeded);

        release_tx.send(()).expect("release delivery barrier");
        let deliver_resp = clone_task
            .await
            .expect("join delivering clone task")
            .expect("delivering clone must complete cleanly");
        assert_eq!(deliver_resp.terminal_kind, CloneTerminalKind::Completed);
        let repo_id = deliver_resp.repo_id.expect("delivered repo_id");
        assert!(manager.get_handle(&repo_id).is_ok());
        let captured_deliver_frames = lock_std_mutex(&frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured_deliver_frames, &op_id),
            CloneTerminalKind::Completed
        );

        // 2. 交付瞬间目标路径被并发创建：原子拒绝覆盖、保留哨兵文件、清理暂存目录、绝不登记
        let race_target = dest_root.path().join("deliver-target-appeared");
        let race_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let race_frames_cb = Arc::clone(&race_frames);
        let open_before = manager.list_open_repo_ids().len();

        let collide_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: race_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-deliver-collide".to_string(),
            },
            move |frame| lock_std_mutex(&race_frames_cb).push(frame),
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                before_deliver_hook: Some(Box::new(|target| {
                    fs::create_dir_all(target).expect("create colliding target dir");
                    fs::write(target.join("sentinel.txt"), b"RACE SENTINEL\n")
                        .expect("write race sentinel");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("delivery collision returns structured Failed response");

        assert_eq!(collide_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(collide_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(collide_resp.repo_id.is_none());
        assert_eq!(
            fs::read(race_target.join("sentinel.txt")).expect("race sentinel intact"),
            b"RACE SENTINEL\n"
        );
        assert!(!race_target.join(".git").exists());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
        assert_eq!(manager.list_open_repo_ids().len(), open_before);
        let captured_collide_frames = lock_std_mutex(&race_frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured_collide_frames, "op-unit-deliver-collide"),
            CloneTerminalKind::Failed
        );
    });
}

#[test]
fn commit_amend_hardening_covers_root_merge_rejection_hooks_and_signing_inheritance() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 根提交仅改提交说明（工作区/暂存区零改动）Amend：保留 0 parents 与原树对象
        let root_repo = TempGitRepo::new("turret-writer-11a3-amend-root", true);
        let manager = RepoManager::new(root_repo.env_state.clone());
        let (root_handle, root_snap0) = manager
            .open_repo_handle(root_repo.path(), None)
            .await
            .expect("open root amend repo");
        let orig_root_oid = root_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let orig_root_tree = root_repo
            .git_stdout(&["rev-parse", "HEAD^{tree}"])
            .trim()
            .to_string();
        assert!(
            root_repo
                .git_stdout(&["rev-list", "--parents", "-n", "1", "HEAD"])
                .trim()
                == orig_root_oid
        );

        let amended_root = commit(
            &root_handle,
            CommitRequest {
                repo_id: root_handle.repo_id().to_string(),
                subject: "chore: amended root subject".to_string(),
                body: "Updated root description.".to_string(),
                amend: true,
                no_verify: false,
                operation_id: "op-amend-root-msg".to_string(),
                expected_state_version: root_snap0.state_version,
                expected_index_version: root_snap0.index_version,
            },
            None,
            None,
        )
        .await
        .expect("message-only amend on root commit must succeed");
        assert_ne!(amended_root.commit_oid, orig_root_oid);
        assert_eq!(
            root_repo.git_stdout(&["rev-parse", "HEAD^{tree}"]).trim(),
            orig_root_tree
        );
        assert_eq!(
            root_repo
                .git_stdout(&["rev-list", "--parents", "-n", "1", "HEAD"])
                .trim(),
            amended_root.commit_oid,
            "amended root commit must remain a root commit with 0 parents"
        );
        assert_eq!(
            root_repo.git_stdout(&["log", "-1", "--format=%s"]).trim(),
            "chore: amended root subject"
        );

        // 2. commit-msg Hook 继承：失败返回 HookFailed 并保留原 HEAD；no_verify=true 跳过 commit-msg 成功 Amend
        let commit_msg_hook = root_handle.common_dir().join("hooks").join("commit-msg");
        fs::create_dir_all(commit_msg_hook.parent().expect("hooks dir")).expect("create hooks dir");
        fs::write(
            &commit_msg_hook,
            "#!/bin/sh\necho 'commit-msg rejected amend' >&2\nexit 1\n",
        )
        .expect("write commit-msg hook");
        platform::set_executable_permissions(&commit_msg_hook).expect("chmod commit-msg");

        let head_before_hook = root_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let hook_err = commit(
            &root_handle,
            CommitRequest {
                repo_id: root_handle.repo_id().to_string(),
                subject: "chore: blocked by commit-msg hook".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-amend-hook-fail".to_string(),
                expected_state_version: amended_root.snapshot.state_version,
                expected_index_version: amended_root.snapshot.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("failing commit-msg hook must block amend");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);
        assert_eq!(
            root_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
            head_before_hook,
            "failed hook on amend must preserve original HEAD"
        );

        let cur_after_hook = root_handle.latest_snapshot();
        let bypassed = commit(
            &root_handle,
            CommitRequest {
                repo_id: root_handle.repo_id().to_string(),
                subject: "chore: amend with no_verify".to_string(),
                body: String::new(),
                amend: true,
                no_verify: true,
                operation_id: "op-amend-no-verify".to_string(),
                expected_state_version: cur_after_hook.state_version,
                expected_index_version: cur_after_hook.index_version,
            },
            None,
            None,
        )
        .await
        .expect("no_verify=true must bypass commit-msg hook during amend");
        assert_ne!(bypassed.commit_oid, head_before_hook);

        // 3. 签名配置继承（GPG/SSH）与前台交互认证策略核验：
        //    开启 commit.gpgsign=true 后 amend 必须真实触发签名流程，失败归类为 GitCliFailed 且保留原 HEAD
        let runner = ProcessRunner::new(root_repo.env_state.clone());
        let fg_ctx = WriteContext {
            repo_id: root_handle.repo_id().to_string(),
            operation_id: "op-amend-fg-check".to_string(),
            worktree_root: root_handle.worktree_root().to_path_buf(),
            git_dir: root_handle.git_dir().to_path_buf(),
            common_dir: root_handle.common_dir().to_path_buf(),
            is_linked_worktree: false,
            env_state: root_repo.env_state.clone(),
            git_env_overrides: Vec::new(),
            cancel: None,
            base_state_version: bypassed.snapshot.state_version,
            base_index_version: bypassed.snapshot.index_version,
        };
        let fg_cmd = build_write_git_command_with_auth(
            &runner,
            &fg_ctx,
            &[OsString::from("commit"), OsString::from("--amend")],
            true,
            AuthMode::ForegroundInteractive,
        )
        .expect("build fg commit cmd");
        assert!(fg_cmd
            .get_envs()
            .all(|(k, v)| k != OsStr::new("GIT_TERMINAL_PROMPT") || v != Some(OsStr::new("0"))));
        assert!(fg_cmd
            .get_envs()
            .all(|(k, v)| k != OsStr::new("SSH_ASKPASS") || v != Some(OsStr::new(""))));

        root_repo.git_ok(&["config", "--local", "commit.gpgsign", "true"]);
        root_repo.git_ok(&[
            "config",
            "--local",
            "gpg.program",
            "nonexistent-turret-amend-gpg-404",
        ]);
        let head_before_sign = root_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let sign_err = commit(
            &root_handle,
            CommitRequest {
                repo_id: root_handle.repo_id().to_string(),
                subject: "chore: amend must honor signing config".to_string(),
                body: String::new(),
                amend: true,
                no_verify: true,
                operation_id: "op-amend-sign-fail".to_string(),
                expected_state_version: bypassed.snapshot.state_version,
                expected_index_version: bypassed.snapshot.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("amend must inherit commit.gpgsign and fail when signing fails");
        assert_eq!(sign_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            root_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
            head_before_sign,
            "failed signing during amend must preserve original HEAD"
        );

        // 4. Merge 进行中（冲突中与冲突已解决但 MERGE_HEAD 仍在两种情况）一律拒绝 Amend
        let merge_repo = TempGitRepo::new("turret-writer-11a3-amend-merge", true);
        merge_repo.git_ok(&["checkout", "-b", "topic-amend"]);
        merge_repo.write_file("tracked.txt", b"topic conflict line\n");
        merge_repo.git_ok(&["add", "tracked.txt"]);
        merge_repo.git_ok(&["commit", "-m", "feat: topic conflict"]);
        merge_repo.git_ok(&["checkout", "main"]);
        merge_repo.write_file("tracked.txt", b"main conflict line\n");
        merge_repo.git_ok(&["add", "tracked.txt"]);
        merge_repo.git_ok(&["commit", "-m", "feat: main conflict"]);
        let merge_res = merge_repo.git_raw(&["merge", "topic-amend"]);
        assert!(!merge_res.status.success());

        let (merge_handle, merge_snap0) = manager
            .open_repo_handle(merge_repo.path(), None)
            .await
            .expect("open merging repo for amend test");
        assert_eq!(merge_snap0.operation_kind, RepoOperationKind::Merging);
        let head_during_merge = merge_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();

        let amend_conflict_err = commit(
            &merge_handle,
            CommitRequest {
                repo_id: merge_handle.repo_id().to_string(),
                subject: "chore: forbidden amend during conflict merge".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-amend-merge-conflict".to_string(),
                expected_state_version: merge_snap0.state_version,
                expected_index_version: merge_snap0.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("amend during conflicted merge must fail with InvalidInput");
        assert_eq!(amend_conflict_err.code, AppErrorCode::InvalidInput);

        // 解决冲突并暂存（conflict_count=0，但 MERGE_HEAD 仍存在）后依然必须拒绝 amend
        merge_repo.write_file("tracked.txt", b"resolved merge content\n");
        let merge_snap1 = merge_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh resolved merge");
        let merge_snap2 = stage_paths(
            &merge_handle,
            StagePathsRequest {
                repo_id: merge_handle.repo_id().to_string(),
                paths: vec!["tracked.txt".to_string()],
                operation_id: "op-amend-merge-stage-resolved".to_string(),
                expected_state_version: merge_snap1.state_version,
                expected_index_version: merge_snap1.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved conflict file");
        assert_eq!(merge_snap2.operation_kind, RepoOperationKind::Merging);
        assert_eq!(merge_snap2.conflict_count, 0);

        let amend_resolved_merge_err = commit(
            &merge_handle,
            CommitRequest {
                repo_id: merge_handle.repo_id().to_string(),
                subject: "chore: forbidden amend while MERGE_HEAD exists".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-amend-merge-resolved".to_string(),
                expected_state_version: merge_snap2.state_version,
                expected_index_version: merge_snap2.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("amend while merge is in progress must fail even after resolving conflicts");
        assert_eq!(amend_resolved_merge_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            merge_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
            head_during_merge
        );
        assert!(merge_handle.git_dir().join("MERGE_HEAD").exists());
    });
}

// ========================================================================
// M1.1（11A.3）R2 回归单元测试：覆盖 P0-01..04、P1-10、P1-17..23、P2-04、P2-08
// ========================================================================

#[test]
fn init_repo_failure_recovery_protects_foreign_files_and_replaced_dirs() {
    let rt = build_test_rt();
    rt.block_on(async {
        let tmp = ExclusiveTempDir::new_or_panic("turret-writer-r2-p001-init-recover");
        let data_dir = tmp.path().join("app-data");
        let env_state = EnvFixState::new();
        let manager = RepoManager::new_with_data_dir(env_state.clone(), &data_dir);

        // 1. 本次新建目录且 git init 失败后仍为空、身份未变 -> 非递归安全移除
        let clean_fail_target = tmp.path().join("clean-fail-dir");
        let clean_err = init_repo_internal(
            &manager,
            InitRepoRequest {
                target_path: clean_fail_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-r2-init-clean-fail".to_string(),
            },
            InitInternalOptions {
                env_state: Some(env_state.clone()),
                extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                before_fail_cleanup_hook: None,
                ..Default::default()
            },
        )
        .await
        .expect_err("invalid git init flag must fail");
        assert_eq!(clean_err.code, AppErrorCode::GitCliFailed);
        assert!(
            !clean_fail_target.exists(),
            "empty newly created init dir with matching identity must be safely removed"
        );

        // 2. 失败回收前目录内被注入外来文件 -> 严禁 remove_dir_all，完整保留现场并明确回报残留路径
        let foreign_target = tmp.path().join("foreign-file-init-dir");
        let foreign_err = init_repo_internal(
            &manager,
            InitRepoRequest {
                target_path: foreign_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-r2-init-foreign-file".to_string(),
            },
            InitInternalOptions {
                env_state: Some(env_state.clone()),
                extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                before_fail_cleanup_hook: Some(Box::new(|dir| {
                    fs::write(dir.join("precious_foreign.txt"), b"DO NOT DELETE\n")
                        .expect("inject foreign file into init dir");
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("init failure with foreign file must return error");
        assert_eq!(foreign_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            fs::read(foreign_target.join("precious_foreign.txt"))
                .expect("foreign file must survive init failure recovery"),
            b"DO NOT DELETE\n"
        );
        assert!(
            foreign_err.message.contains("retained directory at"),
            "error message must report retained path: {}",
            foreign_err.message
        );
        assert!(
            foreign_err
                .details
                .as_ref()
                .and_then(|d| d.get("retainedPath"))
                .and_then(serde_json::Value::as_str)
                .is_some(),
            "error details must include retainedPath: {:?}",
            foreign_err.details
        );

        // 3. 失败回收前原新建目录被移走并在原路径替换为同名新空目录 -> 底层身份失配，保留新目录并回报路径
        let replaced_target = tmp.path().join("replaced-init-dir");
        let aside_dir = tmp.path().join("replaced-init-dir-aside");
        let aside_for_hook = aside_dir.clone();
        let replaced_identity_slot = Arc::new(StdMutex::new(None::<platform::FileIdentity>));
        let replaced_id_cb = Arc::clone(&replaced_identity_slot);
        let replaced_err = init_repo_internal(
            &manager,
            InitRepoRequest {
                target_path: replaced_target.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-r2-init-replaced-dir".to_string(),
            },
            InitInternalOptions {
                env_state: Some(env_state.clone()),
                extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                before_fail_cleanup_hook: Some(Box::new(move |dir| {
                    // 移走原目录（保活原 inode 避免复用），在原路径创建全新同名空目录
                    fs::rename(dir, &aside_for_hook).expect("move original init dir aside");
                    fs::create_dir(dir).expect("create replacement empty dir at same path");
                    let new_id = platform::symlink_file_identity(dir)
                        .expect("query replacement dir identity");
                    *lock_std_mutex(&replaced_id_cb) = Some(new_id);
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("init failure with replaced directory must return error");
        assert_eq!(replaced_err.code, AppErrorCode::GitCliFailed);
        let expected_replaced_id =
            lock_std_mutex(&replaced_identity_slot).expect("replacement identity captured");
        assert_eq!(
            platform::symlink_file_identity(&replaced_target)
                .expect("replacement dir must remain untouched"),
            expected_replaced_id
        );
        assert!(
            replaced_err.message.contains("replaced"),
            "error message must mention directory replacement: {}",
            replaced_err.message
        );
        assert!(replaced_err
            .details
            .as_ref()
            .and_then(|d| d.get("retainedPath"))
            .and_then(serde_json::Value::as_str)
            .is_some());

        // 4. 预先存在的空目录：init 失败绝不可删除原已有空目录
        let pre_existing_empty = tmp.path().join("pre-existing-empty-dir");
        fs::create_dir(&pre_existing_empty).expect("create pre-existing empty dir");
        let pre_existing_id = platform::symlink_file_identity(&pre_existing_empty)
            .expect("query pre-existing empty dir identity");
        let _ = init_repo_internal(
            &manager,
            InitRepoRequest {
                target_path: pre_existing_empty.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-r2-init-pre-existing-fail".to_string(),
            },
            InitInternalOptions {
                env_state: Some(env_state),
                extra_init_args: vec![OsString::from("--turret-nonexistent-init-flag")],
                before_fail_cleanup_hook: None,
                ..Default::default()
            },
        )
        .await
        .expect_err("init failure on pre-existing dir");
        assert_eq!(
            platform::symlink_file_identity(&pre_existing_empty)
                .expect("pre-existing empty dir must never be deleted"),
            pre_existing_id
        );
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

#[test]
fn clone_cleanup_retains_on_modified_tracked_file_git_foreign_file_and_post_audit_insert() {
    let rt = build_test_rt();
    rt.block_on(async {
        // 1. 校验内置纯 Rust SHA-1 / SHA-256 哈希标准向量及 Git blob OID 一致性
        let mut s1 = Sha1Hasher::new();
        s1.update(b"abc");
        assert_eq!(
            s1.finalize_hex(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        let mut s256 = Sha256Hasher::new();
        s256.update(b"abc");
        assert_eq!(
            s256.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            compute_git_blob_oid_from_bytes(b"hello world\n", 40).as_deref(),
            Some("3b18e512dba79e4c8300dd08aeb37f8e728b8dad")
        );

        let remote = TempBareRemote::new("turret-writer-r2-p002-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p002-dest");
        let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));

        // 2. 场景 A：清理前改写已跟踪文件 README.md -> 内容哈希与基线均不匹配，保留现场并回报 RetainedUncertain
        let mod_target = dest_root.path().join("modified-tracked-target");
        let mod_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: mod_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p002-mod-tracked".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                extra_envs: remote.iso_envs.clone(),
                before_deliver_hook: Some(Box::new(|target| {
                    fs::create_dir_all(target).expect("collide delivery target");
                })),
                before_cleanup_hook: Some(Box::new(|staging_dir| {
                    fs::write(
                        staging_dir.join("repo").join("README.md"),
                        b"# USER EDITED CONTENT MUST SURVIVE\n",
                    )
                    .expect("overwrite tracked README.md");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("delivery failure returns structured response");
        assert_eq!(mod_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            mod_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        let retained_mod = PathBuf::from(
            mod_resp
                .retained_temp_path
                .expect("modified tracked file must expose retained_temp_path"),
        );
        assert_eq!(
            fs::read(retained_mod.join("repo").join("README.md"))
                .expect("edited README.md must be preserved"),
            b"# USER EDITED CONTENT MUST SURVIVE\n"
        );

        // 3. 场景 B：清理前在 repo/.git 内新增外来文件 repo/.git/notes.private -> 保留并回报 RetainedUncertain
        let git_foreign_target = dest_root.path().join("git-foreign-target");
        let git_foreign_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: git_foreign_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p002-git-foreign".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                extra_envs: remote.iso_envs.clone(),
                before_deliver_hook: Some(Box::new(|target| {
                    fs::create_dir_all(target).expect("collide delivery target");
                })),
                before_cleanup_hook: Some(Box::new(|staging_dir| {
                    fs::write(
                        staging_dir.join("repo").join(".git").join("notes.private"),
                        b"private notes inside .git\n",
                    )
                    .expect("write repo/.git/notes.private");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("delivery failure returns structured response");
        assert_eq!(git_foreign_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            git_foreign_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        let retained_git_foreign = PathBuf::from(
            git_foreign_resp
                .retained_temp_path
                .expect("foreign .git file must expose retained_temp_path"),
        );
        assert_eq!(
            fs::read(
                retained_git_foreign
                    .join("repo")
                    .join(".git")
                    .join("notes.private")
            )
            .expect("repo/.git/notes.private must be preserved"),
            b"private notes inside .git\n"
        );

        // 4. 场景 C：无 post_clone_manifest（模拟中途取消半成品）下直接审计清理：
        //    C1 改写已跟踪 README.md 拦下；C2 新增 repo/.git/notes.private 拦下；C3 审计后外插文件被非递归 remove_dir 拦下
        let make_cloned_staging = |label: &str| -> CloneStagingContext {
            let target = dest_root.path().join(label);
            let resolved = resolve_and_validate_repo_target_path(&target.to_string_lossy(), false)
                .expect("resolve staging target");
            let ctx = create_owned_clone_staging_dir_sync(&resolved, label, None)
                .ok()
                .expect("create owned staging dir");
            let out = build_isolated_test_git_cmd(
                &remote.env_state,
                &ctx.staging_dir,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "clone",
                    "--branch",
                    "main",
                    "--",
                    &remote.file_url(),
                    &ctx.clone_work_dir.to_string_lossy(),
                ],
                &remote.iso_envs,
            )
            .output()
            .expect("run fixture clone into staging");
            assert!(out.status.success(), "fixture clone failed: {out:?}");
            ctx
        };

        let ctx_c1 = make_cloned_staging("op-r2-p002-nomanifest-mod");
        fs::write(
            ctx_c1.clone_work_dir.join("README.md"),
            b"TAMPERED WITHOUT MANIFEST\n",
        )
        .expect("tamper README without manifest");
        let (st_c1, path_c1) = cleanup_clone_staging_dir_async(
            &ctx_c1,
            &remote.env_state,
            &remote.iso_envs,
            CloneCleanupBaseline::GitStartedNoManifest,
        )
        .await;
        assert_eq!(st_c1, CloneCleanupStatus::RetainedUncertain);
        assert!(path_c1.is_some());
        assert_eq!(
            fs::read(ctx_c1.clone_work_dir.join("README.md")).expect("README intact"),
            b"TAMPERED WITHOUT MANIFEST\n"
        );

        let ctx_c2 = make_cloned_staging("op-r2-p002-nomanifest-dotgit");
        fs::write(
            ctx_c2.clone_work_dir.join(".git").join("notes.private"),
            b"SECRET NOTES NO MANIFEST\n",
        )
        .expect("inject notes.private without manifest");
        let (st_c2, path_c2) = cleanup_clone_staging_dir_async(
            &ctx_c2,
            &remote.env_state,
            &remote.iso_envs,
            CloneCleanupBaseline::GitStartedNoManifest,
        )
        .await;
        assert_eq!(st_c2, CloneCleanupStatus::RetainedUncertain);
        assert!(path_c2.is_some());
        assert_eq!(
            fs::read(ctx_c2.clone_work_dir.join(".git").join("notes.private"))
                .expect("notes.private intact"),
            b"SECRET NOTES NO MANIFEST\n"
        );

        // C3：审计通过后、删除执行前向工作树插入新文件 -> 句柄锚定全量复核拒绝清空并返回 RetainedUncertain
        let ctx_c3 = make_cloned_staging("op-r2-p002-post-audit-insert");
        let tpl_c3 =
            resolve_fresh_git_template_sha256_map_async(&remote.iso_envs, None, AUX_GIT_TIMEOUT)
                .await;
        let cfg_c3 =
            audit_clone_dotgit_config_async(&ctx_c3, &remote.env_state, &remote.iso_envs).await;
        let pre_audit = inspect_staging_dir_before_cleanup_sync(
            &ctx_c3,
            &CloneCleanupBaseline::GitStartedNoManifest,
            tpl_c3.as_ref(),
            &cfg_c3,
        );
        let mut plan = match pre_audit {
            StagingPreCleanupAudit::NeedsTrackedWorktreeCheck(p) => p,
            _ => panic!("expected NeedsTrackedWorktreeCheck for clean cloned staging"),
        };
        let ls_out = build_isolated_test_git_cmd(
            &remote.env_state,
            &ctx_c3.clone_work_dir,
            &["ls-files", "-s", "-z"],
            &remote.iso_envs,
        )
        .output()
        .expect("run ls-files -s -z");
        assert!(ls_out.status.success());
        let (tracked_files, tracked_dirs) =
            parse_clone_tracked_index_blobs_z(&ls_out.stdout).expect("parse tracked blobs");
        assert!(audit_worktree_matches_tracked_index_sync(
            &ctx_c3.staging_dir,
            &ctx_c3.clone_work_dir,
            b"",
            true,
            1,
            &tracked_files,
            &tracked_dirs,
            false,
            None,
            cfg_c3.local_inventory.as_ref(),
            &mut plan,
        ));
        // 审计通过之后插入外来文件，验证非递归删除不误删
        let late_file = ctx_c3.clone_work_dir.join("late_toctou_insert.txt");
        fs::write(&late_file, b"POST AUDIT FOREIGN PAYLOAD\n").expect("write late insert");
        let toctou_status = safe_remove_audited_staging_tree_sync(&ctx_c3, plan);
        assert_eq!(toctou_status, CloneCleanupStatus::RetainedUncertain);
        assert_eq!(
            fs::read(&late_file).expect("post-audit foreign file must survive"),
            b"POST AUDIT FOREIGN PAYLOAD\n"
        );
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

#[test]
fn clone_delivery_atomically_refuses_empty_dir_appearing_after_final_existence_check() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p003-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p003-dest");
        let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));

        let race_target = dest_root.path().join("atomic-empty-dir-race");
        let empty_dir_identity_slot = Arc::new(StdMutex::new(None::<platform::FileIdentity>));
        let id_slot_cb = Arc::clone(&empty_dir_identity_slot);
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);

        let resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: race_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p003-atomic-empty".to_string(),
            },
            move |frame| lock_std_mutex(&frames_cb).push(frame),
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                // 在最终 symlink_metadata 存在性检查之后、rename_dir_no_replace 之前瞬间创建同名空目录
                after_final_existence_check_before_rename_hook: Some(Box::new(move |target| {
                    fs::create_dir(target).expect("inject racing empty dir before rename");
                    let id = platform::symlink_file_identity(target)
                        .expect("query racing empty dir identity");
                    *lock_std_mutex(&id_slot_cb) = Some(id);
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("atomic rename collision returns structured Failed response");

        assert_eq!(resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(resp.repo_id.is_none());
        assert!(manager.list_open_repo_ids().is_empty());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));

        // 同名空目录必须保持原底层身份且仍为空目录，绝不能被 POSIX rename 静默替换
        let expected_id =
            lock_std_mutex(&empty_dir_identity_slot).expect("empty dir identity recorded");
        assert_eq!(
            platform::symlink_file_identity(&race_target)
                .expect("racing empty dir must stay intact"),
            expected_id
        );
        assert!(
            fs::read_dir(&race_target)
                .expect("read racing empty dir")
                .next()
                .is_none(),
            "racing empty dir must not be overwritten with cloned files"
        );

        let captured = lock_std_mutex(&frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured, "op-r2-p003-atomic-empty"),
            CloneTerminalKind::Failed
        );
    });
}

#[test]
fn clone_process_tree_exit_three_state_and_detached_pipe_descendant_protection() {
    // 1. 显式三态清理准入契约校验（全平台运行）
    assert!(CloneProcessTreeExitState::NotStarted.can_safely_cleanup());
    assert!(!CloneProcessTreeExitState::StartedExitUnconfirmed.can_safely_cleanup());
    assert!(CloneProcessTreeExitState::ConfirmedTreeExited.can_safely_cleanup());

    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }

    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
            let remote = TempBareRemote::new("turret-writer-r2-p004-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p004-dest");
            let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));
            let git_bin = remote.env_state.resolve_git_program(None);

            // 2. 反例：upload-pack 派生关闭全部继承管道的中继进程，在 git clone 正常退出并锁定 T_reap 之后
            //    再派生剥离双因子令牌的同 PGID 存活后代 -> 交付失败进入清理前无法确认整树退出，
            //    必须拒绝删除暂存目录并返回 RetainedUncertain + retained_temp_path
            let unconfirm_script = dest_root.path().join("detached-unconfirm-upload-pack.sh");
            let relay_pid_file = dest_root.path().join("relay.pid");
            let late_trigger_file = dest_root.path().join("late.trigger");
            let late_pid_file = dest_root.path().join("late.pid");
            fs::write(
                &unconfirm_script,
                concat!(
                    "#!/bin/sh\n",
                    "(\n",
                    "  unset TURRET_PROCESS_TREE_ID TURRET_PROCESS_TREE_NONCE\n",
                    "  while [ ! -f \"$TURRET_TEST_LATE_TRIGGER\" ]; do sleep 0.01; done\n",
                    "  sleep 20 </dev/null >/dev/null 2>&1 &\n",
                    "  lpid=$!\n",
                    "  printf '%s\\n' \"$lpid\" > \"$TURRET_TEST_LATE_PID.tmp\"\n",
                    "  mv \"$TURRET_TEST_LATE_PID.tmp\" \"$TURRET_TEST_LATE_PID\"\n",
                    ") </dev/null >/dev/null 2>&1 &\n",
                    "rpid=$!\n",
                    "printf '%s\\n' \"$rpid\" > \"$TURRET_TEST_RELAY_PID.tmp\"\n",
                    "mv \"$TURRET_TEST_RELAY_PID.tmp\" \"$TURRET_TEST_RELAY_PID\"\n",
                    "exec \"$TURRET_TEST_GIT_BIN\" upload-pack \"$@\"\n"
                ),
            )
            .expect("write unconfirm upload-pack script");
            platform::set_executable_permissions(&unconfirm_script)
                .expect("chmod unconfirm script");

            let trigger_for_hook = late_trigger_file.clone();
            let late_pid_for_hook = late_pid_file.clone();
            let relay_pid_for_hook = relay_pid_file.clone();
            let unconfirm_target = dest_root.path().join("p004-unconfirmed-target");
            let unconfirm_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: unconfirm_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p004-unconfirmed".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    extra_clone_args: vec![OsString::from(format!(
                        "--upload-pack={}",
                        unconfirm_script.display()
                    ))],
                    extra_envs: vec![
                        (OsString::from("TURRET_TEST_GIT_BIN"), OsString::from(git_bin.clone())),
                        (
                            OsString::from("TURRET_TEST_RELAY_PID"),
                            relay_pid_file.as_os_str().to_os_string(),
                        ),
                        (
                            OsString::from("TURRET_TEST_LATE_TRIGGER"),
                            late_trigger_file.as_os_str().to_os_string(),
                        ),
                        (
                            OsString::from("TURRET_TEST_LATE_PID"),
                            late_pid_file.as_os_str().to_os_string(),
                        ),
                    ],
                    before_deliver_hook: Some(Box::new(move |target| {
                        // 跨越 T_reap 后触发派生同 PGID 无令牌后代并等待中继退出，再占位目标迫使进入清理
                        std::thread::sleep(Duration::from_millis(60));
                        fs::write(&trigger_for_hook, b"go\n").expect("write late trigger");
                        let mut lpid = None;
                        for _ in 0..200 {
                            if let Ok(s) = fs::read_to_string(&late_pid_for_hook) {
                                if let Ok(p) = s.trim().parse::<u32>() {
                                    if p > 1 {
                                        lpid = Some(p);
                                        break;
                                    }
                                }
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        assert!(lpid.is_some(), "late detached pid must be recorded");
                        if let Ok(rtext) = fs::read_to_string(&relay_pid_for_hook) {
                            if let Ok(rpid) = rtext.trim().parse::<u32>() {
                                for _ in 0..150 {
                                    if !platform::is_process_alive(rpid) {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(10));
                                }
                            }
                        }
                        fs::create_dir_all(target).expect("collide target to enter cleanup");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("unconfirmed tree exit returns structured Failed response");

            let late_pid: u32 = fs::read_to_string(&late_pid_file)
                .expect("read late pid")
                .trim()
                .parse()
                .expect("parse late pid");
            let late_was_alive = platform::is_process_alive(late_pid);
            let _ = std::process::Command::new("/bin/kill")
                .args(["-9", &late_pid.to_string()])
                .output();

            assert!(
                late_was_alive,
                "unverifiable post-reap PGID member must not be blindly killed"
            );
            assert_eq!(unconfirm_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(
                unconfirm_resp.cleanup_status,
                CloneCleanupStatus::RetainedUncertain
            );
            let retained_path = PathBuf::from(
                unconfirm_resp
                    .retained_temp_path
                    .expect("RetainedUncertain must report retained_temp_path"),
            );
            assert!(
                retained_path.join("repo").join("README.md").is_file(),
                "staging dir must NOT be deleted while process tree exit is unconfirmed"
            );

            // 3. 正例：可追踪的关管后代在 git clone 退出后仍存活 -> 保留的受监管句柄在清理前将其彻底终止，
            //    确认整树退出（ConfirmedTreeExited）后安全完成清理
            let trackable_script = dest_root.path().join("detached-trackable-upload-pack.sh");
            let trackable_pid_file = dest_root.path().join("trackable.pid");
            fs::write(
                &trackable_script,
                concat!(
                    "#!/bin/sh\n",
                    "sleep 20 </dev/null >/dev/null 2>&1 &\n",
                    "dpid=$!\n",
                    "printf '%s\\n' \"$dpid\" > \"$TURRET_TEST_DETACHED_PID.tmp\"\n",
                    "mv \"$TURRET_TEST_DETACHED_PID.tmp\" \"$TURRET_TEST_DETACHED_PID\"\n",
                    "sleep 0.05\n",
                    "exec \"$TURRET_TEST_GIT_BIN\" upload-pack \"$@\"\n"
                ),
            )
            .expect("write trackable upload-pack script");
            platform::set_executable_permissions(&trackable_script)
                .expect("chmod trackable script");

            let trackable_pid_for_hook = trackable_pid_file.clone();
            let saw_alive_before_cleanup = Arc::new(AtomicBool::new(false));
            let saw_alive_cb = Arc::clone(&saw_alive_before_cleanup);
            let trackable_target = dest_root.path().join("p004-trackable-target");
            let trackable_resp = clone_repo_internal(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: trackable_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-r2-p004-trackable".to_string(),
                },
                |_frame| {},
                CloneInternalOptions {
                    env_state: Some(remote.env_state.clone()),
                    extra_clone_args: vec![OsString::from(format!(
                        "--upload-pack={}",
                        trackable_script.display()
                    ))],
                    extra_envs: vec![
                        (OsString::from("TURRET_TEST_GIT_BIN"), OsString::from(git_bin)),
                        (
                            OsString::from("TURRET_TEST_DETACHED_PID"),
                            trackable_pid_file.as_os_str().to_os_string(),
                        ),
                    ],
                    before_deliver_hook: Some(Box::new(move |target| {
                        if let Ok(s) = fs::read_to_string(&trackable_pid_for_hook) {
                            if let Ok(p) = s.trim().parse::<u32>() {
                                saw_alive_cb.store(platform::is_process_alive(p), Ordering::Release);
                            }
                        }
                        fs::create_dir_all(target).expect("collide target to trigger cleanup");
                    })),
                    ..CloneInternalOptions::default()
                },
            )
            .await
            .expect("trackable detached descendant cleanup returns Failed response");

            let detached_pid: u32 = fs::read_to_string(&trackable_pid_file)
                .expect("read trackable detached pid")
                .trim()
                .parse()
                .expect("parse trackable detached pid");
            let detached_still_alive = platform::is_process_alive(detached_pid);
            if detached_still_alive {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-9", &detached_pid.to_string()])
                    .output();
            }
            assert!(
                saw_alive_before_cleanup.load(Ordering::Acquire),
                "detached pipe-closed descendant must still be alive after git clone exited"
            );
            assert!(
                !detached_still_alive,
                "retained supervision handle must terminate trackable detached descendant before cleanup"
            );
            assert_eq!(trackable_resp.terminal_kind, CloneTerminalKind::Failed);
            assert_eq!(trackable_resp.cleanup_status, CloneCleanupStatus::Cleaned);
            assert!(trackable_resp.retained_temp_path.is_none());
        });
}

#[test]
fn init_and_clone_preserve_trailing_spaces_without_silent_trim() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p110-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p110-dest");
        let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));

        // 前导空格目录名在全平台均应完整保留，绝不静默裁剪
        let leading_path = dest_root.path().join(" leading-repo");
        let resolved_leading =
            resolve_and_validate_repo_target_path(&leading_path.to_string_lossy(), true)
                .expect("leading space directory name must be preserved");
        assert_eq!(resolved_leading.leaf_name, " leading-repo");

        let trailing_init = dest_root.path().join("init-spaced ");
        let trimmed_init = dest_root.path().join("init-spaced");
        if platform::current_platform() == PlatformTarget::Windows {
            let err = resolve_and_validate_repo_target_path(&trailing_init.to_string_lossy(), true)
                .expect_err("Windows must reject trailing spaces rather than silently trimming");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
            return;
        }

        // POSIX：尾随空格路径与裁剪后路径拥有独立 target_path 与独立互斥键
        let res_spaced =
            resolve_and_validate_repo_target_path(&trailing_init.to_string_lossy(), true)
                .expect("resolve trailing-space path");
        let res_trimmed =
            resolve_and_validate_repo_target_path(&trimmed_init.to_string_lossy(), true)
                .expect("resolve non-spaced path");
        assert_eq!(res_spaced.leaf_name, "init-spaced ");
        assert_ne!(res_spaced.target_path, res_trimmed.target_path);
        assert_ne!(res_spaced.mutex_key, res_trimmed.mutex_key);

        // 真实 init_repo 到带尾随空格的目录，绝不创建裁剪后路径
        let init_resp = init_repo_internal(
            &manager,
            InitRepoRequest {
                target_path: trailing_init.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-r2-p110-init-spaced".to_string(),
            },
            InitInternalOptions {
                env_state: Some(remote.env_state.clone()),
                ..InitInternalOptions::default()
            },
        )
        .await
        .expect("init_repo with trailing space path must succeed");
        assert!(trailing_init.join(".git").is_dir());
        assert!(
            !trimmed_init.exists(),
            "init_repo must NOT silently trim trailing space to create '{}'",
            trimmed_init.display()
        );
        assert!(init_resp.worktree_path.ends_with("init-spaced "));

        // 真实 clone_repo 到带尾随空格的目录，绝不创建裁剪后路径
        let trailing_clone = dest_root.path().join("clone-spaced ");
        let trimmed_clone = dest_root.path().join("clone-spaced");
        let clone_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: trailing_clone.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p110-clone-spaced".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("clone_repo with trailing space path must succeed");
        assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Completed);
        assert!(trailing_clone.join(".git").is_dir());
        assert!(
            !trimmed_clone.exists(),
            "clone_repo must NOT silently trim trailing space to create '{}'",
            trimmed_clone.display()
        );
        assert!(clone_resp
            .worktree_path
            .as_deref()
            .is_some_and(|p| p.ends_with("clone-spaced ")));
    });
}

#[test]
fn amend_precheck_rejects_resolved_cherry_pick_and_revert_matching_reader() {
    let rt = build_test_rt();
    rt.block_on(async {
        let tmp_data = ExclusiveTempDir::new_or_panic("turret-writer-r2-p117-data");

        // 1. Cherry-pick 冲突解决并暂存（conflict_count == 0，但 CHERRY_PICK_HEAD 仍存在）
        let cp_repo = TempGitRepo::new("turret-writer-r2-p117-cp", true);
        cp_repo.git_ok(&["checkout", "-b", "cp-topic"]);
        cp_repo.write_file("tracked.txt", b"cp topic content\n");
        cp_repo.git_ok(&["add", "tracked.txt"]);
        cp_repo.git_ok(&["commit", "-m", "feat: cp topic"]);
        let cp_oid = cp_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        cp_repo.git_ok(&["checkout", "main"]);
        cp_repo.write_file("tracked.txt", b"cp main content\n");
        cp_repo.git_ok(&["add", "tracked.txt"]);
        cp_repo.git_ok(&["commit", "-m", "feat: cp main"]);
        let cp_res = cp_repo.git_raw(&["cherry-pick", &cp_oid]);
        assert!(!cp_res.status.success());

        let manager = RepoManager::new_with_data_dir(cp_repo.env_state.clone(), tmp_data.path());
        let (cp_handle, cp_snap0) = manager
            .open_repo_handle(cp_repo.path(), None)
            .await
            .expect("open cherry-picking repo");
        assert_eq!(cp_snap0.operation_kind, RepoOperationKind::CherryPicking);
        let cp_head_before = cp_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();

        // 解决冲突并暂存，使 conflict_count 归零，但 CHERRY_PICK_HEAD 仍存在
        cp_repo.write_file("tracked.txt", b"resolved cherry-pick content\n");
        let cp_snap1 = cp_handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after resolving cp conflict");
        let cp_snap2 = stage_paths(
            &cp_handle,
            StagePathsRequest {
                repo_id: cp_handle.repo_id().to_string(),
                paths: vec!["tracked.txt".to_string()],
                operation_id: "op-r2-p117-stage-cp".to_string(),
                expected_state_version: cp_snap1.state_version,
                expected_index_version: cp_snap1.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved cherry-pick file");
        assert_eq!(cp_snap2.conflict_count, 0);
        assert!(cp_handle.git_dir().join("CHERRY_PICK_HEAD").is_file());

        // reader 与 writer 共用判定完全一致：双侧均拒绝 Amend
        assert!(!reader::can_amend_message_only(
            cp_handle.git_dir(),
            cp_snap2.head_kind,
            cp_snap2.head_oid.as_deref(),
            cp_snap2.operation_kind,
            cp_snap2.conflict_count > 0,
        ));
        let cp_amend_err = commit(
            &cp_handle,
            CommitRequest {
                repo_id: cp_handle.repo_id().to_string(),
                subject: "chore: forbidden amend during resolved cherry-pick".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-r2-p117-amend-cp".to_string(),
                expected_state_version: cp_snap2.state_version,
                expected_index_version: cp_snap2.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("amend must be rejected while CHERRY_PICK_HEAD exists even with 0 conflicts");
        assert_eq!(cp_amend_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            cp_repo.git_stdout(&["rev-parse", "HEAD"]).trim(),
            cp_head_before
        );
        assert!(cp_handle.git_dir().join("CHERRY_PICK_HEAD").is_file());

        // 2. Revert 冲突解决并暂存（conflict_count == 0，但 REVERT_HEAD 仍存在）同样双侧拒绝 Amend
        let rv_repo = TempGitRepo::new("turret-writer-r2-p117-rv", true);
        rv_repo.write_file("tracked.txt", b"v2 content\n");
        rv_repo.git_ok(&["add", "tracked.txt"]);
        rv_repo.git_ok(&["commit", "-m", "feat: v2"]);
        let v2_oid = rv_repo
            .git_stdout(&["rev-parse", "HEAD"])
            .trim()
            .to_string();
        rv_repo.write_file("tracked.txt", b"v3 content\n");
        rv_repo.git_ok(&["add", "tracked.txt"]);
        rv_repo.git_ok(&["commit", "-m", "feat: v3"]);
        let rv_res = rv_repo.git_raw(&["revert", "--no-edit", &v2_oid]);
        assert!(!rv_res.status.success());

        let (rv_handle, _) = manager
            .open_repo_handle(rv_repo.path(), None)
            .await
            .expect("open reverting repo");
        rv_repo.write_file("tracked.txt", b"resolved revert content\n");
        let rv_snap1 = rv_handle.refresh_snapshot(None).await.expect("refresh rv");
        let rv_snap2 = stage_paths(
            &rv_handle,
            StagePathsRequest {
                repo_id: rv_handle.repo_id().to_string(),
                paths: vec!["tracked.txt".to_string()],
                operation_id: "op-r2-p117-stage-rv".to_string(),
                expected_state_version: rv_snap1.state_version,
                expected_index_version: rv_snap1.index_version,
            },
            None,
        )
        .await
        .expect("stage resolved revert file");
        assert_eq!(rv_snap2.conflict_count, 0);
        assert!(rv_handle.git_dir().join("REVERT_HEAD").is_file());

        assert!(!reader::can_amend_message_only(
            rv_handle.git_dir(),
            rv_snap2.head_kind,
            rv_snap2.head_oid.as_deref(),
            rv_snap2.operation_kind,
            rv_snap2.conflict_count > 0,
        ));
        let rv_amend_err = commit(
            &rv_handle,
            CommitRequest {
                repo_id: rv_handle.repo_id().to_string(),
                subject: "chore: forbidden amend during resolved revert".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-r2-p117-amend-rv".to_string(),
                expected_state_version: rv_snap2.state_version,
                expected_index_version: rv_snap2.index_version,
            },
            None,
            None,
        )
        .await
        .expect_err("amend must be rejected while REVERT_HEAD exists even with 0 conflicts");
        assert_eq!(rv_amend_err.code, AppErrorCode::InvalidInput);
    });
}

#[test]
fn init_and_clone_reject_nested_paths_inside_bare_repo_ancestors() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p118-bare");
        let data_dir = ExclusiveTempDir::new_or_panic("turret-writer-r2-p118-data");
        let manager = remote.new_isolated_manager(data_dir.path());

        let nested_cases = [
            remote.bare_dir.join("objects").join("new"),
            remote.bare_dir.join("new").join("sub"),
            remote.bare_dir.join("refs").join("heads").join("new-repo"),
            remote
                .bare_dir
                .join("deep-uncreated")
                .join("nested")
                .join("repo"),
        ];

        for (idx, bad_target) in nested_cases.iter().enumerate() {
            let init_err = init_repo(
                &manager,
                InitRepoRequest {
                    target_path: bad_target.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: format!("op-r2-p118-init-{idx}"),
                },
            )
            .await
            .expect_err("init_repo inside bare repository ancestor chain must be rejected");
            assert_eq!(init_err.code, AppErrorCode::InvalidInput);

            let clone_err = clone_repo(
                &manager,
                CloneRepoRequest {
                    remote_url: remote.file_url(),
                    target_path: bad_target.to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: format!("op-r2-p118-clone-{idx}"),
                },
                |_frame| {},
            )
            .await
            .expect_err("clone_repo inside bare repository ancestor chain must be rejected");
            assert_eq!(clone_err.code, AppErrorCode::InvalidInput);
        }

        // 确认在拒绝前未向裸仓库内创建任何新目录
        assert!(!remote.bare_dir.join("objects").join("new").exists());
        assert!(!remote.bare_dir.join("new").exists());
        assert!(!remote.bare_dir.join("deep-uncreated").exists());
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

#[test]
fn target_mutex_key_respects_filesystem_case_sensitivity() {
    let parent = Path::new("/tmp/turret-case-parent");
    let ci_upper = build_target_mutex_key(parent, "CaseRepo", false);
    let ci_lower = build_target_mutex_key(parent, "caserepo", false);
    assert_eq!(
        ci_upper, ci_lower,
        "case-insensitive volume must fold Repo and repo to the same mutex key"
    );

    let cs_upper = build_target_mutex_key(parent, "CaseRepo", true);
    let cs_lower = build_target_mutex_key(parent, "caserepo", true);
    assert_ne!(
        cs_upper, cs_lower,
        "case-sensitive volume must keep Repo and repo mutex keys distinct"
    );

    // 结合真实临时目录文件系统语义验证互斥锁行为
    let tmp = ExclusiveTempDir::new_or_panic("turret-writer-r2-p119-case");
    let canonical_tmp = fs::canonicalize(tmp.path()).expect("canonicalize tmp");
    let actual_case_sensitive = platform::is_dir_case_sensitive(&canonical_tmp);

    let upper_target = tmp.path().join("CaseRepo");
    let lower_target = tmp.path().join("caserepo");
    let res_upper = resolve_and_validate_repo_target_path(&upper_target.to_string_lossy(), false)
        .expect("resolve upper target");
    let res_lower = resolve_and_validate_repo_target_path(&lower_target.to_string_lossy(), false)
        .expect("resolve lower target");

    let _holder = TargetPathMutexGuard::try_acquire(
        res_upper.mutex_key.clone(),
        "op-r2-p119-upper",
        &res_upper.target_path,
    )
    .expect("acquire upper mutex");

    let lower_attempt = TargetPathMutexGuard::try_acquire(
        res_lower.mutex_key.clone(),
        "op-r2-p119-lower",
        &res_lower.target_path,
    );
    if actual_case_sensitive {
        assert!(
            lower_attempt.is_ok(),
            "case-sensitive volume must allow locking CaseRepo and caserepo concurrently"
        );
    } else {
        let err = lower_attempt
            .expect_err("case-insensitive volume must reject concurrent lock on caserepo");
        assert_eq!(err.code, AppErrorCode::RepoConflict);
    }
}

#[test]
fn clone_staging_guard_cleans_or_retains_on_marker_write_failure() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p120-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p120-dest");
        let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));

        // 1. 归属标记写入/落盘失败且暂存目录内无外来文件 -> RAII 守卫安全清理并返回 Cleaned（绝不误报 NotNeeded）
        let clean_target = dest_root.path().join("marker-fail-clean");
        let clean_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let clean_frames_cb = Arc::clone(&clean_frames);
        let clean_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: clean_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p120-marker-clean".to_string(),
            },
            move |frame| lock_std_mutex(&clean_frames_cb).push(frame),
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                fail_marker_write_hook: Some(Box::new(|_staging_dir| {})),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("marker write failure returns structured Failed response");
        assert_eq!(clean_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(clean_resp.cleanup_status, CloneCleanupStatus::Cleaned);
        assert!(clean_resp.retained_temp_path.is_none());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
        let cap_clean = lock_std_mutex(&clean_frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&cap_clean, "op-r2-p120-marker-clean"),
            CloneTerminalKind::Failed
        );

        // 2. 归属标记落盘失败同时暂存目录出现外来文件 -> 保留现场并返回 RetainedUncertain 与实际残留路径
        let retain_target = dest_root.path().join("marker-fail-retain");
        let retain_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: retain_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p120-marker-retain".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                fail_marker_write_hook: Some(Box::new(|staging_dir| {
                    fs::write(
                        staging_dir.join("foreign_during_marker.txt"),
                        b"FOREIGN PAYLOAD\n",
                    )
                    .expect("inject foreign file before guard cleanup");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("marker write failure with foreign file returns structured Failed response");
        assert_eq!(retain_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(
            retain_resp.cleanup_status,
            CloneCleanupStatus::RetainedUncertain
        );
        let retained_dir = PathBuf::from(
            retain_resp
                .retained_temp_path
                .expect("RetainedUncertain must report retained_temp_path"),
        );
        assert_eq!(
            fs::read(retained_dir.join("foreign_during_marker.txt"))
                .expect("foreign file must survive"),
            b"FOREIGN PAYLOAD\n"
        );
        assert!(manager.list_open_repo_ids().is_empty());
    });
}

#[test]
fn clone_fast_cancel_before_start_prevents_clone_execution() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p121-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p121-dest");
        let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));

        // 1. 在 clone_repo 启动前先收到快速取消 -> 记入有界提前取消记录；随后同 operation_id 启动直接 Cancelled 且不执行克隆
        let early_op = "op-r2-p121-early-cancel".to_string();
        let early_cancel = cancel_clone(CloneCancelRequest {
            operation_id: early_op.clone(),
        })
        .await
        .expect("early cancel_clone must succeed");
        assert!(!early_cancel.accepted);
        assert!(early_cancel.already_terminal);

        let early_target = dest_root.path().join("should-never-exist");
        let early_frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let early_frames_cb = Arc::clone(&early_frames);
        let early_resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: early_target.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: early_op.clone(),
            },
            move |frame| lock_std_mutex(&early_frames_cb).push(frame),
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("pre-cancelled clone must return structured Cancelled response");

        assert_eq!(early_resp.terminal_kind, CloneTerminalKind::Cancelled);
        assert_eq!(early_resp.cleanup_status, CloneCleanupStatus::NotNeeded);
        assert!(early_resp.repo_id.is_none());
        assert!(!early_target.exists());
        assert!(!TempBareRemote::has_leftover_staging_dirs(dest_root.path()));
        assert!(manager.list_open_repo_ids().is_empty());
        let captured = lock_std_mutex(&early_frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured, &early_op),
            CloneTerminalKind::Cancelled
        );

        // 2. 同步注册在首次 await 前生效：注册后立即 cancel_clone 必须受理（accepted=true）
        let sync_op = "op-r2-p121-sync-register";
        let (mut reg_guard, token, pre_cancelled) =
            CloneSessionRegistrationGuard::register(sync_op)
                .expect("register clone session synchronously");
        assert!(!pre_cancelled);
        assert!(!token.is_cancelled());

        let cancel_task = tokio::spawn(cancel_clone(CloneCancelRequest {
            operation_id: sync_op.to_string(),
        }));
        for _ in 0..100 {
            if token.is_cancelled() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            token.is_cancelled(),
            "cancel_clone must immediately observe synchronously registered session"
        );
        reg_guard.finish(CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::NotNeeded,
            retained_temp_path: None,
        });
        let sync_cancel_resp = cancel_task
            .await
            .expect("join sync cancel task")
            .expect("sync cancel succeeds");
        assert!(sync_cancel_resp.accepted);
        assert!(!sync_cancel_resp.already_terminal);
    });
}

#[test]
fn cancel_clone_rejected_during_failed_cleanup() {
    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p122-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p122-dest");
        let manager = Arc::new(remote.new_isolated_manager(dest_root.path().join("app-data")));

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let op_id = "op-r2-p122-fail-cleanup-lock".to_string();
        let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
        let frames_cb = Arc::clone(&frames);
        let mgr_task = Arc::clone(&manager);
        let fail_target = dest_root.path().join("fail-cleanup-race-target");

        let req = CloneRepoRequest {
            remote_url: remote.file_url(),
            target_path: fail_target.to_string_lossy().into_owned(),
            branch: Some("nonexistent/trigger-p122-fail".to_string()),
            auth_mode: SyncAuthMode::NonInteractive,
            operation_id: op_id.clone(),
        };
        let opts = CloneInternalOptions {
            env_state: Some(remote.env_state.clone()),
            before_cleanup_hook: Some(Box::new(move |_staging_dir| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            })),
            ..CloneInternalOptions::default()
        };

        let clone_task = tokio::spawn(async move {
            clone_repo_internal(
                &mgr_task,
                req,
                move |frame| lock_std_mutex(&frames_cb).push(frame),
                opts,
            )
            .await
        });

        tokio::task::spawn_blocking(move || {
            entered_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("failed clone must enter cleanup phase");
        })
        .await
        .expect("join entered_rx");

        // 失败清理期间调用 cancel_clone 绝不能返回 accepted=true，必须立即返回 already_terminal=true
        let cancel_during_fail = cancel_clone(CloneCancelRequest {
            operation_id: op_id.clone(),
        })
        .await
        .expect("cancel_clone during failed cleanup must not deadlock");
        assert!(!cancel_during_fail.accepted);
        assert!(cancel_during_fail.already_terminal);

        release_tx.send(()).expect("release failed cleanup barrier");
        let clone_resp = clone_task
            .await
            .expect("join failed clone task")
            .expect("failed clone returns structured Failed response");
        assert_eq!(clone_resp.terminal_kind, CloneTerminalKind::Failed);
        assert_eq!(clone_resp.cleanup_status, CloneCleanupStatus::Cleaned);

        let captured = lock_std_mutex(&frames).clone();
        assert_eq!(
            assert_clone_stream_invariants(&captured, &op_id),
            CloneTerminalKind::Failed
        );

        // 终态后再次取消幂等返回 Failed 的清理结果
        let post_cancel = cancel_clone(CloneCancelRequest {
            operation_id: op_id,
        })
        .await
        .expect("post-terminal cancel_clone");
        assert!(!post_cancel.accepted);
        assert!(post_cancel.already_terminal);
        assert_eq!(post_cancel.cleanup_status, CloneCleanupStatus::Cleaned);
    });
}

#[test]
fn clone_delivery_rejects_staging_repo_replacement_drift() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-writer-r2-p123-remote");
        let decoy_repo = TempGitRepo::new("turret-writer-r2-p123-decoy", true);
        decoy_repo.write_file("DECOY.txt", b"unrelated decoy repository\n");
        decoy_repo.git_ok(&["add", "DECOY.txt"]);
        decoy_repo.git_ok(&["commit", "-m", "feat: decoy commit"]);

        let dest_root = ExclusiveTempDir::new_or_panic("turret-writer-r2-p123-dest");
        let manager = remote.new_isolated_manager(dest_root.path().join("app-data"));
        let target_dir = dest_root.path().join("p123-delivered-target");
        let decoy_src = decoy_repo.path().to_path_buf();
        let swapped_aside = dest_root.path().join("original-verified-aside");

        let resp = clone_repo_internal(
            &manager,
            CloneRepoRequest {
                remote_url: remote.file_url(),
                target_path: target_dir.to_string_lossy().into_owned(),
                branch: Some("main".to_string()),
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p123-drift".to_string(),
            },
            |_frame| {},
            CloneInternalOptions {
                env_state: Some(remote.env_state.clone()),
                // 在 Verifying 冻结 VerifiedCloneArtifactIdentity 之后、交付 rename 之前，
                // 将暂存仓库替换为另一普通 Git 仓库
                before_deliver_staging_hook: Some(Box::new(move |staging_dir, _target| {
                    let repo_in_staging = staging_dir.join("repo");
                    fs::rename(&repo_in_staging, &swapped_aside)
                        .expect("move verified staging repo aside");
                    fs::rename(&decoy_src, &repo_in_staging)
                        .expect("swap unrelated decoy repo into staging");
                })),
                ..CloneInternalOptions::default()
            },
        )
        .await
        .expect("drifted clone delivery must return structured Failed response");

        assert_eq!(resp.terminal_kind, CloneTerminalKind::Failed);
        assert!(resp.repo_id.is_none());
        assert!(
            !target_dir.exists(),
            "drifted decoy repo must never be delivered"
        );
        assert!(manager.list_open_repo_ids().is_empty());
        // 暂存目录已被替换为外来仓库，清理必须保留现场并返回 RetainedUncertain
        assert_eq!(resp.cleanup_status, CloneCleanupStatus::RetainedUncertain);
        let retained_dir = PathBuf::from(
            resp.retained_temp_path
                .expect("swapped decoy repo must be retained with path"),
        );
        assert_eq!(
            fs::read(retained_dir.join("repo").join("DECOY.txt"))
                .expect("decoy repo file must survive untouched"),
            b"unrelated decoy repository\n"
        );
    });
}

#[test]
fn clone_terminal_cache_reused_operation_id_not_evicted_by_stale_fifo() {
    let mut reg = CloneRegistryState::default();
    let reused_id = "op-r2-p204-reused";

    // 第 1 代终态进入队头
    reg.record_terminal(
        reused_id,
        1,
        CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::Cleaned,
            retained_temp_path: None,
        },
    );

    // 填充其余 511 个不同 operation_id 填满 512 上限
    for idx in 1..MAX_BOUNDED_CLONE_TERMINAL_RECORDS {
        reg.record_terminal(
            &format!("op-r2-p204-fill-{idx}"),
            (idx as u64) + 1,
            CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::Cleaned,
                retained_temp_path: None,
            },
        );
    }
    assert_eq!(
        reg.terminal_records.len(),
        MAX_BOUNDED_CLONE_TERMINAL_RECORDS
    );

    // 复用同一 operation_id 记录第 2 代新终态：旧 FIFO 队头必须被同步移除，新终态移至队尾
    reg.record_terminal(
        reused_id,
        2,
        CloneTerminalOutcome {
            cleanup_status: CloneCleanupStatus::RetainedUncertain,
            retained_temp_path: Some("/tmp/gen2-retained".to_string()),
        },
    );
    assert_eq!(reg.terminal_order.len(), MAX_BOUNDED_CLONE_TERMINAL_RECORDS);

    // 再插入 2 条新记录触发两次队头淘汰：应淘汰 fill-1 / fill-2，绝不可提前淘汰刚更新的 reused_id
    for extra in 0..2u64 {
        reg.record_terminal(
            &format!("op-r2-p204-extra-{extra}"),
            10_000 + extra,
            CloneTerminalOutcome {
                cleanup_status: CloneCleanupStatus::Cleaned,
                retained_temp_path: None,
            },
        );
    }

    assert_eq!(
        reg.terminal_records.len(),
        MAX_BOUNDED_CLONE_TERMINAL_RECORDS
    );
    assert_eq!(reg.terminal_order.len(), MAX_BOUNDED_CLONE_TERMINAL_RECORDS);
    let retained = reg
        .terminal_records
        .get(reused_id)
        .expect("reused operation_id gen-2 terminal record must NOT be evicted by stale FIFO");
    assert_eq!(retained.generation, 2);
    assert_eq!(
        retained.outcome.cleanup_status,
        CloneCleanupStatus::RetainedUncertain
    );
    assert_eq!(
        retained.outcome.retained_temp_path.as_deref(),
        Some("/tmp/gen2-retained")
    );
    assert!(!reg.terminal_records.contains_key("op-r2-p204-fill-1"));
    assert!(!reg.terminal_records.contains_key("op-r2-p204-fill-2"));
}

#[test]
fn clone_stderr_incremental_consumer_bounds_memory_and_preserves_diagnostic_tail() {
    let frames = Arc::new(StdMutex::new(Vec::<CloneStreamFrame>::new()));
    let frames_cb = Arc::clone(&frames);
    let emitter = Arc::new(CloneFrameEmitter::new(
        "op-r2-p208-stream".to_string(),
        move |frame| lock_std_mutex(&frames_cb).push(frame),
    ));
    let closed = Arc::new(AtomicBool::new(false));
    let mut consumer = CloneStderrIncrementalConsumer::new(
        Arc::clone(&emitter),
        Arc::clone(&closed),
        MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
    );

    // 1. 正常增量进度帧
    consumer.push_bytes(b"remote: Counting objects:  50% (10/20)\r");

    // 2. 注入超过 512 KiB 的连续重复进度输出，验证诊断尾部内存严格不超 64 KiB
    let repeated_chunk = b"Receiving objects:  42% (42/100), 1.00 MiB | 500.00 KiB/s\r".repeat(64);
    for _ in 0..160 {
        consumer.push_bytes(&repeated_chunk);
        assert!(
            consumer.diagnostic_tail.len() <= MAX_CLONE_DIAGNOSTIC_TAIL_BYTES,
            "diagnostic tail exceeded 64 KiB bound: {}",
            consumer.diagnostic_tail.len()
        );
    }
    assert!(consumer.diagnostic_tail.is_truncated());
    assert!(consumer.diagnostic_tail.total_bytes_seen() > 512 * 1024);

    // 3. 注入超过 16 KiB 无换行符的超长垃圾分片，随后以换行恢复正常进度解析
    let oversized_unbroken = vec![b'X'; MAX_CLONE_UNBROKEN_PROGRESS_LINE_BYTES + 8192];
    for piece in oversized_unbroken.chunks(4096) {
        consumer.push_bytes(piece);
    }
    consumer.push_bytes(b"\nResolving deltas: 100% (10/10), done.\n");

    // 4. 末尾关键诊断错误行必须完整保留在有界诊断尾部中
    let fatal_tail = b"fatal: Authentication failed for 'https://example.com/org/private.git/'\n";
    consumer.push_bytes(fatal_tail);

    let final_tail = consumer.finish_and_take_tail();
    assert!(final_tail.len() <= MAX_CLONE_DIAGNOSTIC_TAIL_BYTES);
    let tail_text = String::from_utf8_lossy(&final_tail);
    assert!(
        tail_text.contains("fatal: Authentication failed"),
        "diagnostic tail must preserve trailing error message, got len={}",
        final_tail.len()
    );

    let captured = lock_std_mutex(&frames).clone();
    assert!(
        captured.iter().any(|f| matches!(
            f,
            CloneStreamFrame::Progress {
                phase: ClonePhase::Counting,
                percent: Some(50),
                ..
            }
        )),
        "expected Counting 50% progress frame"
    );
    assert!(
        captured.iter().any(|f| matches!(
            f,
            CloneStreamFrame::Progress {
                phase: ClonePhase::Resolving,
                percent: Some(100),
                ..
            }
        )),
        "expected Resolving 100% progress frame after oversized unbroken line recovery"
    );
}

// ========================================================================
// M1.1 波次 11B R2 同步回归单元测试（R1-P0-01 / P1-05 / P1-06 / P1-08 / P1-09 / P1-10 / P1-11 / P2-06）
// ========================================================================

/// 构造完全隔离宿主 gitconfig 的环境变量，用于单元测试内 `*_with_env` 同步调用
fn build_unit_sync_isolated_envs(root: &Path) -> Vec<(OsString, OsString)> {
    let home_dir = root.join("unit-sync-home");
    let xdg_dir = root.join("unit-sync-xdg");
    let global_cfg = root.join("unit-sync-global.gitconfig");
    let system_cfg = root.join("unit-sync-system.gitconfig");
    fs::create_dir_all(&home_dir).expect("create unit sync home");
    fs::create_dir_all(&xdg_dir).expect("create unit sync xdg");
    if !global_cfg.exists() {
        fs::write(&global_cfg, b"").expect("create unit sync global gitconfig");
    }
    if !system_cfg.exists() {
        fs::write(&system_cfg, b"").expect("create unit sync system gitconfig");
    }
    vec![
        (OsString::from("HOME"), home_dir.clone().into_os_string()),
        (OsString::from("USERPROFILE"), home_dir.into_os_string()),
        (OsString::from("XDG_CONFIG_HOME"), xdg_dir.into_os_string()),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            global_cfg.into_os_string(),
        ),
        (
            OsString::from("GIT_CONFIG_SYSTEM"),
            system_cfg.into_os_string(),
        ),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
    ]
}

/// 在指定目录执行完全隔离的测试 Git CLI 命令并返回去空白 stdout（复用 `build_isolated_test_git_cmd` 确保 Windows `CREATE_NO_WINDOW`，NARROW-P1-07）
fn run_unit_isolated_git(
    env_state: &EnvFixState,
    isolation_root: &Path,
    cwd: &Path,
    args: &[&str],
) -> String {
    let mut extra_envs = build_unit_sync_isolated_envs(isolation_root);
    extra_envs.extend([
        (
            OsString::from("GIT_AUTHOR_NAME"),
            OsString::from("Turret Sync Test"),
        ),
        (
            OsString::from("GIT_AUTHOR_EMAIL"),
            OsString::from("sync@turret.local"),
        ),
        (
            OsString::from("GIT_AUTHOR_DATE"),
            OsString::from("1700000100 +0000"),
        ),
        (
            OsString::from("GIT_COMMITTER_NAME"),
            OsString::from("Turret Sync Test"),
        ),
        (
            OsString::from("GIT_COMMITTER_EMAIL"),
            OsString::from("sync@turret.local"),
        ),
        (
            OsString::from("GIT_COMMITTER_DATE"),
            OsString::from("1700000100 +0000"),
        ),
    ]);
    let mut cmd = build_isolated_test_git_cmd(env_state, cwd, args, &extra_envs);
    let out = cmd.output().expect("run isolated unit git");
    assert!(
        out.status.success(),
        "isolated unit git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        cwd.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn r1_p0_01_push_refspec_and_args_use_full_refs_and_disable_mirror_without_force() {
    let (refspec, dst_ref) =
        build_safe_push_refspec("+main", "+main").expect("+main branch must build full refspec");
    assert_eq!(refspec, "refs/heads/+main:refs/heads/+main");
    assert_eq!(dst_ref, "refs/heads/+main");
    assert!(!refspec.starts_with('+'));
    assert_eq!(refspec.matches(':').count(), 1);

    let (args, expected_dst) = build_safe_push_git_args("origin", "+main", "+main", true)
        .expect("build safe push args for +main");
    let arg_strs: Vec<String> = args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(expected_dst, "refs/heads/+main");
    assert_eq!(
        arg_strs,
        vec![
            "-c",
            "remote.origin.mirror=false",
            "push",
            "--porcelain",
            "--progress",
            "--set-upstream",
            "--",
            "origin",
            "refs/heads/+main:refs/heads/+main",
        ]
    );
    for forbidden in [
        "--force",
        "-f",
        "--force-with-lease",
        "--mirror",
        "--all",
        "--no-verify",
    ] {
        assert!(
            !arg_strs.iter().any(|a| a == forbidden),
            "safe push args must never include {forbidden}"
        );
    }

    // 非法源/目标分支或含 ':' 映射一律拒绝
    for bad in [
        "main:other",
        ":main",
        "refs/heads/main",
        "-evil",
        "HEAD",
        "@",
        "feat..bad",
    ] {
        assert_eq!(
            build_safe_push_refspec(bad, "main")
                .expect_err("invalid src branch must fail")
                .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            build_safe_push_refspec("main", bad)
                .expect_err("invalid dst branch must fail")
                .code,
            AppErrorCode::InvalidInput
        );
    }
}

#[test]
fn r1_p0_01_publish_and_push_with_plus_branch_and_mirror_config_never_overwrite_main() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-r1-p001-bare");
        let work = ExclusiveTempDir::new_or_panic("turret-r1-p001-work");
        let peer_dir = work.path().join("peer");
        let local_dir = work.path().join("local");
        let remote_url = remote.file_url();

        let local_dir_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();
        let peer_dir_arg = path_for_git_env(&peer_dir).to_string_lossy().into_owned();

        // 1. 克隆 local 与 peer，两方各自推进 main 制造远端 main 分叉
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            work.path(),
            &["clone", &remote_url, &local_dir_arg],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            work.path(),
            &["clone", &remote_url, &peer_dir_arg],
        );

        fs::write(peer_dir.join("remote_main.txt"), b"remote diverged\n").expect("write peer file");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &peer_dir,
            &["add", "remote_main.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &peer_dir,
            &["commit", "-m", "feat: peer advance main"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &peer_dir,
            &["push", "origin", "main"],
        );
        let remote_main_oid = run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &remote.bare_dir,
            &["rev-parse", "refs/heads/main"],
        );

        // 本地 main 也产生分叉提交
        fs::write(local_dir.join("local_main.txt"), b"local diverged main\n")
            .expect("write local main file");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "local_main.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "feat: local diverged main"],
        );

        // 在本地新建并检出合法分支 `+main`，并额外注入危险的 force push/mirror 配置
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["checkout", "-b", "+main"],
        );
        fs::write(local_dir.join("plus_main.txt"), b"commit on +main\n")
            .expect("write plus_main file");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "plus_main.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "feat: commit on +main"],
        );
        let plus_main_oid = run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["rev-parse", "HEAD"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &[
                "config",
                "--local",
                "remote.origin.push",
                "+refs/heads/*:refs/heads/*",
            ],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["config", "--local", "remote.origin.mirror", "true"],
        );

        let manager = remote.new_isolated_manager(work.path().join("app-data"));
        let (handle, snap_0) = manager
            .open_repo_handle(&local_dir, None)
            .await
            .expect("open local repo on +main");
        let envs = build_unit_sync_isolated_envs(work.path());

        // 2. 默认 Publish（publish=true, branch_name=None）必须推到 refs/heads/+main 且绝不覆盖远端 refs/heads/main
        let pub_resp = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: None,
                branch_name: None,
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-unit-r1-p001-publish-plus".to_string(),
                expected_state_version: snap_0.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect("publish from +main with full refspec must succeed");

        assert!(!pub_resp.rejected_non_fast_forward);
        assert!(!pub_resp.refresh_failed);
        assert_eq!(
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &remote.bare_dir,
                &["rev-parse", "refs/heads/+main"],
            ),
            plus_main_oid,
            "remote refs/heads/+main must point to local +main commit"
        );
        assert_eq!(
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &remote.bare_dir,
                &["rev-parse", "refs/heads/main"],
            ),
            remote_main_oid,
            "remote refs/heads/main MUST NOT be force-overwritten by publishing +main"
        );

        // 3. 切回分叉的本地 main，在仍配置 remote.origin.push=+refs/heads/* 与 mirror=true 下普通 Push：
        //    绝不强推或镜像覆盖，必须结构化识别为非快进拒推并保持远端 main 与 +main 不变
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["checkout", "main"],
        );
        let snap_main = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh after checkout main");
        let push_main_resp = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-unit-r1-p001-push-main-mirror-blocked".to_string(),
                expected_state_version: snap_main.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect("diverged normal push must return structured NFF response");

        assert!(push_main_resp.rejected_non_fast_forward);
        assert_eq!(
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &remote.bare_dir,
                &["rev-parse", "refs/heads/main"],
            ),
            remote_main_oid
        );
        assert_eq!(
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &remote.bare_dir,
                &["rev-parse", "refs/heads/+main"],
            ),
            plus_main_oid
        );

        // 4. 传入不存在的 `+nonexistent` 本地分支时必须立即返回 InvalidInput
        let missing_err = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("+nonexistent".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-unit-r1-p001-missing-plus-branch".to_string(),
                expected_state_version: push_main_resp.snapshot.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect_err("nonexistent +branch must be rejected");
        assert_eq!(missing_err.code, AppErrorCode::InvalidInput);
    });
}

#[test]
fn r1_p1_05_push_remote_resolution_respects_priority_and_rejects_ambiguous_multi_remotes() {
    // 1. 纯决策优先级：branch.<name>.pushRemote > remote.pushDefault > branch.<name>.remote > origin > 唯一远端 > 多远端报错
    assert_eq!(
        select_push_remote(&PushRemoteResolutionInputs {
            branch_push_remote: Some("personal-fork".to_string()),
            remote_push_default: Some("team-fork".to_string()),
            branch_remote: Some("upstream".to_string()),
            configured_remotes: vec!["origin".to_string(), "upstream".to_string()],
        })
        .expect("branch.pushRemote takes highest priority"),
        "personal-fork"
    );
    assert_eq!(
        select_push_remote(&PushRemoteResolutionInputs {
            branch_push_remote: None,
            remote_push_default: Some("fork".to_string()),
            branch_remote: Some("upstream".to_string()),
            configured_remotes: vec!["upstream".to_string(), "fork".to_string()],
        })
        .expect("remote.pushDefault beats branch.remote in fork workflow"),
        "fork"
    );
    assert_eq!(
        select_push_remote(&PushRemoteResolutionInputs {
            branch_push_remote: None,
            remote_push_default: None,
            branch_remote: Some("upstream".to_string()),
            configured_remotes: vec!["origin".to_string(), "upstream".to_string()],
        })
        .expect("branch.remote beats origin fallback"),
        "upstream"
    );
    let dot_err = select_push_remote(&PushRemoteResolutionInputs {
        branch_push_remote: None,
        remote_push_default: None,
        branch_remote: Some(".".to_string()),
        configured_remotes: vec!["upstream".to_string(), "origin".to_string()],
    })
    .expect_err("dot branch.remote must be explicitly rejected rather than falling back to origin");
    assert_eq!(dot_err.code, AppErrorCode::InvalidInput);
    assert_eq!(
        dot_err
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("local_dot_push_remote")
    );
    assert_eq!(
        select_push_remote(&PushRemoteResolutionInputs {
            branch_push_remote: Some("fork".to_string()),
            remote_push_default: None,
            branch_remote: Some(".".to_string()),
            configured_remotes: vec!["origin".to_string(), "fork".to_string()],
        })
        .expect("explicit branch.pushRemote still overrides dot branch.remote"),
        "fork"
    );
    assert_eq!(
        select_push_remote(&PushRemoteResolutionInputs {
            branch_push_remote: None,
            remote_push_default: None,
            branch_remote: None,
            configured_remotes: vec!["sole-remote".to_string()],
        })
        .expect("single configured remote is unambiguous"),
        "sole-remote"
    );
    let ambiguous_err = select_push_remote(&PushRemoteResolutionInputs {
        branch_push_remote: None,
        remote_push_default: None,
        branch_remote: None,
        configured_remotes: vec!["alpha-upstream".to_string(), "my-fork".to_string()],
    })
    .expect_err(
        "ambiguous multi-remote without pushRemote/pushDefault/branch.remote/origin must fail",
    );
    assert_eq!(ambiguous_err.code, AppErrorCode::InvalidInput);
    assert_eq!(
        select_push_remote(&PushRemoteResolutionInputs::default())
            .expect_err("zero remotes must fail")
            .code,
        AppErrorCode::InvalidInput
    );

    // 2. 真实 fork 工作流：upstream + fork 双远端且 remote.pushDefault=fork，Publish 必须推往 fork 而非 upstream
    let rt = build_test_rt();
    rt.block_on(async {
        let upstream = TempBareRemote::new("turret-r1-p105-upstream");
        let fork = TempBareRemote::new("turret-r1-p105-fork");
        let work = ExclusiveTempDir::new_or_panic("turret-r1-p105-work");
        let local_dir = work.path().join("local");
        let upstream_url = upstream.file_url();
        let fork_url = fork.file_url();

        let local_dir_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();

        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            work.path(),
            &[
                "clone",
                "--origin",
                "upstream",
                &upstream_url,
                &local_dir_arg,
            ],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["remote", "add", "fork", &fork_url],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["checkout", "-b", "feat/fork-publish"],
        );
        fs::write(local_dir.join("fork_change.txt"), b"fork payload\n").expect("write fork change");
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["add", "fork_change.txt"],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "feat: fork branch commit"],
        );

        let manager = upstream.new_isolated_manager(work.path().join("app-data"));
        let (handle, snap_0) = manager
            .open_repo_handle(&local_dir, None)
            .await
            .expect("open fork workflow repo");
        let envs = build_unit_sync_isolated_envs(work.path());

        // 未配置 pushDefault 且无 origin、多远端（upstream/fork）时，未指定 remote_name 必须报错要求显式选择
        let ambig_resp_err = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: None,
                branch_name: None,
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-unit-r1-p105-ambiguous".to_string(),
                expected_state_version: snap_0.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect_err("ambiguous fork+upstream without pushDefault must require explicit remote");
        assert_eq!(ambig_resp_err.code, AppErrorCode::InvalidInput);

        // 设置 remote.pushDefault = fork 后再次 Publish：必须推到 fork 而绝不污染 upstream
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["config", "--local", "remote.pushDefault", "fork"],
        );
        let snap_1 = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh snapshot after setting pushDefault");
        let pub_fork = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: None,
                branch_name: None,
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-unit-r1-p105-pushdefault".to_string(),
                expected_state_version: snap_1.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect("publish with remote.pushDefault=fork must succeed");
        assert!(!pub_fork.rejected_non_fast_forward);

        // 验证 fork 已创建分支而 upstream 未被推送
        let fork_head = run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &fork.bare_dir,
            &["rev-parse", "refs/heads/feat/fork-publish"],
        );
        assert_eq!(
            Some(fork_head.as_str()),
            pub_fork.snapshot.head_oid.as_deref()
        );
        let mut upstream_cmd =
            std::process::Command::new(upstream.env_state.resolve_git_program(None));
        platform::strip_inherited_git_env(&mut upstream_cmd);
        for (k, v) in build_unit_sync_isolated_envs(work.path()) {
            upstream_cmd.env(k, v);
        }
        let upstream_check = upstream_cmd
            .current_dir(&upstream.bare_dir)
            .args([
                "show-ref",
                "--verify",
                "--quiet",
                "refs/heads/feat/fork-publish",
            ])
            .status()
            .expect("check upstream bare ref");
        assert!(
            !upstream_check.success(),
            "upstream remote must NOT receive branch when remote.pushDefault=fork"
        );
    });
}

#[test]
fn r1_p1_06_pull_rejects_refspec_write_syntax_and_passes_full_source_ref() {
    let valid_args = build_safe_pull_git_args(Some("origin"), Some("main"), PullStrategy::Merge)
        .expect("valid pull args");
    let valid_strs: Vec<String> = valid_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        valid_strs,
        vec![
            "pull",
            "--no-rebase",
            "--no-edit",
            "--progress",
            "--",
            "origin",
            "refs/heads/main",
        ]
    );

    for bad_refspec in [
        "main:refs/heads/victim",
        "main:victim",
        ":victim",
        "+main",
        "+main:refs/heads/main",
        "refs/heads/main",
        "-evil",
    ] {
        assert_eq!(
            build_safe_pull_git_args(Some("origin"), Some(bad_refspec), PullStrategy::Rebase)
                .expect_err("pull refspec write syntax must be rejected")
                .code,
            AppErrorCode::InvalidInput
        );
    }

    // 端到端校验：调用 pull_remote_with_env 传入 `main:refs/heads/victim` 必须被拒绝且 victim 分支不被改写
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-r1-p106-bare");
        let work = ExclusiveTempDir::new_or_panic("turret-r1-p106-work");
        let local_dir = work.path().join("local");
        let local_dir_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            work.path(),
            &["clone", &remote.file_url(), &local_dir_arg],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["branch", "victim", "HEAD~1"],
        );
        let victim_before = run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["rev-parse", "refs/heads/victim"],
        );

        let manager = remote.new_isolated_manager(work.path().join("app-data"));
        let (handle, snap) = manager
            .open_repo_handle(&local_dir, None)
            .await
            .expect("open pull boundary repo");
        let envs = build_unit_sync_isolated_envs(work.path());

        let err = pull_remote_with_env(
            &handle,
            PullRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main:refs/heads/victim".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-unit-r1-p106-refspec".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect_err("pull with src:dst refspec must fail");
        assert_eq!(err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_dir,
                &["rev-parse", "refs/heads/victim"],
            ),
            victim_before,
            "victim branch must remain untouched"
        );
    });
}

#[test]
fn r1_p1_08_and_p1_11_sync_registry_enforces_finalizing_session_isolation_and_terminal_consistency()
{
    let rt = build_test_rt();
    rt.block_on(async {
            // 1. R1-P1-11：同一 repo_id 下两个不同 session_generation，仅旧会话代次被取消，新会话毫发无伤
            let op_old = "op-unit-r1-p111-old-session";
            let op_new = "op-unit-r1-p111-new-session";
            let (mut guard_old, token_old, pre_old) =
                SyncSessionRegistrationGuard::register(op_old, "repo-shared-id", 101, None)
                    .expect("register old session sync");
            let (mut guard_new, token_new, pre_new) =
                SyncSessionRegistrationGuard::register(op_new, "repo-shared-id", 102, None)
                    .expect("register new session sync");
            assert!(!pre_old && !pre_new);

            let cancelled_count = signal_cancel_syncs_for_repo_session("repo-shared-id", 101);
            assert_eq!(cancelled_count, 1);
            assert!(token_old.is_cancelled());
            assert!(
                !token_new.is_cancelled(),
                "closing old session generation 101 must NOT cancel new session generation 102"
            );

            // 2. R1-P1-08：进入 Finalizing 后，原子取消入口返回 AlreadyFinalizing 且不触发取消，cancel_sync 返回 Ok(false)
            let finalizer_new = guard_new.finalizer();
            finalizer_new.mark_finalizing();
            assert_eq!(
                signal_cancel_sync_atomic(op_new, Some("repo-shared-id"), false)
                    .expect("atomic cancel check in Finalizing"),
                SyncCancelSignalOutcome::AlreadyFinalizing
            );
            assert!(!token_new.is_cancelled());
            assert_eq!(
                signal_cancel_syncs_for_repo_session("repo-shared-id", 102),
                0,
                "Finalizing sync must not be cancelled by session teardown"
            );
            assert!(
                !cancel_sync(op_new).await.expect("cancel_sync in Finalizing"),
                "cancel_sync must return false once session entered Finalizing"
            );

            // 3. R1-P1-08：返回值与终态帧一致——即使 token 已取消，若最终裁定错误是 StaleState 也必须发射 Failed 而非 Cancelled
            let frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);
            let emitter = SyncFrameEmitter::new(op_old.to_string(), move |frame| {
                lock_std_mutex(&frames_cb).push(frame);
            });
            let stale_err = finalize_sync_error(
                AppError::stale_state("stale version", Some(op_old.to_string()), Some(3), Some(1)),
                &emitter,
                &mut guard_old,
            );
            assert_eq!(stale_err.code, AppErrorCode::StaleState);
            let captured = lock_std_mutex(&frames).clone();
            assert!(
                matches!(
                    captured.last(),
                    Some(SyncStreamFrame::Failed { error, .. }) if error.code == AppErrorCode::StaleState
                ),
                "StaleState error must emit Failed terminal frame, never Cancelled: {captured:?}"
            );

            guard_new.finish(SyncTerminalOutcome::Completed);

            // 4. 提前取消登记与清除
            let early_op = "op-unit-r1-p108-early-clear";
            assert_eq!(
                signal_cancel_sync_atomic(early_op, None, true).expect("record early cancel"),
                SyncCancelSignalOutcome::NotFound
            );
            clear_early_sync_cancel(early_op);
            let (mut guard_after_clear, token_after_clear, pre_after_clear) =
                SyncSessionRegistrationGuard::register(early_op, "repo-shared-id", 103, None)
                    .expect("register after clear_early_sync_cancel");
            assert!(!pre_after_clear && !token_after_clear.is_cancelled());
            guard_after_clear.finish(SyncTerminalOutcome::Completed);
        });
}

#[test]
fn r1_p1_09_sync_error_classification_never_masks_unconfirmed_process_tree_exit() {
    let dummy_git_dir = Path::new("/tmp/dummy-git-dir");

    // 1. 取消期间发生 TerminationFailed：绝不可被 Cancelled 掩盖
    let cancelled_term_failed = SyncGitExecOutcome {
        output: CommandOutput {
            status_code: None,
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: true,
            timed_out: false,
            stream_drain_timed_out: false,
        },
        spawned: true,
        root_succeeded: false,
        cleanup_outcome: SyncProcessCleanupOutcome::TerminationFailed("killpg EPERM".to_string()),
        stdout_truncated: false,
        stdout_stream_incomplete: false,
    };
    let err_1 = classify_sync_error(
        &cancelled_term_failed,
        dummy_git_dir,
        "op-p109-1",
        "git fetch",
    );
    assert_eq!(err_1.code, AppErrorCode::IoError);
    let details_1 = err_1
        .details
        .as_ref()
        .expect("unconfirmed error must include details");
    assert_eq!(
        details_1["reason"],
        serde_json::json!("process_exit_unconfirmed")
    );
    assert_eq!(
        details_1["terminationState"],
        serde_json::json!("TerminationFailed")
    );
    assert_eq!(details_1["cancelled"], serde_json::json!(true));

    // 2. 超时期间发生 ExitUnconfirmed：绝不可被超时 GitCliFailed 掩盖
    let timed_out_unconfirmed = SyncGitExecOutcome {
        output: CommandOutput {
            status_code: None,
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: false,
            timed_out: true,
            stream_drain_timed_out: false,
        },
        spawned: true,
        root_succeeded: false,
        cleanup_outcome: SyncProcessCleanupOutcome::ExitUnconfirmed(
            "descendant pid 9999 remained alive".to_string(),
        ),
        stdout_truncated: false,
        stdout_stream_incomplete: false,
    };
    let err_2 = classify_sync_error(
        &timed_out_unconfirmed,
        dummy_git_dir,
        "op-p109-2",
        "git push",
    );
    assert_eq!(err_2.code, AppErrorCode::IoError);
    let details_2 = err_2.details.as_ref().expect("details present");
    assert_eq!(
        details_2["terminationState"],
        serde_json::json!("ExitUnconfirmed")
    );
    assert_eq!(details_2["timedOut"], serde_json::json!(true));

    // 3. 根进程正常退出但二次清理失败：绝不可静默丢弃并按成功结算
    let normal_exit_unconfirmed = SyncGitExecOutcome {
        output: CommandOutput {
            status_code: Some(0),
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: false,
            timed_out: false,
            stream_drain_timed_out: false,
        },
        spawned: true,
        root_succeeded: true,
        cleanup_outcome: SyncProcessCleanupOutcome::ExitUnconfirmed(
            "detached helper still alive after root exit".to_string(),
        ),
        stdout_truncated: false,
        stdout_stream_incomplete: false,
    };
    let err_3 = classify_sync_error(
        &normal_exit_unconfirmed,
        dummy_git_dir,
        "op-p109-3",
        "git pull",
    );
    assert_eq!(err_3.code, AppErrorCode::IoError);
    assert_eq!(
        err_3.details.as_ref().expect("details")["rootSucceeded"],
        serde_json::json!(true)
    );
}

#[test]
fn r1_p1_10_sync_response_assembly_aligns_versions_and_reports_refresh_failure_without_faking_write_error(
) {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-r1-p110-assembly", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-r1-p110-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo for assembly test");

        // 1. 写入成功但写后重扫失败 -> 返回成功响应 + refresh_failed=true + 同版本 Completed 帧
        let frames_err = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let frames_err_cb = Arc::clone(&frames_err);
        let emitter_err = SyncFrameEmitter::new("op-p110-refresh-fail".to_string(), move |f| {
            lock_std_mutex(&frames_err_cb).push(f);
        });
        let session_token = handle.session_token();
        let (resp_err, aligned_err_snap) = assemble_sync_response_in_write_lock(
            &handle,
            &session_token,
            "op-p110-refresh-fail".to_string(),
            snap.clone(),
            Some(AppError::io_error("post-write disk rescan failed")),
            false,
            false,
            "push ok".to_string(),
            &emitter_err,
        )
        .await
        .expect("refresh failure on active session must preserve write success");
        assert!(resp_err.refresh_failed);
        assert!(resp_err
            .refresh_error
            .as_deref()
            .unwrap_or("")
            .contains("post-write disk rescan failed"));
        assert_eq!(
            resp_err.snapshot.state_version,
            aligned_err_snap.state_version
        );
        assert_eq!(resp_err.refs.state_version, resp_err.snapshot.state_version);
        let cap_err = lock_std_mutex(&frames_err).clone();
        assert!(matches!(
            cap_err.last(),
            Some(SyncStreamFrame::Completed { state_version, .. })
                if *state_version == resp_err.snapshot.state_version
        ));

        // 2. 正常路径 -> snapshot / refs / Completed 三者版本号严格一致且 refresh_failed=false
        let frames_ok = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
        let frames_ok_cb = Arc::clone(&frames_ok);
        let emitter_ok = SyncFrameEmitter::new("op-p110-refresh-ok".to_string(), move |f| {
            lock_std_mutex(&frames_ok_cb).push(f);
        });
        let (resp_ok, aligned_ok_snap) = assemble_sync_response_in_write_lock(
            &handle,
            &session_token,
            "op-p110-refresh-ok".to_string(),
            snap,
            None,
            false,
            false,
            String::new(),
            &emitter_ok,
        )
        .await
        .expect("normal sync assembly on active session must succeed");
        assert!(!resp_ok.refresh_failed);
        assert!(resp_ok.refresh_error.is_none());
        assert_eq!(
            resp_ok.snapshot.state_version,
            aligned_ok_snap.state_version
        );
        assert_eq!(resp_ok.refs.state_version, resp_ok.snapshot.state_version);
        let cap_ok = lock_std_mutex(&frames_ok).clone();
        assert!(matches!(
            cap_ok.last(),
            Some(SyncStreamFrame::Completed { state_version, .. })
                if *state_version == resp_ok.snapshot.state_version
        ));
    });
}

#[test]
fn r1_p2_06_push_porcelain_parser_strictly_distinguishes_nff_from_hooks_and_other_rejections() {
    // 1. 正例：目标引用匹配且为 [rejected] (non-fast-forward) 或 (fetch first)
    let nff_out = "To file:///tmp/origin.git\n!\trefs/heads/main:refs/heads/main\t[rejected] (non-fast-forward)\nDone\n";
    assert!(parse_push_porcelain_non_fast_forward(
        nff_out,
        "refs/heads/main"
    ));
    let fetch_first_out = "To file:///tmp/origin.git\n!\trefs/heads/feat/x:refs/heads/feat/x\t[rejected] (fetch first)\nDone\n";
    assert!(parse_push_porcelain_non_fast_forward(
        fetch_first_out,
        "refs/heads/feat/x"
    ));

    // 2. 反例：目标引用不匹配、远端 Hook [remote rejected]、自由文本 stderr 或其他拒绝原因一律返回 false
    assert!(!parse_push_porcelain_non_fast_forward(
        nff_out,
        "refs/heads/other"
    ));
    let remote_hook_nff_text = "To file:///tmp/origin.git\n!\trefs/heads/main:refs/heads/main\t[remote rejected] (non-fast-forward)\nDone\n";
    assert!(!parse_push_porcelain_non_fast_forward(
        remote_hook_nff_text,
        "refs/heads/main"
    ));
    let free_text_hook = "error: failed to push some refs: non-fast-forward (fetch first)\n";
    assert!(!parse_push_porcelain_non_fast_forward(
        free_text_hook,
        "refs/heads/main"
    ));
    let stale_info_out = "To file:///tmp/origin.git\n!\trefs/heads/main:refs/heads/main\t[rejected] (stale info)\nDone\n";
    assert!(!parse_push_porcelain_non_fast_forward(
        stale_info_out,
        "refs/heads/main"
    ));

    // 3. 真实隔离裸仓：本地 pre-push hook 故意输出 "non-fast-forward / fetch first" 并 exit 1，
    //    必须被识别为 HookFailed + Failed 终态帧，绝不误判为 rejected_non_fast_forward=true 并错发 Completed
    if !matches!(
        platform::current_platform(),
        PlatformTarget::MacOs | PlatformTarget::Linux
    ) {
        return;
    }
    let rt = build_test_rt();
    rt.block_on(async {
            let remote = TempBareRemote::new("turret-r1-p206-bare");
            let work = ExclusiveTempDir::new_or_panic("turret-r1-p206-work");
            let local_dir = work.path().join("local");
            let local_dir_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                work.path(),
                &["clone", &remote.file_url(), &local_dir_arg],
            );
            fs::write(local_dir.join("hook_nff.txt"), b"trigger hook\n")
                .expect("write trigger file");
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_dir,
                &["add", "hook_nff.txt"],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_dir,
                &["commit", "-m", "feat: commit blocked by pre-push hook"],
            );

            let hook_path = local_dir.join(".git").join("hooks").join("pre-push");
            fs::write(
                &hook_path,
                b"#!/bin/sh\necho \"pre-push hook policy error: non-fast-forward (fetch first)\" >&2\nexit 1\n",
            )
            .expect("write misleading pre-push hook");
            platform::set_executable_permissions(&hook_path).expect("chmod pre-push hook");

            let manager = remote.new_isolated_manager(work.path().join("app-data"));
            let (handle, snap) = manager
                .open_repo_handle(&local_dir, None)
                .await
                .expect("open hook repo");
            let envs = build_unit_sync_isolated_envs(work.path());
            let frames = Arc::new(StdMutex::new(Vec::<SyncStreamFrame>::new()));
            let frames_cb = Arc::clone(&frames);

            let err = push_remote_with_env(
                &handle,
                PushRequest {
                    repo_id: handle.repo_id().to_string(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    set_upstream: false,
                    publish: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-unit-r1-p206-misleading-hook".to_string(),
                    expected_state_version: snap.state_version,
                },
                move |frame| lock_std_mutex(&frames_cb).push(frame),
                &envs,
                None,
            )
            .await
            .expect_err("pre-push hook printing non-fast-forward text must still fail push");
            assert_eq!(err.code, AppErrorCode::HookFailed);
            let captured = lock_std_mutex(&frames).clone();
            assert!(
                matches!(captured.last(), Some(SyncStreamFrame::Failed { .. })),
                "misleading hook failure must emit Failed terminal frame, never Completed: {captured:?}"
            );
        });
}

// ========================================================================
// M1.1（11C.1）分支写操作内联单测：新建、重命名、删除、检出、合并、变基与安全护栏
// ========================================================================

/// 带 `GIT_OPTIONAL_LOCKS=0` 与 Windows `CREATE_NO_WINDOW` 策略的隔离只读 Git 探针（RES-R1-P1-15 / P2-03）
fn git_readonly_probe_stdout(repo: &TempGitRepo, args: &[&str]) -> String {
    let extra_envs = repo.isolated_git_envs();
    let mut cmd = build_isolated_test_git_cmd(&repo.env_state, repo.path(), args, &extra_envs);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let out = cmd.output().expect("run isolated readonly git probe");
    assert!(
        out.status.success(),
        "readonly git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// 带 `GIT_OPTIONAL_LOCKS=0` 与 Windows `CREATE_NO_WINDOW` 策略的隔离只读 Git 探针（指定任意工作目录与隔离配置根，RES-R1-P1-15 / P2-03）
fn git_readonly_probe_in_dir(
    env_state: &EnvFixState,
    config_root: &Path,
    repo_dir: &Path,
    args: &[&str],
) -> String {
    let iso_home = config_root.join("readonly-home");
    let iso_xdg = config_root.join("readonly-xdg");
    let _ = fs::create_dir_all(&iso_home);
    let _ = fs::create_dir_all(&iso_xdg);
    let empty_cfg = config_root.join("readonly-empty.gitconfig");
    if !empty_cfg.exists() {
        fs::write(&empty_cfg, b"").expect("write isolated readonly gitconfig");
    }
    let extra_envs = vec![
        (OsString::from("HOME"), path_for_git_env(&iso_home)),
        (OsString::from("USERPROFILE"), path_for_git_env(&iso_home)),
        (
            OsString::from("XDG_CONFIG_HOME"),
            path_for_git_env(&iso_xdg),
        ),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            path_for_git_env(&empty_cfg),
        ),
        (
            OsString::from("GIT_CONFIG_SYSTEM"),
            path_for_git_env(&empty_cfg),
        ),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (OsString::from("GIT_ATTR_NOSYSTEM"), OsString::from("1")),
    ];
    let mut cmd = build_isolated_test_git_cmd(env_state, repo_dir, args, &extra_envs);
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    let out = cmd
        .output()
        .expect("run isolated readonly git probe in dir");
    assert!(
        out.status.success(),
        "readonly git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
        repo_dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn wave_11c1_branch_create_rename_delete_match_native_git_and_enforce_guards() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-11c1-branch-crud", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-11c1-crud-data");
        let manager = repo.new_isolated_manager(data_dir.path());

        let c1_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.write_file("second.txt", b"second commit\n");
        repo.git_ok(&["add", "second.txt"]);
        repo.git_ok(&["commit", "-m", "feat: second commit on main"]);
        let c2_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open repo for 11C.1 branch CRUD test");

        // 1. 基于默认 HEAD 建分支且不切走 HEAD（checkout_after_create = false）
        let create_stay = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/alpha".to_string(),
                start_point: None,
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-11c1-create-stay".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("branch_create without checkout must succeed");
        assert_eq!(create_stay.operation_id, "op-11c1-create-stay");
        assert_eq!(
            create_stay.snapshot.state_version,
            create_stay.refs.state_version
        );
        assert_eq!(create_stay.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(create_stay.snapshot.head_branch.as_deref(), Some("main"));
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/alpha"]).trim(),
            c2_oid
        );
        assert!(create_stay
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/alpha" && b.target_oid == c2_oid));

        // 2. 基于显式 start_point 建分支并立即检出（checkout_after_create = true）
        let create_checkout = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/from-c1".to_string(),
                start_point: Some(c1_oid.clone()),
                checkout_after_create: true,
                track_upstream: false,
                operation_id: "op-11c1-create-co".to_string(),
                expected_state_version: create_stay.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("branch_create with start_point and checkout must succeed");
        assert_eq!(
            create_checkout.snapshot.state_version,
            create_checkout.refs.state_version
        );
        assert_eq!(create_checkout.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(
            create_checkout.snapshot.head_branch.as_deref(),
            Some("feat/from-c1")
        );
        assert_eq!(
            create_checkout.snapshot.head_oid.as_deref(),
            Some(c1_oid.as_str())
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/feat/from-c1"
        );

        // 3. 拒绝覆盖已有同名分支
        let dup_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/alpha".to_string(),
                start_point: Some(c1_oid.clone()),
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-11c1-create-dup".to_string(),
                expected_state_version: create_checkout.snapshot.state_version,
            },
            None,
        )
        .await
        .expect_err("overwriting existing branch must fail");
        assert_eq!(dup_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/alpha"]).trim(),
            c2_oid
        );

        // 4. 重命名非当前分支（-m）与当前 HEAD 分支，拒绝覆盖已有目标分支与缺失源分支
        let ver_after_dup = handle.latest_snapshot().state_version;
        let rename_other = branch_rename(
            &handle,
            BranchRenameRequest {
                repo_id: handle.repo_id().to_string(),
                old_name: "feat/alpha".to_string(),
                new_name: "feat/beta".to_string(),
                operation_id: "op-11c1-rename-other".to_string(),
                expected_state_version: ver_after_dup,
            },
            None,
        )
        .await
        .expect("rename non-HEAD branch must succeed");
        assert_eq!(
            rename_other.snapshot.state_version,
            rename_other.refs.state_version
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/beta"]).trim(),
            c2_oid
        );
        assert!(!rename_other
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/alpha"));

        let rename_current = branch_rename(
            &handle,
            BranchRenameRequest {
                repo_id: handle.repo_id().to_string(),
                old_name: "feat/from-c1".to_string(),
                new_name: "feat/current-renamed".to_string(),
                operation_id: "op-11c1-rename-current".to_string(),
                expected_state_version: rename_other.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("rename current HEAD branch must succeed");
        assert_eq!(
            rename_current.snapshot.head_branch.as_deref(),
            Some("feat/current-renamed")
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["symbolic-ref", "HEAD"]).trim(),
            "refs/heads/feat/current-renamed"
        );

        let rename_overwrite_err = branch_rename(
            &handle,
            BranchRenameRequest {
                repo_id: handle.repo_id().to_string(),
                old_name: "feat/beta".to_string(),
                new_name: "main".to_string(),
                operation_id: "op-11c1-rename-overwrite".to_string(),
                expected_state_version: rename_current.snapshot.state_version,
            },
            None,
        )
        .await
        .expect_err("rename onto existing branch must be rejected (never -M)");
        assert_eq!(rename_overwrite_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/beta"]).trim(),
            c2_oid
        );

        let rename_missing_err = branch_rename(
            &handle,
            BranchRenameRequest {
                repo_id: handle.repo_id().to_string(),
                old_name: "feat/nonexistent".to_string(),
                new_name: "feat/gamma".to_string(),
                operation_id: "op-11c1-rename-missing".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("rename nonexistent branch must fail");
        assert_eq!(rename_missing_err.code, AppErrorCode::InvalidInput);

        // 5. 在当前分支新增未合并提交，切回 main 后测试：拒删当前 HEAD、-d 拒未合并、-D 强删、-d 删已合并
        repo.write_file("unmerged_only.txt", b"unmerged work\n");
        repo.git_ok(&["add", "unmerged_only.txt"]);
        repo.git_ok(&["commit", "-m", "feat: unmerged commit"]);
        let snap_unmerged = handle.refresh_snapshot(None).await.expect("refresh");

        let back_main = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-back-main".to_string(),
                expected_state_version: snap_unmerged.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout main must succeed");
        assert_eq!(back_main.snapshot.head_branch.as_deref(), Some("main"));

        // 无论 force=false 还是 force=true，均禁止删除当前 HEAD 分支（C-R1-P0-02：force=true 传入合法 expected_oid 继续直达写锁内 HEAD 守卫）
        for (idx, force) in [false, true].into_iter().enumerate() {
            let del_head_err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "main".to_string(),
                    force,
                    expected_oid: force.then(|| c2_oid.clone()),
                    operation_id: format!("op-11c1-del-head-{idx}"),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                None,
            )
            .await
            .expect_err("deleting current HEAD branch must be rejected");
            assert_eq!(del_head_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/main"]).trim(),
                c2_oid
            );
        }

        // force=false（-d）拒绝删除未合并分支
        let del_unmerged_err = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/current-renamed".to_string(),
                force: false,
                expected_oid: None,
                operation_id: "op-11c1-del-unmerged-d".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("branch_delete -d on unmerged branch must fail");
        assert_eq!(del_unmerged_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            handle.latest_snapshot().head_branch.as_deref(),
            Some("main")
        );

        // C-R1-P0-02（唯一授权修正的原错误预期）：force=true 缺少 expectedOid 必须被后端拒绝且原分支引用保持不变
        let unmerged_oid =
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/current-renamed"])
                .trim()
                .to_string();
        let del_forced_no_oid_err = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/current-renamed".to_string(),
                force: true,
                expected_oid: None,
                operation_id: "op-11c1-del-unmerged-force-missing-oid".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("C-R1-P0-02: force delete without expected_oid must be rejected");
        assert_eq!(del_forced_no_oid_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            del_forced_no_oid_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("force_delete_requires_expected_oid")
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/current-renamed"])
                .trim(),
            unmerged_oid
        );

        // 携带完整合法 expectedOid 后，force=true 强删未合并分支成功
        let del_forced = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/current-renamed".to_string(),
                force: true,
                expected_oid: Some(unmerged_oid),
                operation_id: "op-11c1-del-unmerged-force".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect("branch_delete force=true with valid expected_oid on unmerged branch must succeed");
        assert_eq!(
            del_forced.snapshot.state_version,
            del_forced.refs.state_version
        );
        assert!(!del_forced
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/current-renamed"));

        // force=false（-d）删除已合并分支 feat/beta 成功
        let del_merged = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/beta".to_string(),
                force: false,
                expected_oid: None,
                operation_id: "op-11c1-del-merged".to_string(),
                expected_state_version: del_forced.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("branch_delete -d on merged branch must succeed");
        assert!(!del_merged
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/beta"));

        // 6. Unborn 空仓不带 start_point 建分支必须返回 InvalidInput
        let unborn = TempGitRepo::new("turret-11c1-unborn", false);
        let (u_handle, u_snap) = manager
            .open_repo_handle(unborn.path(), None)
            .await
            .expect("open unborn repo");
        let unborn_err = branch_create(
            &u_handle,
            BranchCreateRequest {
                repo_id: u_handle.repo_id().to_string(),
                name: "feat/impossible".to_string(),
                start_point: None,
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-11c1-unborn-create".to_string(),
                expected_state_version: u_snap.state_version,
            },
            None,
        )
        .await
        .expect_err("branch_create at unborn HEAD must fail");
        assert_eq!(unborn_err.code, AppErrorCode::InvalidInput);
    });
}

#[test]
fn wave_11c1_checkout_refs_dirty_worktree_and_browse_intent() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-11c1-checkout-bare");
        let work = ExclusiveTempDir::new_or_panic("turret-11c1-checkout-work");
        let local_dir = work.path().join("local");
        let local_dir_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            work.path(),
            &["clone", &remote.file_url(), &local_dir_arg],
        );
        for cfg in [
            ["config", "--local", "user.name", "Turret Checkout Test"],
            ["config", "--local", "user.email", "checkout@turret.local"],
            ["config", "--local", "core.autocrlf", "false"],
            ["config", "--local", "commit.gpgsign", "false"],
            ["config", "--local", "tag.gpgsign", "false"],
            ["config", "--local", "core.hooksPath", ".git/hooks"],
        ] {
            run_unit_isolated_git(&remote.env_state, work.path(), &local_dir, &cfg);
        }

        let origin_main_oid = git_readonly_probe_in_dir(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["rev-parse", "refs/remotes/origin/main"],
        )
        .trim()
        .to_string();

        // 在本地创建带分歧文件的分支、轻量标签与附注标签
        fs::write(local_dir.join("tracked.txt"), b"main base content\n")
            .expect("write tracked.txt");
        fs::write(local_dir.join("disjoint.txt"), b"disjoint base\n").expect("write disjoint.txt");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "tracked.txt", "disjoint.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "feat: base on main"],
        );
        let main_oid = git_readonly_probe_in_dir(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["rev-parse", "HEAD"],
        )
        .trim()
        .to_string();
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["tag", "v1.0-light", &main_oid],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["tag", "-a", "v1.0-annot", "-m", "release v1.0", &main_oid],
        );

        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["checkout", "-b", "feat/topic"],
        );
        fs::write(local_dir.join("tracked.txt"), b"topic modified content\n")
            .expect("write topic tracked.txt");
        fs::write(local_dir.join("only_topic.txt"), b"topic tracked file\n")
            .expect("write only_topic.txt");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "tracked.txt", "only_topic.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "feat: topic commit"],
        );
        let topic_oid = git_readonly_probe_in_dir(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["rev-parse", "HEAD"],
        )
        .trim()
        .to_string();
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["checkout", "main"],
        );

        let manager = remote.new_isolated_manager(work.path().join("app-data"));
        let (handle, snap0) = manager
            .open_repo_handle(&local_dir, None)
            .await
            .expect("open checkout test repo");
        assert_eq!(snap0.head_branch.as_deref(), Some("main"));

        // 1. BrowseHistory 意图必须被严格拒绝且不改 HEAD
        let browse_err = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/feat/topic".to_string(),
                intent: RefSelectionIntent::BrowseHistory,
                operation_id: "op-11c1-co-browse".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect_err("BrowseHistory must be rejected by checkout_ref");
        assert_eq!(browse_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            git_readonly_probe_in_dir(
                &remote.env_state,
                work.path(),
                &local_dir,
                &["symbolic-ref", "HEAD"],
            )
            .trim(),
            "refs/heads/main"
        );

        // 2. 检出本地分支（完整 refs/heads/... 必须附着分支而非 Detached）
        let co_local = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/feat/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-local".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout local branch via full ref must succeed");
        assert_eq!(co_local.snapshot.state_version, co_local.refs.state_version);
        assert_eq!(co_local.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(co_local.snapshot.head_branch.as_deref(), Some("feat/topic"));
        assert_eq!(
            co_local.snapshot.head_oid.as_deref(),
            Some(topic_oid.as_str())
        );

        // 3. 检出远端分支（Detached HEAD 指向 origin/main）
        let co_remote = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/remotes/origin/main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-remote".to_string(),
                expected_state_version: co_local.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout remote branch must detach at remote commit");
        assert_eq!(co_remote.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(co_remote.snapshot.head_branch, None);
        assert_eq!(
            co_remote.snapshot.head_oid.as_deref(),
            Some(origin_main_oid.as_str())
        );

        // 4. 检出附注标签与轻量标签（自动剥离至提交对象，Detached HEAD）
        let co_annot_tag = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/tags/v1.0-annot".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-annot-tag".to_string(),
                expected_state_version: co_remote.snapshot.state_version,
                expected_target_oid: Some(main_oid.clone()),
            },
            None,
        )
        .await
        .expect("checkout annotated tag must peel and detach at commit");
        assert_eq!(co_annot_tag.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(
            co_annot_tag.snapshot.head_oid.as_deref(),
            Some(main_oid.as_str())
        );

        let co_light_tag = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "v1.0-light".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-light-tag".to_string(),
                expected_state_version: co_annot_tag.snapshot.state_version,
                expected_target_oid: Some(main_oid.clone()),
            },
            None,
        )
        .await
        .expect("checkout lightweight tag must detach at commit");
        assert_eq!(co_light_tag.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(
            co_light_tag.snapshot.head_oid.as_deref(),
            Some(main_oid.as_str())
        );

        // 5. 检出提交 OID（Detached HEAD）
        let co_commit = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: topic_oid.clone(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-oid".to_string(),
                expected_state_version: co_light_tag.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout commit OID must detach at target commit");
        assert_eq!(co_commit.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(
            co_commit.snapshot.head_oid.as_deref(),
            Some(topic_oid.as_str())
        );

        // 6. 切回 main（短名检出附着本地分支），然后测试脏工作区：不冲突文件可安全携带，会覆盖文件拒绝且原改动完整保留
        let co_main = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-main-short".to_string(),
                expected_state_version: co_commit.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout local branch by short name must attach HEAD");
        assert_eq!(co_main.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(co_main.snapshot.head_branch.as_deref(), Some("main"));

        // 6a. 不冲突的脏改动可安全携带到 feat/topic
        let carried_bytes = b"unsaved disjoint edit carried across checkout\n";
        fs::write(local_dir.join("disjoint.txt"), carried_bytes)
            .expect("write disjoint dirty edit");
        let snap_disjoint = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh disjoint dirty");
        let co_carried = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/feat/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-carry".to_string(),
                expected_state_version: snap_disjoint.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("disjoint dirty worktree edit must be carried safely");
        assert_eq!(
            co_carried.snapshot.head_branch.as_deref(),
            Some("feat/topic")
        );
        assert_eq!(
            fs::read(local_dir.join("disjoint.txt")).expect("read disjoint.txt"),
            carried_bytes
        );

        // 6b. 会被覆盖的已跟踪脏改动必须失败（RepoConflict）且原字节与原 HEAD 零损伤
        let precious_dirty = b"PRECIOUS UNCOMMITTED EDIT DO NOT OVERWRITE\n";
        fs::write(local_dir.join("tracked.txt"), precious_dirty)
            .expect("write conflicting dirty edit");
        let snap_dirty_conflict = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh dirty conflict");
        let dirty_err = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-dirty-block".to_string(),
                expected_state_version: snap_dirty_conflict.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect_err("checkout that would overwrite dirty tracked file must fail");
        assert_eq!(dirty_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read(local_dir.join("tracked.txt")).expect("read preserved tracked.txt"),
            precious_dirty
        );
        assert_eq!(
            handle.latest_snapshot().head_branch.as_deref(),
            Some("feat/topic")
        );

        // 6c. 会被覆盖的未跟踪文件同样必须失败（RepoConflict）且原字节保留
        fs::write(local_dir.join("tracked.txt"), b"topic modified content\n")
            .expect("restore tracked.txt");
        let snap_restored = handle.refresh_snapshot(None).await.expect("refresh");
        let back_main_2 = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-back-main-2".to_string(),
                expected_state_version: snap_restored.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout back to main");

        let untracked_sentinel = b"UNTRACKED SENTINEL DO NOT CLOBBER\n";
        fs::write(local_dir.join("only_topic.txt"), untracked_sentinel)
            .expect("write untracked colliding file");
        let snap_untracked = handle
            .refresh_snapshot(None)
            .await
            .expect("refresh untracked");
        assert!(snap_untracked.state_version >= back_main_2.snapshot.state_version);
        let untracked_err = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "feat/topic".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-untracked-block".to_string(),
                expected_state_version: snap_untracked.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect_err("checkout that would overwrite untracked file must fail");
        assert_eq!(untracked_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read(local_dir.join("only_topic.txt")).expect("read preserved untracked file"),
            untracked_sentinel
        );
        assert_eq!(
            handle.latest_snapshot().head_branch.as_deref(),
            Some("main")
        );
    });
}

#[test]
fn wave_11c1_merge_handles_ff_no_ff_conflict_rescan_and_abort_recovery() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-11c1-merge", true);
        repo.git_ok(&["config", "--local", "rerere.enabled", "false"]);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-11c1-merge-data");
        let manager = repo.new_isolated_manager(data_dir.path());

        // 准备快进分支 feat/ff
        repo.git_ok(&["checkout", "-b", "feat/ff"]);
        repo.write_file("ff.txt", b"fast-forward commit\n");
        repo.git_ok(&["add", "ff.txt"]);
        repo.git_ok(&["commit", "-m", "feat: ff commit"]);
        let ff_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["checkout", "main"]);

        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open merge test repo");

        // 1. 快进合并（no_fast_forward = false）
        let ff_res = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "refs/heads/feat/ff".to_string(),
                no_fast_forward: false,
                operation_id: "op-11c1-merge-ff".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("fast-forward merge must succeed");
        assert_eq!(ff_res.snapshot.state_version, ff_res.refs.state_version);
        assert_eq!(ff_res.snapshot.head_oid.as_deref(), Some(ff_oid.as_str()));
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"]).trim(),
            ff_oid
        );

        // 2. 显式 --no-ff 合并（可快进但强制生成双父提交）
        repo.git_ok(&["checkout", "-b", "feat/noff"]);
        repo.write_file("noff.txt", b"no-ff commit\n");
        repo.git_ok(&["add", "noff.txt"]);
        repo.git_ok(&["commit", "-m", "feat: no-ff commit"]);
        let noff_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["checkout", "main"]);
        let snap_before_noff = handle.refresh_snapshot(None).await.expect("refresh");

        let noff_res = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "refs/heads/feat/noff".to_string(),
                no_fast_forward: true,
                operation_id: "op-11c1-merge-noff".to_string(),
                expected_state_version: snap_before_noff.state_version,
            },
            None,
        )
        .await
        .expect("--no-ff merge must succeed");
        assert_ne!(
            noff_res.snapshot.head_oid.as_deref(),
            Some(noff_oid.as_str())
        );
        let parents_line =
            git_readonly_probe_stdout(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        let parent_tokens: Vec<&str> = parents_line.split_whitespace().collect();
        assert_eq!(parent_tokens.len(), 3, "expected merge commit + 2 parents");
        assert_eq!(parent_tokens[1], ff_oid);
        assert_eq!(parent_tokens[2], noff_oid);

        // 3. 冲突合并：严禁报为成功，返回 RepoConflict、写后重扫进入 Merging 状态，Abort 后引用与工作区恢复
        repo.git_ok(&["checkout", "-b", "feat/conflict"]);
        repo.write_file("tracked.txt", b"from conflict branch\n");
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: conflict branch edit"]);
        repo.git_ok(&["checkout", "main"]);
        let pre_merge_bytes = b"from main branch before conflict\n";
        repo.write_file("tracked.txt", pre_merge_bytes);
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: main branch edit"]);
        let pre_merge_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let snap_before_conflict = handle.refresh_snapshot(None).await.expect("refresh");

        let conflict_err = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "refs/heads/feat/conflict".to_string(),
                no_fast_forward: false,
                operation_id: "op-11c1-merge-conflict".to_string(),
                expected_state_version: snap_before_conflict.state_version,
            },
            None,
        )
        .await
        .expect_err("conflicting merge must return RepoConflict, never Ok");
        assert_eq!(conflict_err.code, AppErrorCode::RepoConflict);
        assert!(
            conflict_err.latest_state_version.unwrap_or(0) > snap_before_conflict.state_version
        );
        assert_eq!(
            conflict_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("merge_conflict")
        );

        // 写后重扫快照必须已进入 Merging 且暴露冲突路径与 Abort 能力
        let conflict_snap = handle.latest_snapshot();
        assert_eq!(conflict_snap.operation_kind, RepoOperationKind::Merging);
        assert_eq!(conflict_snap.conflict_count, 1);
        assert_eq!(
            conflict_snap.conflicted_paths,
            vec!["tracked.txt".to_string()]
        );
        assert!(conflict_snap.allowed_actions.can_abort_operation);
        assert!(!conflict_snap.allowed_actions.can_skip_operation);

        // 调用既有 execute_operation_exit(Abort) 恢复至合并前引用与工作区字节
        let aborted_snap = execute_operation_exit(
            &handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-11c1-merge-abort"),
            None,
        )
        .await
        .expect("merge abort recovery must succeed");
        assert_eq!(aborted_snap.operation_kind, RepoOperationKind::None);
        assert_eq!(aborted_snap.conflict_count, 0);
        assert_eq!(
            aborted_snap.head_oid.as_deref(),
            Some(pre_merge_oid.as_str())
        );
        assert_eq!(repo.read_file("tracked.txt"), pre_merge_bytes);
    });
}

#[test]
fn wave_11c1_rebase_handles_normal_conflict_rescan_and_abort_recovery() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-11c1-rebase", true);
        repo.git_ok(&["config", "--local", "rerere.enabled", "false"]);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-11c1-rebase-data");
        let manager = repo.new_isolated_manager(data_dir.path());

        // 准备无冲突线性变基分支 feat/linear 与冲突变基分支 feat/conflict-rb
        repo.git_ok(&["checkout", "-b", "feat/linear"]);
        repo.write_file("linear.txt", b"linear feature\n");
        repo.git_ok(&["add", "linear.txt"]);
        repo.git_ok(&["commit", "-m", "feat: linear change"]);

        repo.git_ok(&["checkout", "main"]);
        repo.git_ok(&["checkout", "-b", "feat/conflict-rb"]);
        let pre_conflict_rb_bytes = b"conflict branch tracked content\n";
        repo.write_file("tracked.txt", pre_conflict_rb_bytes);
        repo.git_ok(&["add", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: conflict rebase branch"]);
        let pre_conflict_rb_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        repo.git_ok(&["checkout", "main"]);
        repo.write_file("main_only.txt", b"main advance\n");
        repo.write_file("tracked.txt", b"main tracked updated\n");
        repo.git_ok(&["add", "main_only.txt", "tracked.txt"]);
        repo.git_ok(&["commit", "-m", "feat: advance main"]);
        let main_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        repo.git_ok(&["checkout", "feat/linear"]);
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open rebase test repo");

        // 1. 正常变基：feat/linear 重放至 refs/heads/main 之上形成线性历史
        let rb_ok = rebase_branch(
            &handle,
            RebaseBranchRequest {
                repo_id: handle.repo_id().to_string(),
                onto_ref: "refs/heads/main".to_string(),
                operation_id: "op-11c1-rebase-ok".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("normal rebase must succeed");
        assert_eq!(rb_ok.snapshot.state_version, rb_ok.refs.state_version);
        assert_eq!(rb_ok.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(rb_ok.snapshot.head_branch.as_deref(), Some("feat/linear"));
        let linear_parents =
            git_readonly_probe_stdout(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        let linear_tokens: Vec<&str> = linear_parents.split_whitespace().collect();
        assert_eq!(linear_tokens.len(), 2, "rebased commit must have 1 parent");
        assert_eq!(linear_tokens[1], main_oid);
        assert_eq!(repo.read_file("linear.txt"), b"linear feature\n");
        assert_eq!(repo.read_file("main_only.txt"), b"main advance\n");

        // 2. 冲突变基：切至 feat/conflict-rb 变基到 main，必须返回 RepoConflict、重扫为 Rebasing 并可 Abort 恢复
        let co_conflict = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/feat/conflict-rb".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c1-co-conflict-rb".to_string(),
                expected_state_version: rb_ok.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout feat/conflict-rb");

        let rb_err = rebase_branch(
            &handle,
            RebaseBranchRequest {
                repo_id: handle.repo_id().to_string(),
                onto_ref: "refs/heads/main".to_string(),
                operation_id: "op-11c1-rebase-conflict".to_string(),
                expected_state_version: co_conflict.snapshot.state_version,
            },
            None,
        )
        .await
        .expect_err("conflicting rebase must return RepoConflict, never Ok");
        assert_eq!(rb_err.code, AppErrorCode::RepoConflict);
        assert!(rb_err.latest_state_version.unwrap_or(0) > co_conflict.snapshot.state_version);
        assert_eq!(
            rb_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("rebase_conflict")
        );

        let rb_conflict_snap = handle.latest_snapshot();
        assert_eq!(rb_conflict_snap.operation_kind, RepoOperationKind::Rebasing);
        assert_eq!(rb_conflict_snap.conflict_count, 1);
        assert_eq!(
            rb_conflict_snap.conflicted_paths,
            vec!["tracked.txt".to_string()]
        );
        assert!(rb_conflict_snap.allowed_actions.can_abort_operation);
        assert!(rb_conflict_snap.allowed_actions.can_skip_operation);

        // Abort 后引用与工作区均回到变基前状态
        let aborted_rb = execute_operation_exit(
            &handle,
            OperationExitRequest::new(OperationExitAction::Abort, "op-11c1-rebase-abort"),
            None,
        )
        .await
        .expect("rebase abort recovery must succeed");
        assert_eq!(aborted_rb.operation_kind, RepoOperationKind::None);
        assert_eq!(aborted_rb.conflict_count, 0);
        assert_eq!(aborted_rb.head_branch.as_deref(), Some("feat/conflict-rb"));
        assert_eq!(
            aborted_rb.head_oid.as_deref(),
            Some(pre_conflict_rb_oid.as_str())
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/conflict-rb"]).trim(),
            pre_conflict_rb_oid
        );
        assert_eq!(repo.read_file("tracked.txt"), pre_conflict_rb_bytes);
    });
}

#[test]
fn wave_11c1_rejects_stale_versions_dash_injection_external_lock_and_pre_cancel() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-11c1-guards", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-11c1-guards-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open guards test repo");

        // 创建辅助分支以便推进 state_version 并测试过期版本
        let created = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/helper".to_string(),
                start_point: None,
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-11c1-guard-seed".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("seed helper branch");
        let stale_ver = snap0.state_version;
        let live_ver = created.snapshot.state_version;
        assert!(live_ver > stale_ver);

        // 1. 过期 expected_state_version 全部 6 项操作一律返回 StaleState
        assert_eq!(
            branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/stale".to_string(),
                    start_point: None,
                    checkout_after_create: false,
                    track_upstream: false,
                    operation_id: "op-11c1-stale-create".to_string(),
                    expected_state_version: stale_ver,
                },
                None,
            )
            .await
            .expect_err("stale branch_create must fail")
            .code,
            AppErrorCode::StaleState
        );
        assert_eq!(
            branch_rename(
                &handle,
                BranchRenameRequest {
                    repo_id: handle.repo_id().to_string(),
                    old_name: "feat/helper".to_string(),
                    new_name: "feat/helper-v2".to_string(),
                    operation_id: "op-11c1-stale-rename".to_string(),
                    expected_state_version: stale_ver,
                },
                None,
            )
            .await
            .expect_err("stale branch_rename must fail")
            .code,
            AppErrorCode::StaleState
        );
        assert_eq!(
            branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/helper".to_string(),
                    force: false,
                    expected_oid: None,
                    operation_id: "op-11c1-stale-delete".to_string(),
                    expected_state_version: stale_ver,
                },
                None,
            )
            .await
            .expect_err("stale branch_delete must fail")
            .code,
            AppErrorCode::StaleState
        );
        assert_eq!(
            checkout_ref(
                &handle,
                CheckoutRefRequest {
                    repo_id: handle.repo_id().to_string(),
                    target_ref: "refs/heads/feat/helper".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c1-stale-checkout".to_string(),
                    expected_state_version: stale_ver,
                    expected_target_oid: None,
                },
                None,
            )
            .await
            .expect_err("stale checkout_ref must fail")
            .code,
            AppErrorCode::StaleState
        );
        assert_eq!(
            merge_branch(
                &handle,
                MergeBranchRequest {
                    repo_id: handle.repo_id().to_string(),
                    source_ref: "refs/heads/feat/helper".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-11c1-stale-merge".to_string(),
                    expected_state_version: stale_ver,
                },
                None,
            )
            .await
            .expect_err("stale merge_branch must fail")
            .code,
            AppErrorCode::StaleState
        );
        assert_eq!(
            rebase_branch(
                &handle,
                RebaseBranchRequest {
                    repo_id: handle.repo_id().to_string(),
                    onto_ref: "refs/heads/feat/helper".to_string(),
                    operation_id: "op-11c1-stale-rebase".to_string(),
                    expected_state_version: stale_ver,
                },
                None,
            )
            .await
            .expect_err("stale rebase_branch must fail")
            .code,
            AppErrorCode::StaleState
        );

        // 2. '-' 前缀参数注入在全部 6 项操作中一律拒绝并返回 InvalidInput
        assert_eq!(
            branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "--force".to_string(),
                    start_point: None,
                    checkout_after_create: false,
                    track_upstream: false,
                    operation_id: "op-11c1-dash-create-name".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash branch name must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/ok-name".to_string(),
                    start_point: Some("--track=direct".to_string()),
                    checkout_after_create: true,
                    track_upstream: false,
                    operation_id: "op-11c1-dash-create-sp".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash start_point must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            branch_rename(
                &handle,
                BranchRenameRequest {
                    repo_id: handle.repo_id().to_string(),
                    old_name: "-M".to_string(),
                    new_name: "feat/other".to_string(),
                    operation_id: "op-11c1-dash-rename-old".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash old_name must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            branch_rename(
                &handle,
                BranchRenameRequest {
                    repo_id: handle.repo_id().to_string(),
                    old_name: "feat/helper".to_string(),
                    new_name: "--force".to_string(),
                    operation_id: "op-11c1-dash-rename-new".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash new_name must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "-D".to_string(),
                    force: false,
                    expected_oid: None,
                    operation_id: "op-11c1-dash-delete".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash delete name must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            checkout_ref(
                &handle,
                CheckoutRefRequest {
                    repo_id: handle.repo_id().to_string(),
                    target_ref: "--force".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c1-dash-checkout".to_string(),
                    expected_state_version: live_ver,
                    expected_target_oid: None,
                },
                None,
            )
            .await
            .expect_err("leading dash checkout target_ref must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            merge_branch(
                &handle,
                MergeBranchRequest {
                    repo_id: handle.repo_id().to_string(),
                    source_ref: "--allow-unrelated-histories".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-11c1-dash-merge".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash merge source_ref must fail")
            .code,
            AppErrorCode::InvalidInput
        );
        assert_eq!(
            rebase_branch(
                &handle,
                RebaseBranchRequest {
                    repo_id: handle.repo_id().to_string(),
                    onto_ref: "--exec=false".to_string(),
                    operation_id: "op-11c1-dash-rebase".to_string(),
                    expected_state_version: live_ver,
                },
                None,
            )
            .await
            .expect_err("leading dash rebase onto_ref must fail")
            .code,
            AppErrorCode::InvalidInput
        );

        // 3. 外部 index.lock 存在时返回 ExternalLock 且绝不删除锁文件
        let lock_path = handle.git_dir().join("index.lock");
        fs::write(&lock_path, b"branch-lock-sentinel").expect("write external index.lock");
        let lock_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/locked".to_string(),
                start_point: None,
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-11c1-ext-lock".to_string(),
                expected_state_version: live_ver,
            },
            None,
        )
        .await
        .expect_err("external index.lock must block branch_create");
        assert_eq!(lock_err.code, AppErrorCode::ExternalLock);
        assert_eq!(
            fs::read(&lock_path).expect("external index.lock must remain intact"),
            b"branch-lock-sentinel"
        );
        fs::remove_file(&lock_path).expect("cleanup test index.lock");

        // 4. 提前触发取消令牌时返回 Cancelled 且不创建目标分支
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let cancel_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/cancelled".to_string(),
                start_point: None,
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-11c1-pre-cancel".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            Some(&cancelled),
        )
        .await
        .expect_err("pre-cancelled branch_create must return Cancelled");
        assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
    });
}

#[test]
fn c_r1_p0_01_checkout_create_and_merge_protect_ignored_files_with_no_overwrite_ignore() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-cr1-p001-ignore", true);
        repo.write_file(".gitignore", b".env\nignored_dir/\n");
        repo.git_ok(&["add", ".gitignore"]);
        repo.git_ok(&["commit", "-m", "chore: add gitignore"]);
        let main_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        // 创建分支 feat/adds-ignored，其中把原本在 main 被忽略的 `.env` 与 `ignored_dir/local.cfg` 强制跟踪提交
        repo.git_ok(&["checkout", "-b", "feat/adds-ignored"]);
        repo.write_file(".env", b"REMOTE_TEMPLATE_ENV=1\n");
        repo.write_file("ignored_dir/local.cfg", b"REMOTE_CFG=1\n");
        repo.git_ok(&["add", "-f", ".env", "ignored_dir/local.cfg"]);
        repo.git_ok(&["commit", "-m", "feat: track .env and ignored_dir/local.cfg"]);
        repo.git_ok(&["checkout", "main"]);

        // 在 main 工作区放置用户本地被忽略的敏感配置文件
        let secret_env = b"LOCAL_SECRET_TOKEN=keep_me_intact\n";
        let secret_cfg = b"LOCAL_NESTED_SECRET=do_not_clobber\n";
        repo.write_file(".env", secret_env);
        repo.write_file("ignored_dir/local.cfg", secret_cfg);

        let data_dir = ExclusiveTempDir::new_or_panic("turret-cr1-p001-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open ignore test repo");
        let pre_index_fp =
            reader::compute_index_fingerprint(handle.git_dir()).expect("index fingerprint before");

        // 1. checkout_ref 切换到包含 .env 的分支必须被 --no-overwrite-ignore 拒绝
        let co_err = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/feat/adds-ignored".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-cr1-p001-co".to_string(),
                expected_state_version: snap0.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect_err("checkout_ref must refuse to overwrite ignored files");
        assert_eq!(co_err.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file(".env"), secret_env);
        assert_eq!(repo.read_file("ignored_dir/local.cfg"), secret_cfg);
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"]).trim(),
            main_oid
        );
        assert!(reader::compute_index_fingerprint(handle.git_dir())
            .expect("index fingerprint after checkout")
            .content_equals(&pre_index_fp));

        // 2. branch_create(checkout_after_create=true) 以 feat/adds-ignored 为起点同样必须拒绝覆盖忽略文件
        let cur_ver = handle.latest_snapshot().state_version;
        let create_err = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/from-ignored-branch".to_string(),
                start_point: Some("refs/heads/feat/adds-ignored".to_string()),
                checkout_after_create: true,
                track_upstream: false,
                operation_id: "op-cr1-p001-create-co".to_string(),
                expected_state_version: cur_ver,
            },
            None,
        )
        .await
        .expect_err("branch_create(checkout=true) must refuse to overwrite ignored files");
        assert_eq!(create_err.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file(".env"), secret_env);
        assert_eq!(repo.read_file("ignored_dir/local.cfg"), secret_cfg);
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"]).trim(),
            main_oid
        );
        assert!(!repo
            .git_stdout(&["show-ref", "--heads"])
            .contains("refs/heads/feat/from-ignored-branch"));

        // 3. merge_branch 合入 feat/adds-ignored 同样必须拒绝覆盖忽略文件
        let cur_ver2 = handle.latest_snapshot().state_version;
        let merge_err = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "refs/heads/feat/adds-ignored".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p001-merge".to_string(),
                expected_state_version: cur_ver2,
            },
            None,
        )
        .await
        .expect_err("merge_branch must refuse to overwrite ignored files");
        assert_eq!(merge_err.code, AppErrorCode::RepoConflict);
        assert_eq!(repo.read_file(".env"), secret_env);
        assert_eq!(repo.read_file("ignored_dir/local.cfg"), secret_cfg);
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"]).trim(),
            main_oid
        );
        assert!(reader::compute_index_fingerprint(handle.git_dir())
            .expect("index fingerprint after merge")
            .content_equals(&pre_index_fp));
    });
}

#[test]
fn c_r1_p0_02_branch_delete_atomic_expected_oid_worktree_guard_and_full_ref_validation() {
    // 1. 纯解析器验证 porcelain worktree 分支占用检测
    let porcelain = "\
worktree /tmp/main-wt\n\
HEAD 1111111111111111111111111111111111111111\n\
branch refs/heads/main\n\
\n\
worktree /tmp/linked-wt\n\
HEAD 2222222222222222222222222222222222222222\n\
branch refs/heads/feat/in-use\n";
    assert_eq!(
        parse_worktree_porcelain_branch_owner(porcelain, "refs/heads/feat/in-use").as_deref(),
        Some("/tmp/linked-wt")
    );
    assert_eq!(
        parse_worktree_porcelain_branch_owner(porcelain, "refs/heads/feat/free"),
        None
    );

    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-cr1-p002-del", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-cr1-p002-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, _) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open delete test repo");

        // 拒绝 refs/tags/ 与 refs/remotes/ 及非法 expected_oid
        for bad_name in ["refs/tags/v1.0", "refs/remotes/origin/main", "refs/stash"] {
            let err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: bad_name.to_string(),
                    force: true,
                    expected_oid: None,
                    operation_id: "op-cr1-p002-bad-ns".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                None,
            )
            .await
            .expect_err("non-local ref namespace must be rejected");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
        let bad_oid_err = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "refs/heads/main".to_string(),
                force: true,
                expected_oid: Some("not-a-valid-oid".to_string()),
                operation_id: "op-cr1-p002-bad-oid".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("invalid expectedOid must fail validation");
        assert_eq!(bad_oid_err.code, AppErrorCode::InvalidInput);

        // 创建未合并分支 feat/drift 并附加本地配置段，模拟确认时的 OID X 与推进后的 OID Y
        repo.git_ok(&["checkout", "-b", "feat/drift"]);
        repo.write_file("drift.txt", b"commit X\n");
        repo.git_ok(&["add", "drift.txt"]);
        repo.git_ok(&["commit", "-m", "feat: commit X"]);
        let oid_x = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&[
            "config",
            "--local",
            "branch.feat/drift.description",
            "temp-note",
        ]);
        repo.write_file("drift.txt", b"commit Y\n");
        repo.git_ok(&["add", "drift.txt"]);
        repo.git_ok(&["commit", "-m", "feat: commit Y"]);
        let oid_y = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        assert_ne!(oid_x, oid_y);
        repo.git_ok(&["checkout", "main"]);

        // 1. 携带旧 OID X 发起强删必须返回 StaleState + branch_target_oid_changed + requiresReconfirmation=true，分支保留
        let snap_drift = handle.refresh_snapshot(None).await.expect("refresh drift");
        let stale_oid_err = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "refs/heads/feat/drift".to_string(),
                force: true,
                expected_oid: Some(oid_x.clone()),
                operation_id: "op-cr1-p002-stale-oid".to_string(),
                expected_state_version: snap_drift.state_version,
            },
            None,
        )
        .await
        .expect_err("mismatched expectedOid must return StaleState");
        assert_eq!(stale_oid_err.code, AppErrorCode::StaleState);
        let details = stale_oid_err.details.as_ref().expect("stale details");
        assert_eq!(
            details.get("reason").and_then(serde_json::Value::as_str),
            Some("branch_target_oid_changed")
        );
        assert_eq!(
            details
                .get("expectedOid")
                .and_then(serde_json::Value::as_str),
            Some(oid_x.as_str())
        );
        assert_eq!(
            details.get("actualOid").and_then(serde_json::Value::as_str),
            Some(oid_y.as_str())
        );
        assert_eq!(
            details
                .get("requiresReconfirmation")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/drift"]).trim(),
            oid_y
        );

        // 2. 携带当前 OID Y 但 force=false 删除未合并分支必须被拒绝且保留分支
        let unmerged_err = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "refs/heads/feat/drift".to_string(),
                force: false,
                expected_oid: Some(oid_y.clone()),
                operation_id: "op-cr1-p002-unmerged".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect_err("non-force expectedOid delete on unmerged branch must fail");
        assert_eq!(unmerged_err.code, AppErrorCode::GitCliFailed);
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/drift"]).trim(),
            oid_y
        );

        // 3. 携带最新 OID Y 与 force=true 通过原子 update-ref -d 删除成功，并清理 branch.<short> 配置段
        let deleted = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "refs/heads/feat/drift".to_string(),
                force: true,
                expected_oid: Some(oid_y.to_ascii_uppercase()),
                operation_id: "op-cr1-p002-force-ok".to_string(),
                expected_state_version: handle.latest_snapshot().state_version,
            },
            None,
        )
        .await
        .expect("matching expectedOid atomic force delete must succeed");
        assert!(!deleted
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/drift"));
        let cfg_out = repo.git_raw(&[
            "config",
            "--local",
            "--get",
            "branch.feat/drift.description",
        ]);
        assert!(
            !cfg_out.status.success(),
            "branch.<short> config section must be cleaned after atomic delete"
        );

        // 4. 已合并分支携带 expected_oid 且 force=false 必须删除成功
        let main_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["branch", "feat/merged-ok", &main_oid]);
        let snap_m = handle.refresh_snapshot(None).await.expect("refresh merged");
        let del_m = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "refs/heads/feat/merged-ok".to_string(),
                force: false,
                expected_oid: Some(main_oid.clone()),
                operation_id: "op-cr1-p002-merged-ok".to_string(),
                expected_state_version: snap_m.state_version,
            },
            None,
        )
        .await
        .expect("merged branch with matching expectedOid and force=false must delete");
        assert!(!del_m
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/merged-ok"));

        // 5. 被 linked worktree 占用的分支即使提供匹配 expected_oid + force=true 也必须被拒绝删除
        let wt_dir = ExclusiveTempDir::new_or_panic("turret-cr1-p002-linked-wt");
        let wt_path = wt_dir.path().join("wt-busy");
        let wt_path_arg = path_for_git_env(&wt_path).to_string_lossy().into_owned();
        repo.git_ok(&["worktree", "add", "-b", "feat/wt-occupied", &wt_path_arg]);
        let wt_oid =
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/wt-occupied"])
                .trim()
                .to_string();
        let snap_wt = handle.refresh_snapshot(None).await.expect("refresh wt");
        let wt_err = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "refs/heads/feat/wt-occupied".to_string(),
                force: true,
                expected_oid: Some(wt_oid.clone()),
                operation_id: "op-cr1-p002-wt-block".to_string(),
                expected_state_version: snap_wt.state_version,
            },
            None,
        )
        .await
        .expect_err("deleting branch checked out in linked worktree must be rejected");
        assert_eq!(wt_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            wt_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("branch_checked_out_in_worktree")
        );
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/wt-occupied"]).trim(),
            wt_oid
        );
        let _ = repo.git_raw(&["worktree", "remove", "--force", &wt_path_arg]);
    });
}

#[test]
fn c_r1_p0_03_push_remote_resolution_dual_bare_remotes_dot_rejection_and_config_error() {
    let rt = build_test_rt();
    rt.block_on(async {
        let upstream = TempBareRemote::new("turret-cr1-p003-upstream");
        let fork = TempBareRemote::new("turret-cr1-p003-fork");
        let work = ExclusiveTempDir::new_or_panic("turret-cr1-p003-work");
        let local_dir = work.path().join("local");
        let local_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();

        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            work.path(),
            &[
                "clone",
                "--origin",
                "upstream",
                &upstream.file_url(),
                &local_arg,
            ],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["remote", "add", "fork", &fork.file_url()],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["config", "--local", "branch.main.remote", "upstream"],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["config", "--local", "branch.main.pushRemote", "fork"],
        );

        let upstream_before = git_readonly_probe_in_dir(
            &upstream.env_state,
            work.path(),
            &upstream.bare_dir,
            &["rev-parse", "refs/heads/main"],
        )
        .trim()
        .to_string();

        fs::write(local_dir.join("push_fork.txt"), b"pushed to fork only\n")
            .expect("write push_fork.txt");
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["add", "push_fork.txt"],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "feat: commit for fork pushRemote"],
        );
        let local_main_oid = git_readonly_probe_in_dir(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["rev-parse", "HEAD"],
        )
        .trim()
        .to_string();
        assert_ne!(local_main_oid, upstream_before);

        let empty_cfg = work.path().join("empty.gitconfig");
        fs::write(&empty_cfg, b"").expect("write empty gitconfig");
        let envs = vec![
            (OsString::from("HOME"), path_for_git_env(work.path())),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                path_for_git_env(&empty_cfg),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                path_for_git_env(&empty_cfg),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        ];

        let manager = upstream.new_isolated_manager(work.path().join("app-data"));
        let (handle, snap0) = manager
            .open_repo_handle(&local_dir, None)
            .await
            .expect("open dual bare repo");

        // 1. 普通 Push（remote_name: None）必须按 branch.main.pushRemote=fork 推送到 fork，且 upstream 原 OID 零变动
        let push_resp = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-cr1-p003-push-fork".to_string(),
                expected_state_version: snap0.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect("normal push with branch.main.pushRemote=fork must succeed");
        assert!(!push_resp.rejected_non_fast_forward);
        assert_eq!(
            git_readonly_probe_in_dir(
                &fork.env_state,
                work.path(),
                &fork.bare_dir,
                &["rev-parse", "refs/heads/main"],
            )
            .trim(),
            local_main_oid
        );
        assert_eq!(
            git_readonly_probe_in_dir(
                &upstream.env_state,
                work.path(),
                &upstream.bare_dir,
                &["rev-parse", "refs/heads/main"],
            )
            .trim(),
            upstream_before,
            "upstream bare remote MUST remain untouched when branch.main.pushRemote=fork"
        );

        // 2. 配置 branch.main.remote = "." 且清除 pushRemote 时，即使存在 origin 远端也必须显式拒绝而非误推 origin
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["config", "--local", "--unset", "branch.main.pushRemote"],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["remote", "add", "origin", &upstream.file_url()],
        );
        run_unit_isolated_git(
            &upstream.env_state,
            work.path(),
            &local_dir,
            &["config", "--local", "branch.main.remote", "."],
        );
        let snap_dot = handle.refresh_snapshot(None).await.expect("refresh dot");
        let dot_push_err = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-cr1-p003-dot-reject".to_string(),
                expected_state_version: snap_dot.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect_err("branch.main.remote=. must be rejected without touching origin");
        assert_eq!(dot_push_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            git_readonly_probe_in_dir(
                &upstream.env_state,
                work.path(),
                &upstream.bare_dir,
                &["rev-parse", "refs/heads/main"],
            )
            .trim(),
            upstream_before
        );

        // 3. 损坏 .git/config 时，配置读取错误必须显式透传而绝不静默降级为 origin
        let config_path = handle.git_dir().join("config");
        let original_cfg = fs::read(&config_path).expect("read original git config");
        fs::write(&config_path, b"[broken_section\n\tinvalid = \n")
            .expect("write corrupted git config");
        let runner = ProcessRunner::new(upstream.env_state.clone());
        let probe_ctx = WriteContext {
            repo_id: handle.repo_id().to_string(),
            operation_id: "op-cr1-p003-corrupt-cfg".to_string(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: false,
            env_state: upstream.env_state.clone(),
            git_env_overrides: Vec::new(),
            cancel: None,
            base_state_version: snap_dot.state_version,
            base_index_version: snap_dot.index_version,
        };
        let cfg_err =
            read_git_config_value_for_sync(&runner, &probe_ctx, "branch.main.pushRemote", &envs)
                .await
                .expect_err("corrupted git config must fail loudly rather than returning Ok(None)");
        assert_eq!(cfg_err.code, AppErrorCode::GitCliFailed);
        fs::write(&config_path, &original_cfg).expect("restore git config");
    });
}

#[test]
fn c_r1_p1_02_and_p1_03_ambiguous_branch_tag_frozen_oid_rename_full_ref_and_merge_ff_config() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-cr1-p102-p103", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-cr1-p102-data");
        let manager = repo.new_isolated_manager(data_dir.path());

        // 构造同名分支 `refs/heads/dup-ref` 与指向不同提交的标签 `refs/tags/dup-ref`
        let base_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["checkout", "-b", "tag-side"]);
        repo.write_file("tag_only.txt", b"tag commit\n");
        repo.git_ok(&["add", "tag_only.txt"]);
        repo.git_ok(&["commit", "-m", "feat: commit for tag dup-ref"]);
        let tag_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        repo.git_ok(&["tag", "dup-ref", &tag_oid]);

        repo.git_ok(&["checkout", "main"]);
        repo.git_ok(&["checkout", "-b", "dup-ref"]);
        repo.write_file("branch_only.txt", b"branch commit\n");
        repo.git_ok(&["add", "branch_only.txt"]);
        repo.git_ok(&["commit", "-m", "feat: commit for branch dup-ref"]);
        let branch_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        assert_ne!(branch_oid, tag_oid);
        repo.git_ok(&["checkout", "main"]);

        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open ambiguous ref repo");

        // 1. branch_create 使用 refs/heads/dup-ref 必须精确落点于分支提交而非同名标签
        let created_from_branch = branch_create(
            &handle,
            BranchCreateRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/from-branch-ref".to_string(),
                start_point: Some("refs/heads/dup-ref".to_string()),
                checkout_after_create: false,
                track_upstream: false,
                operation_id: "op-cr1-p102-create-branch".to_string(),
                expected_state_version: snap0.state_version,
            },
            None,
        )
        .await
        .expect("branch_create from refs/heads/dup-ref must succeed");
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/from-branch-ref"])
                .trim(),
            branch_oid
        );

        // 2. checkout_ref 传入 refs/heads/dup-ref（git switch）必须附着本地分支而非标签；传入 refs/tags/dup-ref 必须分离头到标签提交
        let co_branch = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/dup-ref".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-cr1-p102-co-branch".to_string(),
                expected_state_version: created_from_branch.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout refs/heads/dup-ref must attach local branch");
        assert_eq!(co_branch.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(co_branch.snapshot.head_branch.as_deref(), Some("dup-ref"));
        assert_eq!(
            co_branch.snapshot.head_oid.as_deref(),
            Some(branch_oid.as_str())
        );

        let co_tag = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/tags/dup-ref".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-cr1-p102-co-tag".to_string(),
                expected_state_version: co_branch.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("checkout refs/tags/dup-ref must detach at tag commit");
        assert_eq!(co_tag.snapshot.head_kind, HeadKind::Detached);
        assert_eq!(co_tag.snapshot.head_oid.as_deref(), Some(tag_oid.as_str()));

        // 3. branch_rename 支持 old_name 传入完整引用 refs/heads/<short>
        let renamed = branch_rename(
            &handle,
            BranchRenameRequest {
                repo_id: handle.repo_id().to_string(),
                old_name: "refs/heads/feat/from-branch-ref".to_string(),
                new_name: "feat/from-branch-renamed".to_string(),
                operation_id: "op-cr1-p102-rename-full".to_string(),
                expected_state_version: co_tag.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("branch_rename with refs/heads/ prefix must succeed");
        assert!(renamed
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/from-branch-renamed"));

        // 4. C-R1-P1-03：仓库配置 merge.ff=false 时，no_fast_forward=false 必须生成双父合并提交；同时消歧 refs/heads/dup-ref
        let back_main = checkout_ref(
            &handle,
            CheckoutRefRequest {
                repo_id: handle.repo_id().to_string(),
                target_ref: "refs/heads/main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-cr1-p103-back-main".to_string(),
                expected_state_version: renamed.snapshot.state_version,
                expected_target_oid: None,
            },
            None,
        )
        .await
        .expect("back to main");
        repo.git_ok(&["config", "--local", "merge.ff", "false"]);
        let merged_cfg_noff = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "refs/heads/dup-ref".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p103-merge-ff-false".to_string(),
                expected_state_version: back_main.snapshot.state_version,
            },
            None,
        )
        .await
        .expect("merge with merge.ff=false must succeed and create merge commit");
        let parents_line =
            git_readonly_probe_stdout(&repo, &["rev-list", "--parents", "-n", "1", "HEAD"]);
        let parents: Vec<&str> = parents_line.split_whitespace().collect();
        assert_eq!(
            parents.len(),
            3,
            "merge.ff=false must create 2-parent merge commit even when no_fast_forward=false"
        );
        assert_eq!(parents[1], base_oid);
        assert_eq!(parents[2], branch_oid);

        // 5. C-R1-P1-03：仓库配置 merge.ff=only 时，分叉分支合并且 no_fast_forward=false 必须遵循配置被拒绝
        repo.git_ok(&["config", "--local", "merge.ff", "only"]);
        let ff_only_err = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "refs/tags/dup-ref".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p103-merge-ff-only".to_string(),
                expected_state_version: merged_cfg_noff.snapshot.state_version,
            },
            None,
        )
        .await
        .expect_err("diverged merge with merge.ff=only and no_fast_forward=false must fail");
        assert_eq!(ff_only_err.code, AppErrorCode::GitCliFailed);

        // 6. rebase_branch 传入 refs/heads/dup-ref 精确变基到分支提交而非标签提交
        repo.git_ok(&["checkout", "-b", "feat/to-rebase", &base_oid]);
        repo.write_file("rb_unique.txt", b"rb content\n");
        repo.git_ok(&["add", "rb_unique.txt"]);
        repo.git_ok(&["commit", "-m", "feat: rb unique commit"]);
        let snap_rb = handle.refresh_snapshot(None).await.expect("refresh rb");
        let rb_res = rebase_branch(
            &handle,
            RebaseBranchRequest {
                repo_id: handle.repo_id().to_string(),
                onto_ref: "refs/heads/dup-ref".to_string(),
                operation_id: "op-cr1-p102-rebase-branch".to_string(),
                expected_state_version: snap_rb.state_version,
            },
            None,
        )
        .await
        .expect("rebase onto refs/heads/dup-ref must succeed");
        assert_eq!(
            git_readonly_probe_stdout(&repo, &["rev-parse", "HEAD^"]).trim(),
            branch_oid
        );
        assert_eq!(
            rb_res.snapshot.head_branch.as_deref(),
            Some("feat/to-rebase")
        );
    });
}

#[test]
fn c_r1_p1_04_post_write_rescan_failure_and_post_checkout_hook_failure_preserve_write_succeeded() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-cr1-p104", true);
        repo.git_ok(&["branch", "feat/target"]);
        let target_oid = git_readonly_probe_stdout(&repo, &["rev-parse", "refs/heads/feat/target"])
            .trim()
            .to_string();

        let data_dir = ExclusiveTempDir::new_or_panic("turret-cr1-p104-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open p104 test repo");

        // 1. assemble_branch_response_in_write_lock 在 snapshot_rescan_error=Some 时必须保留 writeSucceeded/needsRecovery/refreshFailed
        let rescan_err = assemble_branch_response_in_write_lock(
            &handle,
            "op-cr1-p104-rescan".to_string(),
            snap0.clone(),
            Some(AppError::io_error("simulated post-write rescan failure")),
        )
        .await
        .expect_err("rescan failure must return Err with writeSucceeded=true");
        let rescan_details = rescan_err.details.as_ref().expect("rescan failure details");
        assert_eq!(
            rescan_details
                .get("writeSucceeded")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            rescan_details
                .get("needsRecovery")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            rescan_details
                .get("refreshFailed")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            rescan_details
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("post_write_rescan_failed")
        );

        // 2. 在 POSIX 平台安装返回非零退出码的 post-checkout Hook，验证 checkout_ref 与 branch_create(checkout=true)
        //    准确返回 HookFailed + writeSucceeded=true + hookFailed=true + hookName="post-checkout" + headChanged=true
        if matches!(
            platform::current_platform(),
            PlatformTarget::MacOs | PlatformTarget::Linux
        ) {
            let hook_path = handle.common_dir().join("hooks").join("post-checkout");
            fs::create_dir_all(hook_path.parent().expect("hooks dir")).expect("create hooks dir");
            fs::write(
                &hook_path,
                "#!/bin/sh\necho 'post-checkout failed' >&2\nexit 1\n",
            )
            .expect("write failing post-checkout hook");
            platform::set_executable_permissions(&hook_path).expect("chmod post-checkout hook");

            let co_hook_err = checkout_ref(
                &handle,
                CheckoutRefRequest {
                    repo_id: handle.repo_id().to_string(),
                    target_ref: "refs/heads/feat/target".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-cr1-p104-co-hook".to_string(),
                    expected_state_version: snap0.state_version,
                    expected_target_oid: None,
                },
                None,
            )
            .await
            .expect_err("failing post-checkout hook must return HookFailed");
            assert_eq!(co_hook_err.code, AppErrorCode::HookFailed);
            let co_details = co_hook_err.details.as_ref().expect("hook error details");
            assert_eq!(
                co_details
                    .get("writeSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                co_details
                    .get("hookFailed")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                co_details
                    .get("hookName")
                    .and_then(serde_json::Value::as_str),
                Some("post-checkout")
            );
            assert_eq!(
                co_details
                    .get("headChanged")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                co_details
                    .get("headBranch")
                    .and_then(serde_json::Value::as_str),
                Some("feat/target")
            );
            assert_eq!(
                co_details
                    .get("headOid")
                    .and_then(serde_json::Value::as_str),
                Some(target_oid.as_str())
            );
            assert_eq!(
                handle.latest_snapshot().head_branch.as_deref(),
                Some("feat/target")
            );

            // branch_create(checkout_after_create=true) 同样分类为 HookFailed 且保留 writeSucceeded=true
            let snap_after_co = handle.latest_snapshot();
            let create_hook_err = branch_create(
                &handle,
                BranchCreateRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/created-with-hook".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    track_upstream: false,
                    operation_id: "op-cr1-p104-create-hook".to_string(),
                    expected_state_version: snap_after_co.state_version,
                },
                None,
            )
            .await
            .expect_err(
                "branch_create(checkout=true) with failing post-checkout must return HookFailed",
            );
            assert_eq!(create_hook_err.code, AppErrorCode::HookFailed);
            let create_details = create_hook_err
                .details
                .as_ref()
                .expect("create hook details");
            assert_eq!(
                create_details
                    .get("writeSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                create_details
                    .get("hookName")
                    .and_then(serde_json::Value::as_str),
                Some("post-checkout")
            );
            assert_eq!(
                handle.latest_snapshot().head_branch.as_deref(),
                Some("feat/created-with-hook")
            );
        }
    });
}

#[test]
fn c_r1_p1_05_and_p1_10_foreground_auth_preservation_extra_envs_and_readonly_optional_locks() {
    let rt = build_test_rt();
    rt.block_on(async {
        let repo = TempGitRepo::new("turret-cr1-p105-p110", true);
        let data_dir = ExclusiveTempDir::new_or_panic("turret-cr1-p105-data");
        let manager = repo.new_isolated_manager(data_dir.path());
        let (handle, snap0) = manager
            .open_repo_handle(repo.path(), None)
            .await
            .expect("open env builder repo");

        let runner = ProcessRunner::new(repo.env_state.clone());
        let ctx = WriteContext {
            repo_id: handle.repo_id().to_string(),
            operation_id: "op-cr1-p105-env".to_string(),
            worktree_root: handle.worktree_root().to_path_buf(),
            git_dir: handle.git_dir().to_path_buf(),
            common_dir: handle.common_dir().to_path_buf(),
            is_linked_worktree: false,
            env_state: repo.env_state.clone(),
            git_env_overrides: Vec::new(),
            cancel: None,
            base_state_version: snap0.state_version,
            base_index_version: snap0.index_version,
        };

        let extra = vec![
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                path_for_git_env(&repo.empty_gitconfig),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            // 试图覆写 GIT_DIR 必须被忽略
            (OsString::from("GIT_DIR"), OsString::from("/tmp/hijack-git")),
        ];

        // 1. ForegroundInteractive：不禁用 Askpass/GCM/SSH，禁用编辑器，透传隔离环境变量且保护 GIT_DIR
        let fg_cmd = build_write_git_command_with_auth_and_envs(
            &runner,
            &ctx,
            &[OsString::from("switch"), OsString::from("main")],
            true,
            AuthMode::ForegroundInteractive,
            &extra,
        )
        .expect("build fg switch cmd");
        let fg_envs: HashMap<OsString, Option<OsString>> = fg_cmd
            .get_envs()
            .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
            .collect();
        assert_eq!(
            fg_envs.get(OsStr::new("GIT_EDITOR")),
            Some(&Some(OsString::from("true")))
        );
        assert_eq!(
            fg_envs.get(OsStr::new("EDITOR")),
            Some(&Some(OsString::from("true")))
        );
        assert_ne!(
            fg_envs.get(OsStr::new("GIT_TERMINAL_PROMPT")),
            Some(&Some(OsString::from("0")))
        );
        assert_ne!(
            fg_envs.get(OsStr::new("GCM_INTERACTIVE")),
            Some(&Some(OsString::from("never")))
        );
        assert_ne!(
            fg_envs.get(OsStr::new("GIT_ASKPASS")),
            Some(&Some(OsString::from("")))
        );
        assert_ne!(
            fg_envs.get(OsStr::new("SSH_ASKPASS")),
            Some(&Some(OsString::from("")))
        );
        assert_eq!(
            fg_envs.get(OsStr::new("GIT_CONFIG_NOSYSTEM")),
            Some(&Some(OsString::from("1")))
        );
        assert_eq!(
            fg_envs.get(OsStr::new("GIT_DIR")),
            Some(&Some(path_for_git_env(&ctx.git_dir)))
        );

        // 验证测试辅助包装 build_write_git_command_with_auth 与前台策略一致
        let fg_wrapper = build_write_git_command_with_auth(
            &runner,
            &ctx,
            &[OsString::from("status")],
            true,
            AuthMode::ForegroundInteractive,
        )
        .expect("build fg wrapper cmd");
        assert!(fg_wrapper
            .get_envs()
            .any(|(k, v)| k == OsStr::new("GIT_EDITOR") && v == Some(OsStr::new("true"))));

        // 2. 只读辅助命令：强制带 `--no-optional-locks` 与 `GIT_OPTIONAL_LOCKS=0`
        let ro_cmd = build_readonly_aux_git_command(
            &runner,
            &ctx,
            &[OsString::from("show-ref"), OsString::from("--heads")],
            &extra,
        )
        .expect("build readonly aux cmd");
        let ro_args: Vec<&OsStr> = ro_cmd.get_args().collect();
        assert_eq!(
            ro_args.first().copied(),
            Some(OsStr::new("--no-optional-locks"))
        );
        assert!(ro_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("GIT_OPTIONAL_LOCKS") && v == Some(OsStr::new("0"))));
        assert!(ro_cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("GIT_CONFIG_NOSYSTEM") && v == Some(OsStr::new("1"))));
    });
}

#[test]
fn c_r1_p1_15_fetch_succeeding_during_existing_merge_conflict_reports_no_sync_conflicts() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-cr1-p115-bare");
        let work = ExclusiveTempDir::new_or_panic("turret-cr1-p115-work");
        let local_dir = work.path().join("local");
        let local_arg = path_for_git_env(&local_dir).to_string_lossy().into_owned();
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            work.path(),
            &["clone", &remote.file_url(), &local_arg],
        );

        // 在本地制造一个未解决的 Merge 冲突现场
        fs::write(local_dir.join("conflict.txt"), b"base\n").expect("write base");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "conflict.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "base"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["checkout", "-b", "side"],
        );
        fs::write(local_dir.join("conflict.txt"), b"side\n").expect("write side");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "conflict.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "side"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["checkout", "main"],
        );
        fs::write(local_dir.join("conflict.txt"), b"main\n").expect("write main");
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["add", "conflict.txt"],
        );
        run_unit_isolated_git(
            &remote.env_state,
            work.path(),
            &local_dir,
            &["commit", "-m", "main"],
        );
        let envs = build_unit_sync_isolated_envs(work.path());
        let mut merge_cmd = build_isolated_test_git_cmd(
            &remote.env_state,
            &local_dir,
            &["-c", "rerere.enabled=false", "merge", "side"],
            &envs,
        );
        merge_cmd
            .env("GIT_AUTHOR_NAME", "Turret Sync Test")
            .env("GIT_AUTHOR_EMAIL", "sync@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000100 +0000")
            .env("GIT_COMMITTER_NAME", "Turret Sync Test")
            .env("GIT_COMMITTER_EMAIL", "sync@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000100 +0000");
        let merge_out = merge_cmd.output().expect("run conflicting merge");
        assert!(!merge_out.status.success());

        let manager = remote.new_isolated_manager(work.path().join("app-data"));
        let (handle, snap_merging) = manager
            .open_repo_handle(&local_dir, None)
            .await
            .expect("open merging repo");
        assert_eq!(snap_merging.operation_kind, RepoOperationKind::Merging);
        assert!(snap_merging.conflict_count > 0);

        let fetch_resp = fetch_remote_with_env(
            &handle,
            FetchRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-cr1-p115-fetch".to_string(),
                expected_state_version: snap_merging.state_version,
            },
            |_| {},
            &envs,
            None,
        )
        .await
        .expect("fetch during existing merge conflict must succeed");
        assert!(
            !fetch_resp.has_conflicts,
            "successful fetch MUST NOT report pre-existing merge conflicts as sync conflicts"
        );
        assert_eq!(
            fetch_resp.snapshot.operation_kind,
            RepoOperationKind::Merging
        );
    });
}

#[test]
fn c_r1_p2_01_trace2_pre_push_hook_strict_matching_and_negative_cases() {
    // 正例 1：child_class=="hook" 且 hook_name=="pre-push" 且明确整数 code != 0
    let pos_hook_name = concat!(
            "{\"event\":\"child_start\",\"sid\":\"root-1\",\"child_id\":0,\"child_class\":\"hook\",\"hook_name\":\"pre-push\",\"argv\":[\"/repo/.git/hooks/pre-push\",\"origin\",\"https://example.com\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-1\",\"child_id\":0,\"code\":1}\n"
        );
    assert!(trace2_pre_push_hook_failed(pos_hook_name.as_bytes()));

    // 正例 2：child_class=="hook" 且 argv[0] basename 为 pre-push 且 code != 0
    let pos_argv0 = concat!(
            "{\"event\":\"child_start\",\"sid\":\"root-2\",\"child_id\":3,\"child_class\":\"hook\",\"argv\":[\".git/hooks/pre-push\",\"origin\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-2\",\"child_id\":3,\"code\":2}\n"
        );
    assert!(trace2_pre_push_hook_failed(pos_argv0.as_bytes()));

    // 反例 1：非 hook 子进程（如 git-remote-https / ssh）参数里碰巧含 "pre-push" 且非零退出，绝不误判
    let neg_non_hook_child = concat!(
            "{\"event\":\"child_start\",\"sid\":\"root-3\",\"child_id\":0,\"child_class\":\"transport/https\",\"argv\":[\"git-remote-https\",\"origin\",\"https://example.com/pre-push.git\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-3\",\"child_id\":0,\"code\":128}\n"
        );
    assert!(!trace2_pre_push_hook_failed(neg_non_hook_child.as_bytes()));

    // 反例 2：child_class=="hook" 但不是 pre-push Hook（只是其他参数含 "pre-push"）
    let neg_other_hook = concat!(
            "{\"event\":\"child_start\",\"sid\":\"root-4\",\"child_id\":0,\"child_class\":\"hook\",\"hook_name\":\"post-rewrite\",\"argv\":[\".git/hooks/post-rewrite\",\"pre-push\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-4\",\"child_id\":0,\"code\":1}\n"
        );
    assert!(!trace2_pre_push_hook_failed(neg_other_hook.as_bytes()));

    // 反例 3：child_exit 缺失 code 字段或 code==0，绝不视为失败
    let neg_missing_code = concat!(
            "{\"event\":\"child_start\",\"sid\":\"root-5\",\"child_id\":0,\"child_class\":\"hook\",\"hook_name\":\"pre-push\",\"argv\":[\".git/hooks/pre-push\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-5\",\"child_id\":0}\n"
        );
    assert!(!trace2_pre_push_hook_failed(neg_missing_code.as_bytes()));

    let neg_zero_code = concat!(
            "{\"event\":\"child_start\",\"sid\":\"root-6\",\"child_id\":0,\"child_class\":\"hook\",\"hook_name\":\"pre-push\",\"argv\":[\".git/hooks/pre-push\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-6\",\"child_id\":0,\"code\":0}\n"
        );
    assert!(!trace2_pre_push_hook_failed(neg_zero_code.as_bytes()));

    // 反例 4：嵌套 sid（含 `/`）不应被误当成顶层 hook
    let neg_nested_sid = concat!(
            "{\"event\":\"version\",\"sid\":\"root-7\"}\n",
            "{\"event\":\"child_start\",\"sid\":\"root-7/sub\",\"child_id\":0,\"child_class\":\"hook\",\"hook_name\":\"pre-push\",\"argv\":[\".git/hooks/pre-push\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"root-7/sub\",\"child_id\":0,\"code\":1}\n"
        );
    assert!(!trace2_pre_push_hook_failed(neg_nested_sid.as_bytes()));

    // 同步验证 post-checkout trace2 解析器对正反例与缺失 code 的严格判定
    let pos_post_co = concat!(
            "{\"event\":\"child_start\",\"sid\":\"co-1\",\"child_id\":1,\"child_class\":\"hook\",\"hook_name\":\"post-checkout\",\"argv\":[\".git/hooks/post-checkout\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"co-1\",\"child_id\":1,\"code\":1}\n"
        );
    assert_eq!(
        trace2_post_checkout_hook_failure(pos_post_co.as_bytes()),
        Some(Some(1))
    );
    let neg_post_co_non_hook = concat!(
            "{\"event\":\"child_start\",\"sid\":\"co-2\",\"child_id\":1,\"child_class\":\"subprocess\",\"argv\":[\"echo\",\"post-checkout\"]}\n",
            "{\"event\":\"child_exit\",\"sid\":\"co-2\",\"child_id\":1,\"code\":1}\n"
        );
    assert_eq!(
        trace2_post_checkout_hook_failure(neg_post_co_non_hook.as_bytes()),
        None
    );
}

// ========================================================================
// 11D.3：单仓身份读写、worktree、并发版本门禁、部分失败回读与强隔离单测
// ========================================================================

struct IsolatedIdentityTestHarness {
    _guard: ExclusiveTempDir,
    root_dir: PathBuf,
    global_gitconfig: PathBuf,
    system_gitconfig: PathBuf,
    app_data_dir: PathBuf,
    env_state: EnvFixState,
    envs: Vec<(OsString, OsString)>,
}

impl IsolatedIdentityTestHarness {
    fn new(prefix: &str, global_config_content: &str) -> Self {
        let guard = ExclusiveTempDir::new_or_panic(prefix);
        let root_dir = guard.path().to_path_buf();
        let home_dir = root_dir.join("home");
        let xdg_dir = root_dir.join("xdg");
        let app_data_dir = root_dir.join("app-data");
        let global_gitconfig = root_dir.join("global.gitconfig");
        let system_gitconfig = root_dir.join("system.gitconfig");

        fs::create_dir_all(&home_dir).expect("create isolated home dir");
        fs::create_dir_all(&xdg_dir).expect("create isolated xdg dir");
        fs::create_dir_all(&app_data_dir).expect("create isolated app data dir");
        fs::write(&global_gitconfig, global_config_content)
            .expect("write isolated global.gitconfig");
        fs::write(&system_gitconfig, b"").expect("write isolated system.gitconfig");

        let envs = vec![
            (OsString::from("HOME"), path_for_git_env(&home_dir)),
            (OsString::from("USERPROFILE"), path_for_git_env(&home_dir)),
            (
                OsString::from("XDG_CONFIG_HOME"),
                path_for_git_env(&xdg_dir),
            ),
            (
                OsString::from("GIT_CONFIG_GLOBAL"),
                path_for_git_env(&global_gitconfig),
            ),
            (
                OsString::from("GIT_CONFIG_SYSTEM"),
                path_for_git_env(&system_gitconfig),
            ),
            (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
            (
                OsString::from("GIT_AUTHOR_DATE"),
                OsString::from("1700000000 +0000"),
            ),
            (
                OsString::from("GIT_COMMITTER_DATE"),
                OsString::from("1700000000 +0000"),
            ),
        ];

        Self {
            _guard: guard,
            root_dir,
            global_gitconfig,
            system_gitconfig,
            app_data_dir,
            env_state: EnvFixState::new(),
            envs,
        }
    }

    fn git_ok(&self, cwd: &Path, args: &[&str]) -> String {
        let mut cmd = build_isolated_test_git_cmd(&self.env_state, cwd, args, &self.envs);
        cmd.env("GIT_AUTHOR_NAME", "Seed Author")
            .env("GIT_AUTHOR_EMAIL", "seed@turret.local")
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_NAME", "Seed Author")
            .env("GIT_COMMITTER_EMAIL", "seed@turret.local")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000");
        let out = cmd.output().expect("spawn isolated git helper");
        assert!(
            out.status.success(),
            "git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_clean_repo(&self, name: &str) -> PathBuf {
        let repo_dir = self.root_dir.join(name);
        fs::create_dir_all(&repo_dir).expect("create isolated repo dir");
        self.git_ok(&repo_dir, &["init", "--template=", "-b", "main"]);
        self.git_ok(&repo_dir, &["config", "--local", "core.autocrlf", "false"]);
        fs::write(repo_dir.join("README.md"), format!("# {name}\n")).expect("write README.md");
        self.git_ok(&repo_dir, &["add", "README.md"]);
        self.git_ok(
            &repo_dir,
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "tag.gpgsign=false",
                "commit",
                "-m",
                "chore: initial commit",
            ],
        );
        repo_dir
    }

    fn new_manager(&self) -> RepoManager {
        let manager = RepoManager::new_with_data_dir(self.env_state.clone(), &self.app_data_dir);
        manager.set_git_env_overrides(self.envs.clone());
        manager
    }

    fn global_config_bytes(&self) -> Vec<u8> {
        fs::read(&self.global_gitconfig).expect("read isolated global.gitconfig")
    }

    fn system_config_bytes(&self) -> Vec<u8> {
        fs::read(&self.system_gitconfig).expect("read isolated system.gitconfig")
    }
}

#[test]
fn repo_identity_pure_parsers_and_sha256_vectors() {
    let mut empty_hasher = IdentitySha256::new();
    empty_hasher.update(b"");
    assert_eq!(
        empty_hasher.finalize_hex(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );

    let mut abc_hasher = IdentitySha256::new();
    abc_hasher.update(b"abc");
    assert_eq!(
        abc_hasher.finalize_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    assert_eq!(parse_git_config_null_values(b""), Vec::<String>::new());
    assert_eq!(
        parse_git_config_null_values(b"Alice Dev\0"),
        vec!["Alice Dev".to_string()]
    );
    assert_eq!(parse_git_config_null_values(b"\0"), vec![String::new()]);
    assert_eq!(
        parse_git_config_null_values(b"Old Name\0-New Name\0"),
        vec!["Old Name".to_string(), "-New Name".to_string()]
    );

    // NUL 成对格式（scope\0value\0）与 TAB 分隔格式（scope\tvalue\0）
    assert_eq!(
        parse_last_scope_from_show_scope_null(
            b"global\0Global Alice\0local\0Local Alice\0",
            2,
            "Local Alice",
        )
        .as_deref(),
        Some("local")
    );
    assert_eq!(
        parse_last_scope_from_show_scope_null(
            b"global\tGlobal Alice\0worktree\tWT Alice\0",
            2,
            "WT Alice",
        )
        .as_deref(),
        Some("worktree")
    );
    assert_eq!(
        parse_last_scope_from_show_scope_null(b"local\0\0", 1, "").as_deref(),
        Some("local")
    );

    assert_eq!(
        map_git_config_scope_to_origin("local"),
        IdentityValueOrigin::Local
    );
    assert_eq!(
        map_git_config_scope_to_origin("worktree"),
        IdentityValueOrigin::Local
    );
    assert_eq!(
        map_git_config_scope_to_origin("global"),
        IdentityValueOrigin::Global
    );
    assert_eq!(
        map_git_config_scope_to_origin("system"),
        IdentityValueOrigin::System
    );
    assert_eq!(
        map_git_config_scope_to_origin("command"),
        IdentityValueOrigin::Inherited
    );
    assert_eq!(
        map_git_config_scope_to_origin(""),
        IdentityValueOrigin::Unset
    );
}

#[test]
fn repo_identity_read_unset_global_local_and_linked_worktree() {
    let rt = build_test_rt();
    rt.block_on(async {
            // 1. 全局与本地均未设置 -> Unset
            let unset_env = IsolatedIdentityTestHarness::new("turret-id-read-unset", "");
            let repo_unset = unset_env.init_clean_repo("repo-unset");
            let unset_mgr = unset_env.new_manager();
            let (unset_handle, _) = unset_mgr
                .open_repo_handle(&repo_unset, None)
                .await
                .expect("open unset repo");

            let local_cfg_before =
                fs::read(unset_handle.common_dir().join("config")).expect("read local config");
            let snap_unset = get_repo_identity(
                &unset_handle,
                RepoIdentityRequest {
                    repo_id: unset_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read unset identity");
            assert!(!snap_unset.shares_git_dir);
            assert_eq!(snap_unset.git_dir_path, snap_unset.common_git_dir_path);
            assert!(snap_unset.config_version.starts_with("cfg-v1-sha256:"));
            assert_eq!(snap_unset.user_name.local_value, None);
            assert_eq!(snap_unset.user_name.effective_value, None);
            assert_eq!(snap_unset.user_name.origin, IdentityValueOrigin::Unset);
            assert_eq!(snap_unset.user_email.local_value, None);
            assert_eq!(snap_unset.user_email.effective_value, None);
            assert_eq!(snap_unset.user_email.origin, IdentityValueOrigin::Unset);
            assert_eq!(snap_unset.gpg_sign.local_setting, GpgSignSetting::Inherit);
            assert_eq!(snap_unset.gpg_sign.effective_enabled, None);
            assert_eq!(snap_unset.gpg_sign.origin, IdentityValueOrigin::Unset);
            assert_eq!(
                fs::read(unset_handle.common_dir().join("config")).expect("re-read local config"),
                local_cfg_before,
                "readonly get_repo_identity must never mutate local git config"
            );

            // 2. 隔离全局配置继承 -> Global，本地覆盖 -> Local，linked worktree -> sharesGitDir=true 与 worktreeConfig 覆盖
            let env = IsolatedIdentityTestHarness::new(
                "turret-id-read-linked",
                "[user]\n\tname = Global Alice\n\temail = global@example.com\n[commit]\n\tgpgSign = true\n",
            );
            let global_before = env.global_config_bytes();
            let main_repo = env.init_clean_repo("main-repo");
            let mgr = env.new_manager();
            let (main_handle, _) = mgr
                .open_repo_handle(&main_repo, None)
                .await
                .expect("open main repo");

            // 尚无 linked worktree 时，独立主仓 shares_git_dir 应为 false
            let snap_main_alone = get_repo_identity(
                &main_handle,
                RepoIdentityRequest {
                    repo_id: main_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read standalone main repo identity before worktree add");
            assert!(!snap_main_alone.shares_git_dir);

            let wt_dir = env.root_dir.join("linked-wt");
            env.git_ok(
                &main_repo,
                &["worktree", "add", "-b", "feat/wt-id", &wt_dir.to_string_lossy()],
            );
            let (wt_handle, _) = mgr
                .open_repo_handle(&wt_dir, None)
                .await
                .expect("open linked worktree");

            // 存在 linked worktree 后，主工作树同样与 linked worktree 共享公共 .git/config，shares_git_dir 应为 true
            let snap_global = get_repo_identity(
                &main_handle,
                RepoIdentityRequest {
                    repo_id: main_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read inherited global identity");
            assert!(snap_global.shares_git_dir);
            assert_eq!(snap_global.git_dir_path, snap_global.common_git_dir_path);
            assert_eq!(snap_global.user_name.local_value, None);
            assert_eq!(
                snap_global.user_name.effective_value.as_deref(),
                Some("Global Alice")
            );
            assert_eq!(snap_global.user_name.origin, IdentityValueOrigin::Global);
            assert_eq!(
                snap_global.user_email.effective_value.as_deref(),
                Some("global@example.com")
            );
            assert_eq!(snap_global.user_email.origin, IdentityValueOrigin::Global);
            assert_eq!(snap_global.gpg_sign.local_setting, GpgSignSetting::Inherit);
            assert_eq!(snap_global.gpg_sign.effective_enabled, Some(true));
            assert_eq!(snap_global.gpg_sign.origin, IdentityValueOrigin::Global);

            // 在主仓设置本地覆盖，主仓与 linked worktree 均可见且 linked worktree 标记 shares_git_dir == true
            env.git_ok(&main_repo, &["config", "--local", "user.name", "Local Common Alice"]);
            let snap_wt_shared = get_repo_identity(
                &wt_handle,
                RepoIdentityRequest {
                    repo_id: wt_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read linked worktree identity");
            assert!(snap_wt_shared.shares_git_dir);
            assert_ne!(snap_wt_shared.git_dir_path, snap_wt_shared.common_git_dir_path);
            assert_eq!(snap_wt_shared.common_git_dir_path, snap_global.common_git_dir_path);
            assert_eq!(
                snap_wt_shared.user_name.local_value.as_deref(),
                Some("Local Common Alice")
            );
            assert_eq!(
                snap_wt_shared.user_name.effective_value.as_deref(),
                Some("Local Common Alice")
            );
            assert_eq!(snap_wt_shared.user_name.origin, IdentityValueOrigin::Local);

            // 启用 extensions.worktreeConfig 并在 linked worktree 单独覆盖 user.name 与 commit.gpgSign
            env.git_ok(&main_repo, &["config", "--local", "core.repositoryFormatVersion", "1"]);
            env.git_ok(&main_repo, &["config", "--local", "extensions.worktreeConfig", "true"]);
            let ver_before_wt_override = get_repo_identity(
                &wt_handle,
                RepoIdentityRequest {
                    repo_id: wt_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read before worktree override")
            .config_version;

            env.git_ok(&wt_dir, &["config", "--worktree", "user.name", "Worktree Override"]);
            env.git_ok(&wt_dir, &["config", "--worktree", "commit.gpgSign", "false"]);

            let snap_wt_override = get_repo_identity(
                &wt_handle,
                RepoIdentityRequest {
                    repo_id: wt_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read linked worktree with config.worktree override");
            assert_ne!(snap_wt_override.config_version, ver_before_wt_override);
            assert_eq!(
                snap_wt_override.user_name.local_value.as_deref(),
                Some("Local Common Alice")
            );
            assert_eq!(
                snap_wt_override.user_name.effective_value.as_deref(),
                Some("Worktree Override")
            );
            assert_eq!(snap_wt_override.user_name.origin, IdentityValueOrigin::Local);
            assert_eq!(snap_wt_override.gpg_sign.local_setting, GpgSignSetting::Inherit);
            assert_eq!(snap_wt_override.gpg_sign.effective_enabled, Some(false));
            assert_eq!(snap_wt_override.gpg_sign.origin, IdentityValueOrigin::Local);
            assert_eq!(env.global_config_bytes(), global_before);
        });
}

#[test]
fn repo_identity_partial_update_clear_repo_switch_and_strict_isolation() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-id-partial-clear-switch",
                "[user]\n\tname = Global User\n\temail = global@turret.example\n[commit]\n\tgpgSign = true\n",
            );
            let repo_a = env.init_clean_repo("repo-a");
            let repo_b = env.init_clean_repo("repo-b");

            let mgr = env.new_manager();
            let (handle_a, _) = mgr
                .open_repo_handle(&repo_a, None)
                .await
                .expect("open repo-a");
            let (handle_b, _) = mgr
                .open_repo_handle(&repo_b, None)
                .await
                .expect("open repo-b");

            let global_before = env.global_config_bytes();
            let system_before = env.system_config_bytes();
            let repo_a_readme_before = fs::read(repo_a.join("README.md")).expect("read README.md");
            let repo_a_index_before =
                fs::read(handle_a.git_dir().join("index")).expect("read index");
            let repo_b_cfg_before =
                fs::read(handle_b.common_dir().join("config")).expect("read repo-b config");

            let snap_a0 = get_repo_identity(
                &handle_a,
                RepoIdentityRequest {
                    repo_id: handle_a.repo_id().to_string(),
                },
            )
            .await
            .expect("get repo-a initial identity");

            // 1. 只修改一项 user.name（带前导 `-` 验证 `--` 选项隔离），其余两项保持 Keep
            let resp_a1 = set_repo_identity(
                &handle_a,
                RepoIdentityUpdateRequest {
                    repo_id: handle_a.repo_id().to_string(),
                    operation_id: "op-id-a1".to_string(),
                    expected_config_version: snap_a0.config_version.clone(),
                    expected_common_git_dir_path: snap_a0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "-Alice Repo A".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect("partial update user.name on repo-a must succeed");
            assert!(resp_a1.all_succeeded);
            assert_eq!(resp_a1.results.len(), 3);
            assert_eq!(resp_a1.results[0].field, RepoIdentityField::UserName);
            assert_eq!(resp_a1.results[0].requested_op, RepoIdentityPatchOp::Set);
            assert!(resp_a1.results[0].succeeded);
            assert_eq!(resp_a1.results[1].field, RepoIdentityField::UserEmail);
            assert_eq!(resp_a1.results[1].requested_op, RepoIdentityPatchOp::Keep);
            assert!(resp_a1.results[1].succeeded);
            assert_eq!(resp_a1.results[2].field, RepoIdentityField::GpgSign);
            assert_eq!(resp_a1.results[2].requested_op, RepoIdentityPatchOp::Keep);
            assert!(resp_a1.results[2].succeeded);
            assert_ne!(resp_a1.snapshot.config_version, snap_a0.config_version);
            assert_eq!(
                resp_a1.snapshot.user_name.local_value.as_deref(),
                Some("-Alice Repo A")
            );
            assert_eq!(
                resp_a1.snapshot.user_name.effective_value.as_deref(),
                Some("-Alice Repo A")
            );
            assert_eq!(resp_a1.snapshot.user_name.origin, IdentityValueOrigin::Local);
            assert_eq!(resp_a1.snapshot.user_email.local_value, None);
            assert_eq!(
                resp_a1.snapshot.user_email.effective_value.as_deref(),
                Some("global@turret.example")
            );
            assert_eq!(resp_a1.snapshot.user_email.origin, IdentityValueOrigin::Global);
            assert_eq!(resp_a1.snapshot.gpg_sign.local_setting, GpgSignSetting::Inherit);
            assert_eq!(resp_a1.snapshot.gpg_sign.effective_enabled, Some(true));
            assert_eq!(
                fs::read(handle_b.common_dir().join("config")).expect("re-read repo-b config"),
                repo_b_cfg_before,
                "updating repo-a must leave repo-b config byte-identical"
            );

            // 2. 更新 repo-a 的 email 与 gpgSign=Disabled，并独立设置 repo-b 的不同身份（切仓互不干扰）
            let resp_a2 = set_repo_identity(
                &handle_a,
                RepoIdentityUpdateRequest {
                    repo_id: handle_a.repo_id().to_string(),
                    operation_id: "op-id-a2".to_string(),
                    expected_config_version: resp_a1.snapshot.config_version.clone(),
                    expected_common_git_dir_path: resp_a1.snapshot.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Keep,
                    user_email: StringFieldPatch::Set {
                        value: "alice-a@repo.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Disabled,
                    },
                },
            )
            .await
            .expect("update email and gpgSign on repo-a");
            assert!(resp_a2.all_succeeded);
            assert_eq!(
                resp_a2.snapshot.user_email.local_value.as_deref(),
                Some("alice-a@repo.local")
            );
            assert_eq!(resp_a2.snapshot.gpg_sign.local_setting, GpgSignSetting::Disabled);
            assert_eq!(resp_a2.snapshot.gpg_sign.effective_enabled, Some(false));
            assert_eq!(resp_a2.snapshot.gpg_sign.origin, IdentityValueOrigin::Local);

            let snap_b0 = get_repo_identity(
                &handle_b,
                RepoIdentityRequest {
                    repo_id: handle_b.repo_id().to_string(),
                },
            )
            .await
            .expect("get repo-b initial identity");
            let resp_b1 = set_repo_identity(
                &handle_b,
                RepoIdentityUpdateRequest {
                    repo_id: handle_b.repo_id().to_string(),
                    operation_id: "op-id-b1".to_string(),
                    expected_config_version: snap_b0.config_version.clone(),
                    expected_common_git_dir_path: snap_b0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Bob Repo B".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "bob-b@repo.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Enabled,
                    },
                },
            )
            .await
            .expect("update repo-b identity");
            assert!(resp_b1.all_succeeded);
            assert_eq!(
                resp_b1.snapshot.user_name.local_value.as_deref(),
                Some("Bob Repo B")
            );
            assert_eq!(resp_b1.snapshot.gpg_sign.local_setting, GpgSignSetting::Enabled);

            // 切回 repo-a 验证未受 repo-b 影响
            let snap_a_check = get_repo_identity(
                &handle_a,
                RepoIdentityRequest {
                    repo_id: handle_a.repo_id().to_string(),
                },
            )
            .await
            .expect("re-read repo-a after repo-b write");
            assert_eq!(
                snap_a_check.user_name.local_value.as_deref(),
                Some("-Alice Repo A")
            );
            assert_eq!(snap_a_check.gpg_sign.local_setting, GpgSignSetting::Disabled);

            // 3. 清除覆盖恢复继承：Clear（user.name）与 Set(GpgSignSetting::Inherit)（commit.gpgSign）
            let resp_a_clear = set_repo_identity(
                &handle_a,
                RepoIdentityUpdateRequest {
                    repo_id: handle_a.repo_id().to_string(),
                    operation_id: "op-id-a-clear".to_string(),
                    expected_config_version: snap_a_check.config_version.clone(),
                    expected_common_git_dir_path: snap_a_check.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Clear,
                    user_email: StringFieldPatch::Clear,
                    gpg_sign: GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Inherit,
                    },
                },
            )
            .await
            .expect("clear repo-a overrides back to inherited");
            assert!(resp_a_clear.all_succeeded);
            assert_eq!(resp_a_clear.snapshot.user_name.local_value, None);
            assert_eq!(
                resp_a_clear.snapshot.user_name.effective_value.as_deref(),
                Some("Global User")
            );
            assert_eq!(resp_a_clear.snapshot.user_name.origin, IdentityValueOrigin::Global);
            assert_eq!(resp_a_clear.snapshot.user_email.local_value, None);
            assert_eq!(resp_a_clear.snapshot.user_email.origin, IdentityValueOrigin::Global);
            assert_eq!(resp_a_clear.snapshot.gpg_sign.local_setting, GpgSignSetting::Inherit);
            assert_eq!(resp_a_clear.snapshot.gpg_sign.effective_enabled, Some(true));
            assert_eq!(resp_a_clear.snapshot.gpg_sign.origin, IdentityValueOrigin::Global);

            // 对已清除的键再次执行 Clear 必须幂等成功
            let resp_a_idempotent = set_repo_identity(
                &handle_a,
                RepoIdentityUpdateRequest {
                    repo_id: handle_a.repo_id().to_string(),
                    operation_id: "op-id-a-clear-again".to_string(),
                    expected_config_version: resp_a_clear.snapshot.config_version.clone(),
                    expected_common_git_dir_path: resp_a_clear.snapshot.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Clear,
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Clear,
                },
            )
            .await
            .expect("idempotent clear of absent local keys must succeed");
            assert!(resp_a_idempotent.all_succeeded);

            // 隔离性硬断言：全局/系统配置、工作区文件与 Index 字节前后完全不变
            assert_eq!(env.global_config_bytes(), global_before);
            assert_eq!(env.system_config_bytes(), system_before);
            assert_eq!(
                fs::read(repo_a.join("README.md")).expect("re-read README.md"),
                repo_a_readme_before
            );
            assert_eq!(
                fs::read(handle_a.git_dir().join("index")).expect("re-read index"),
                repo_a_index_before
            );
        });
}

#[test]
fn repo_identity_rejects_stale_config_version_and_mismatched_common_git_dir() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new("turret-id-stale-guard", "");
        let repo_a = env.init_clean_repo("repo-stale-a");
        let repo_b = env.init_clean_repo("repo-stale-b");
        env.git_ok(&repo_a, &["config", "--local", "user.name", "Alice 1"]);

        let mgr = env.new_manager();
        let (handle_a, _) = mgr
            .open_repo_handle(&repo_a, None)
            .await
            .expect("open repo-stale-a");
        let (handle_b, _) = mgr
            .open_repo_handle(&repo_b, None)
            .await
            .expect("open repo-stale-b");

        let snap_a0 = get_repo_identity(
            &handle_a,
            RepoIdentityRequest {
                repo_id: handle_a.repo_id().to_string(),
            },
        )
        .await
        .expect("initial repo-a snapshot");

        // 1. 外部对 .git/config 做等长改写（"Alice 1" -> "Alice 2"），验证基于完整内容 SHA-256 的 configVersion 必然变化
        env.git_ok(&repo_a, &["config", "--local", "user.name", "Alice 2"]);
        let cfg_after_external =
            fs::read(handle_a.common_dir().join("config")).expect("read external config");

        let stale_ver_err = set_repo_identity(
            &handle_a,
            RepoIdentityUpdateRequest {
                repo_id: handle_a.repo_id().to_string(),
                operation_id: "op-id-stale-ver".to_string(),
                expected_config_version: snap_a0.config_version.clone(),
                expected_common_git_dir_path: snap_a0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Stale Overwrite".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
        )
        .await
        .expect_err("stale configVersion must be rejected with StaleState");
        assert_eq!(stale_ver_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read(handle_a.common_dir().join("config")).expect("re-read config"),
            cfg_after_external,
            "stale configVersion rejection must leave .git/config byte-identical"
        );

        // 2. 使用最新 configVersion 但传入 repo-b 的 commonGitDirPath -> 必须返回 StaleState 且零写入
        let snap_a1 = get_repo_identity(
            &handle_a,
            RepoIdentityRequest {
                repo_id: handle_a.repo_id().to_string(),
            },
        )
        .await
        .expect("fresh repo-a snapshot");
        assert_ne!(snap_a1.config_version, snap_a0.config_version);

        let snap_b0 = get_repo_identity(
            &handle_b,
            RepoIdentityRequest {
                repo_id: handle_b.repo_id().to_string(),
            },
        )
        .await
        .expect("repo-b snapshot");
        let repo_b_cfg_before =
            fs::read(handle_b.common_dir().join("config")).expect("read repo-b config");

        let mismatch_dir_err = set_repo_identity(
            &handle_a,
            RepoIdentityUpdateRequest {
                repo_id: handle_a.repo_id().to_string(),
                operation_id: "op-id-mismatch-dir".to_string(),
                expected_config_version: snap_a1.config_version.clone(),
                expected_common_git_dir_path: snap_b0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Wrong Repo Overwrite".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
        )
        .await
        .expect_err("mismatched expectedCommonGitDirPath must return StaleState");
        assert_eq!(mismatch_dir_err.code, AppErrorCode::StaleState);
        assert_eq!(
            fs::read(handle_a.common_dir().join("config")).expect("re-read repo-a config"),
            cfg_after_external
        );
        assert_eq!(
            fs::read(handle_b.common_dir().join("config")).expect("re-read repo-b config"),
            repo_b_cfg_before
        );
    });
}

#[test]
fn repo_identity_partial_failure_reports_truthful_results_and_readback_snapshot() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-id-partial-fail",
                "[user]\n\tname = Global User\n\temail = global@turret.example\n[commit]\n\tgpgSign = true\n",
            );
            let repo_dir = env.init_clean_repo("repo-partial");
            let mgr = env.new_manager();
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-partial");

            let global_before = env.global_config_bytes();
            let index_before = fs::read(handle.git_dir().join("index")).expect("read index");
            let snap0 = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial snapshot");

            // 1. 中途锁冲突部分失败：user.name 写入成功后注入真实外部 .git/config.lock，
            //    导致 commit.gpgSign 写入返回 ExternalLock；最终返回 Ok 且逐项如实汇报 + 回读最新真实快照
            let lock_path = handle.common_dir().join("config.lock");
            let lock_path_for_hook = lock_path.clone();
            let hook: IdentityAfterFieldHook = Box::new(move |field| {
                if field == RepoIdentityField::UserName {
                    fs::write(&lock_path_for_hook, b"external-config-lock-sentinel")
                        .expect("create external config.lock sentinel");
                }
            });

            let partial_resp = set_repo_identity_internal(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-id-partial-lock".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Partial Alice".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Disabled,
                    },
                },
                Some(hook),
            )
            .await
            .expect("partial failure must return structured Ok response with readback snapshot");

            assert!(!partial_resp.all_succeeded);
            assert_eq!(partial_resp.results.len(), 3);
            assert!(partial_resp.results[0].succeeded);
            assert!(partial_resp.results[0].error.is_none());
            assert!(partial_resp.results[1].succeeded);
            assert_eq!(partial_resp.results[1].requested_op, RepoIdentityPatchOp::Keep);
            assert!(!partial_resp.results[2].succeeded);
            let gpg_err = partial_resp.results[2]
                .error
                .as_ref()
                .expect("failed gpgSign result must carry structured error");
            assert_eq!(gpg_err.code, AppErrorCode::ExternalLock);
            assert!(gpg_err.retryable);
            assert!(gpg_err
                .details
                .as_ref()
                .and_then(|d| d.get("lockPath"))
                .and_then(serde_json::Value::as_str)
                .is_some());

            // 回读快照必须真实反映：user.name 已生效且 configVersion 推进，commit.gpgSign 保持原继承状态
            assert_ne!(partial_resp.snapshot.config_version, snap0.config_version);
            assert_eq!(
                partial_resp.snapshot.user_name.local_value.as_deref(),
                Some("Partial Alice")
            );
            assert_eq!(partial_resp.snapshot.gpg_sign.local_setting, GpgSignSetting::Inherit);
            assert_eq!(partial_resp.snapshot.gpg_sign.effective_enabled, Some(true));
            assert_eq!(
                fs::read(&lock_path).expect("external config.lock must remain untouched"),
                b"external-config-lock-sentinel"
            );

            // 2. 公开入口 set_repo_identity 在外部 config.lock 持续存在时如实回报所有非 keep 项失败且不破坏原配置与锁文件
            let cfg_before_second =
                fs::read(handle.common_dir().join("config")).expect("read config before second");
            let locked_resp = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-id-all-locked".to_string(),
                    expected_config_version: partial_resp.snapshot.config_version.clone(),
                    expected_common_git_dir_path: partial_resp.snapshot.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Blocked Alice".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Clear,
                },
            )
            .await
            .expect("locked set_repo_identity must return structured Ok with field errors");
            assert!(!locked_resp.all_succeeded);
            assert!(!locked_resp.results[0].succeeded);
            assert_eq!(
                locked_resp.results[0].error.as_ref().map(|e| e.code),
                Some(AppErrorCode::ExternalLock)
            );
            assert!(locked_resp.results[1].succeeded);
            assert!(!locked_resp.results[2].succeeded);
            assert_eq!(
                locked_resp.results[2].error.as_ref().map(|e| e.code),
                Some(AppErrorCode::ExternalLock)
            );
            assert_eq!(
                fs::read(handle.common_dir().join("config")).expect("re-read config"),
                cfg_before_second
            );
            assert_eq!(
                fs::read(&lock_path).expect("config.lock must never be deleted by client"),
                b"external-config-lock-sentinel"
            );

            fs::remove_file(&lock_path).expect("cleanup test config.lock");

            // 3. 只读本地配置文件场景（跨平台 set_readonly(true)，测试后恢复可写）：
            //    验证只读配置阻止覆写并如实逐项报错 + 回读原状态
            let config_path = handle.common_dir().join("config");
            let cfg_before_readonly = fs::read(&config_path).expect("read config before readonly");
            let orig_perms = fs::metadata(&config_path).expect("stat config").permissions();
            let mut ro_perms = orig_perms.clone();
            ro_perms.set_readonly(true);
            fs::set_permissions(&config_path, ro_perms).expect("set local config readonly");

            let ro_resp = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-id-readonly-cfg".to_string(),
                    expected_config_version: locked_resp.snapshot.config_version.clone(),
                    expected_common_git_dir_path: locked_resp.snapshot.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Readonly Blocked".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Set {
                        value: GpgSignSetting::Disabled,
                    },
                },
            )
            .await;

            // 无论断言结果如何先恢复原始可写权限，确保临时目录 Drop 干净回收且不触发 set_readonly(false)
            fs::set_permissions(&config_path, orig_perms).expect("restore local config writable");

            let ro_resp =
                ro_resp.expect("readonly local config must return structured Ok with field errors");
            assert!(!ro_resp.all_succeeded);
            assert!(!ro_resp.results[0].succeeded);
            assert_eq!(
                ro_resp.results[0].error.as_ref().map(|e| e.code),
                Some(AppErrorCode::IoError)
            );
            assert!(ro_resp.results[1].succeeded);
            assert!(!ro_resp.results[2].succeeded);
            assert_eq!(
                ro_resp.results[2].error.as_ref().map(|e| e.code),
                Some(AppErrorCode::IoError)
            );
            assert_eq!(ro_resp.snapshot.config_version, locked_resp.snapshot.config_version);
            assert_eq!(
                fs::read(&config_path).expect("re-read config after readonly rejection"),
                cfg_before_readonly
            );

            assert_eq!(env.global_config_bytes(), global_before);
            assert_eq!(
                fs::read(handle.git_dir().join("index")).expect("re-read index"),
                index_before
            );
        });
}

#[test]
fn d_r1_p0_01_identity_write_rejects_symlink_config_and_mid_write_symlink_swap() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-id-p0-01-symlink",
                "[user]\n\tname = Global Original\n\temail = global@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-symlink-cfg");
            let other_repo_dir = env.init_clean_repo("repo-decoy-other");

            // 独立模拟全局配置诱饵（与测试进程全局配置分离）和另一独立仓库配置诱饵
            let decoy_external_cfg = env.root_dir.join("decoy-simulated-global.gitconfig");
            let decoy_external_bytes =
                b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n[user]\n\tname = External Decoy Name\n";
            fs::write(&decoy_external_cfg, decoy_external_bytes)
                .expect("write external decoy gitconfig");

            let mgr = env.new_manager();
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-symlink-cfg");
            let (other_handle, _) = mgr
                .open_repo_handle(&other_repo_dir, None)
                .await
                .expect("open repo-decoy-other");
            let other_cfg_path = other_handle.common_dir().join("config");
            let other_cfg_before = fs::read(&other_cfg_path).expect("read other repo config");

            // 1a（RES-R1-P1-05 裁定二，强制无条件执行）：将 common_dir/config 替换为指向模拟外部全局配置的文件符号链接
            let local_cfg_path = handle.common_dir().join("config");
            let backup_cfg_bytes = fs::read(&local_cfg_path).expect("backup original local config");
            fs::remove_file(&local_cfg_path).expect("remove original local config");
            let CreatedTestLink::FileSymlink(linked_target) =
                create_test_file_symlink(&decoy_external_cfg, &local_cfg_path)
            else {
                panic!("expected FileSymlink for decoy_external_cfg");
            };
            let observed_target =
                fs::read_link(&local_cfg_path).expect("read_link on file symlink config");
            assert_eq!(observed_target, linked_target);
            let snap_link = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read snapshot with file-symlinked config");
            let err = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-p0-01-symlink-write".to_string(),
                    expected_config_version: snap_link.config_version.clone(),
                    expected_common_git_dir_path: snap_link.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Escape Via Symlink".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("writing through file-symlinked .git/config must be rejected");
            assert_eq!(err.code, AppErrorCode::IoError);
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_symlink")
            );
            assert_eq!(
                fs::read(&decoy_external_cfg).expect("re-read external decoy config"),
                decoy_external_bytes,
                "external decoy config behind file symlink must remain byte-for-byte untouched"
            );
            remove_test_link_entry(&local_cfg_path);

            // 1b（I-R2-P1-10 全平台必跑）：将 common_dir/config 替换为指向真实外部诱饵目录的重解析点/目录符号链接，按实际指向对象核对
            let decoy_cfg_dir = env.root_dir.join("decoy-config-reparse-dir");
            fs::create_dir_all(&decoy_cfg_dir).expect("create decoy config reparse dir");
            let decoy_cfg_dir_sentinel = decoy_cfg_dir.join("sentinel.cfg");
            let decoy_cfg_dir_bytes = b"[user]\n\tname = Decoy Dir Sentinel Untouched\n";
            fs::write(&decoy_cfg_dir_sentinel, decoy_cfg_dir_bytes)
                .expect("write decoy config dir sentinel");
            let dir_link =
                create_test_directory_reparse_or_symlink(&decoy_cfg_dir, &local_cfg_path);
            let CreatedTestLink::DirectoryReparse(linked_dir_target) = dir_link else {
                panic!("expected DirectoryReparse for decoy config dir");
            };
            assert_eq!(linked_dir_target, decoy_cfg_dir);
            let _ = fs::read_link(&local_cfg_path)
                .expect("read_link on directory reparse config must succeed without skipping");
            let dir_link_config_version =
                compute_identity_config_version_async(handle.git_dir(), handle.common_dir())
                    .await
                    .expect("compute configVersion for directory-reparse config without deref");
            let dir_err = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-p0-01-dir-reparse-write".to_string(),
                    expected_config_version: dir_link_config_version,
                    expected_common_git_dir_path: handle.common_dir().to_string_lossy().into_owned(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Escape Via Dir Reparse".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("writing through directory-reparse .git/config must be rejected");
            assert_eq!(dir_err.code, AppErrorCode::IoError);
            assert_eq!(
                dir_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_symlink")
            );
            assert_eq!(
                fs::read(&decoy_cfg_dir_sentinel).expect("re-read decoy dir sentinel"),
                decoy_cfg_dir_bytes,
                "sentinel inside directory reparse target must remain untouched"
            );

            // 2. 恢复正常本地配置文件并解除目录重解析点引起的重扫恢复标记，在 user.name 写完后、user.email 写入前将 config 替换为指向另一仓库配置的符号链接（Windows 无文件链接特权时指向显式目录重解析点）
            remove_test_link_entry(&local_cfg_path);
            fs::write(&local_cfg_path, &backup_cfg_bytes).expect("restore regular local config");
            let _ = handle
                .recover_snapshot(None)
                .await
                .expect("recover handle after dir-reparse config rescan failure");

            let snap_regular = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read regular config snapshot");

            // 2a（RES-R1-P1-05 裁定二，强制无条件执行）：中途替换为文件符号链接（指向另一仓库 config）
            let swap_cfg_path = local_cfg_path.clone();
            let swap_target_other = other_cfg_path.clone();
            let swap_hook: IdentityAfterFieldHook = Box::new(move |field| {
                if field == RepoIdentityField::UserName {
                    fs::remove_file(&swap_cfg_path)
                        .expect("remove local config mid-write before file symlink swap");
                    let _ = create_test_file_symlink(&swap_target_other, &swap_cfg_path);
                }
            });

            let mid_resp = set_repo_identity_internal(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-p0-01-mid-write-swap".to_string(),
                    expected_config_version: snap_regular.config_version.clone(),
                    expected_common_git_dir_path: snap_regular.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "First Field OK".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "must-not-write-other-repo@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                Some(swap_hook),
            )
            .await
            .expect("mid-write file symlink swap returns structured partial failure response");

            assert!(!mid_resp.all_succeeded);
            assert!(!mid_resp.results[1].succeeded);
            assert_eq!(
                mid_resp.results[1]
                    .error
                    .as_ref()
                    .and_then(|e| e.details.as_ref())
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_symlink")
            );
            assert_eq!(
                fs::read(&other_cfg_path).expect("re-read other repo config"),
                other_cfg_before,
                "another repository config targeted by mid-write file symlink must remain 100% untouched"
            );
            remove_test_link_entry(&local_cfg_path);
            fs::write(&local_cfg_path, &backup_cfg_bytes)
                .expect("restore regular config after mid-write file symlink swap");
            let _ = handle.recover_snapshot(None).await.expect("recover handle");

            // 2b（RES-R1-P1-05 裁定二，独立强制执行）：中途替换为目录重解析点（指向外部诱饵目录）
            let snap_regular_dir = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read regular config snapshot before dir reparse mid-write swap");
            let swap_decoy_dir = env.root_dir.join("mid-write-swap-decoy-dir");
            fs::create_dir_all(&swap_decoy_dir).expect("create mid-write swap decoy dir");
            let swap_decoy_sentinel = swap_decoy_dir.join("sentinel.cfg");
            let swap_decoy_sentinel_bytes = b"[user]\n\tname = Mid Write Swap Dir Untouched\n";
            fs::write(&swap_decoy_sentinel, swap_decoy_sentinel_bytes)
                .expect("write mid-write swap dir sentinel");
            let swap_cfg_path_dir = local_cfg_path.clone();
            let swap_decoy_dir_hook = swap_decoy_dir.clone();
            let swap_dir_hook: IdentityAfterFieldHook = Box::new(move |field| {
                if field == RepoIdentityField::UserName {
                    fs::remove_file(&swap_cfg_path_dir)
                        .expect("remove local config mid-write before dir reparse swap");
                    let _ = create_test_directory_reparse_or_symlink(
                        &swap_decoy_dir_hook,
                        &swap_cfg_path_dir,
                    );
                }
            });
            let mid_dir_err = set_repo_identity_internal(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-p0-01-mid-write-dir-swap".to_string(),
                    expected_config_version: snap_regular_dir.config_version.clone(),
                    expected_common_git_dir_path: snap_regular_dir.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "First Field OK Dir".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "must-not-write-dir-reparse@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                Some(swap_dir_hook),
            )
            .await
            .expect_err("mid-write dir reparse swap makes .git/config a directory so readback fails closed with structured details");
            let mid_dir_details = mid_dir_err
                .details
                .as_ref()
                .expect("mid-write dir reparse swap must attach structured details");
            assert_eq!(
                mid_dir_details
                    .get("reason")
                    .and_then(serde_json::Value::as_str),
                Some("identity_post_write_failure")
            );
            assert_eq!(
                mid_dir_details
                    .get("allSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(false)
            );
            assert_eq!(
                mid_dir_details
                    .get("anyConfigMutated")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                mid_dir_details
                    .get("needsRecovery")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            let field_results = mid_dir_details
                .get("fieldResults")
                .and_then(serde_json::Value::as_array)
                .expect("structured details must preserve per-field results");
            assert_eq!(field_results.len(), 3);
            assert_eq!(
                field_results[0]
                    .get("succeeded")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                field_results[1]
                    .get("succeeded")
                    .and_then(serde_json::Value::as_bool),
                Some(false)
            );
            assert_eq!(
                field_results[1]
                    .get("error")
                    .and_then(|e| e.get("details"))
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_symlink")
            );
            assert!(
                handle.needs_recovery(),
                "mid-write dir reparse swap post-write readback failure must mark handle needs_recovery"
            );
            assert_eq!(
                fs::read(&swap_decoy_sentinel).expect("re-read mid-write swap decoy dir sentinel"),
                swap_decoy_sentinel_bytes,
                "mid-write swap decoy dir sentinel must remain 100% untouched"
            );
            remove_test_link_entry(&local_cfg_path);
            fs::write(&local_cfg_path, &backup_cfg_bytes)
                .expect("restore regular config after mid-write swap test");
            let _ = handle.recover_snapshot(None).await.expect("recover handle after dir reparse swap");
        });
}

#[test]
fn d_r1_p1_02_identity_snapshot_rejects_persistent_concurrent_drift_with_stale_state() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-id-p1-02-drift",
            "[user]\n\tname = Global Base\n",
        );
        let repo_dir = env.init_clean_repo("repo-drift");
        env.git_ok(
            &repo_dir,
            &["config", "--local", "user.name", "Initial Name"],
        );

        let mgr = env.new_manager();
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-drift");

        let runner = ProcessRunner::new(handle.env_state().clone());
        let extra_envs = handle.git_env_overrides();
        let target = IdentityGitTarget {
            worktree_root: handle.worktree_root(),
            git_dir: handle.git_dir(),
            common_dir: handle.common_dir(),
            extra_envs: &extra_envs,
        };

        // 连续每一轮在读取 user.name 后修改本地配置，验证重试耗尽后必返 StaleState，绝不放行错位快照
        let repo_for_hook = repo_dir.clone();
        let env_state_for_hook = handle.env_state().clone();
        let envs_for_hook = extra_envs.clone();
        let mut hook: IdentityAfterReadNameHook = Box::new(move |attempt| {
            let next_name = format!("Drifted Name Attempt {attempt}");
            let out = build_isolated_test_git_cmd(
                &env_state_for_hook,
                &repo_for_hook,
                &["config", "--local", "user.name", &next_name],
                &envs_for_hook,
            )
            .output()
            .expect("mutate local config during snapshot read");
            assert!(out.status.success());
        });

        let err = read_repo_identity_snapshot_core(
            &runner,
            handle.repo_id(),
            &target,
            Some(hook.as_mut()),
        )
        .await
        .expect_err("persistent drift across all read attempts must return StaleState");
        assert_eq!(err.code, AppErrorCode::StaleState);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("identity_snapshot_concurrent_drift")
        );
    });
}

#[test]
fn d_r1_p1_03_shared_worktree_concurrent_identity_writes_serialize_and_block_mid_write_drift() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime for concurrent worktree test");

    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-id-p1-03-concurrent-wt",
            "[user]\n\tname = Global Shared\n\temail = global@turret.example\n",
        );
        let main_repo = env.init_clean_repo("main-shared");
        let wt_dir = env.root_dir.join("linked-shared-wt");
        env.git_ok(
            &main_repo,
            &[
                "worktree",
                "add",
                "-b",
                "feat/shared-id",
                &wt_dir.to_string_lossy(),
            ],
        );

        let mgr = env.new_manager();
        let (main_handle, _) = mgr
            .open_repo_handle(&main_repo, None)
            .await
            .expect("open main-shared");
        let (wt_handle, _) = mgr
            .open_repo_handle(&wt_dir, None)
            .await
            .expect("open linked-shared-wt");
        assert_ne!(main_handle.repo_id(), wt_handle.repo_id());
        assert_eq!(main_handle.common_dir(), wt_handle.common_dir());

        // 1. 主仓与 linked worktree 同时读取同一初始 configVersion，随后并发写入不同 user.name
        let snap_main = get_repo_identity(
            &main_handle,
            RepoIdentityRequest {
                repo_id: main_handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read main snapshot");
        let snap_wt = get_repo_identity(
            &wt_handle,
            RepoIdentityRequest {
                repo_id: wt_handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read worktree snapshot");
        assert_eq!(snap_main.config_version, snap_wt.config_version);

        let h_main = Arc::clone(&main_handle);
        let h_wt = Arc::clone(&wt_handle);
        let req_main = RepoIdentityUpdateRequest {
            repo_id: h_main.repo_id().to_string(),
            operation_id: "op-p1-03-main".to_string(),
            expected_config_version: snap_main.config_version.clone(),
            expected_common_git_dir_path: snap_main.common_git_dir_path.clone(),
            user_name: StringFieldPatch::Set {
                value: "Main Window Author".to_string(),
            },
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        };
        let req_wt = RepoIdentityUpdateRequest {
            repo_id: h_wt.repo_id().to_string(),
            operation_id: "op-p1-03-wt".to_string(),
            expected_config_version: snap_wt.config_version.clone(),
            expected_common_git_dir_path: snap_wt.common_git_dir_path.clone(),
            user_name: StringFieldPatch::Set {
                value: "Worktree Window Author".to_string(),
            },
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        };

        let t1 = tokio::spawn(async move { set_repo_identity(&h_main, req_main).await });
        let t2 = tokio::spawn(async move { set_repo_identity(&h_wt, req_wt).await });
        let r1 = t1.await.expect("join main identity write");
        let r2 = t2.await.expect("join worktree identity write");

        // 必须恰好一个成功、另一个返回 StaleState，绝不允许两者双成功互相静默覆盖
        let (winner_name, loser_err) = match (r1, r2) {
            (Ok(ok), Err(err)) => {
                assert!(ok.all_succeeded);
                (
                    ok.snapshot
                        .user_name
                        .local_value
                        .expect("winner must set local user.name"),
                    err,
                )
            }
            (Err(err), Ok(ok)) => {
                assert!(ok.all_succeeded);
                (
                    ok.snapshot
                        .user_name
                        .local_value
                        .expect("winner must set local user.name"),
                    err,
                )
            }
            (Ok(a), Ok(b)) => {
                panic!("concurrent shared-worktree writes must NOT both succeed: a={a:?}, b={b:?}");
            }
            (Err(a), Err(b)) => {
                panic!("one concurrent shared-worktree write must succeed: a={a:?}, b={b:?}");
            }
        };
        assert_eq!(loser_err.code, AppErrorCode::StaleState);

        let final_snap = get_repo_identity(
            &main_handle,
            RepoIdentityRequest {
                repo_id: main_handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read final snapshot after concurrent writes");
        assert_eq!(
            final_snap.user_name.local_value.as_deref(),
            Some(winner_name.as_str())
        );

        // 2. 同请求内字段 1（user.name）写完后、字段 2（user.email）写前发生外部修改，字段 2 必须被拒绝而非覆盖外部修改
        let main_for_hook = main_repo.clone();
        let env_state_for_hook = main_handle.env_state().clone();
        let envs_for_hook = main_handle.git_env_overrides();
        let mid_drift_hook: IdentityAfterFieldHook = Box::new(move |field| {
            if field == RepoIdentityField::UserName {
                let out = build_isolated_test_git_cmd(
                    &env_state_for_hook,
                    &main_for_hook,
                    &[
                        "config",
                        "--local",
                        "user.email",
                        "external-mid-drift@turret.local",
                    ],
                    &envs_for_hook,
                )
                .output()
                .expect("external mid-write email modification");
                assert!(out.status.success());
            }
        });

        let mid_drift_resp = set_repo_identity_internal(
            &main_handle,
            RepoIdentityUpdateRequest {
                repo_id: main_handle.repo_id().to_string(),
                operation_id: "op-p1-03-mid-drift".to_string(),
                expected_config_version: final_snap.config_version.clone(),
                expected_common_git_dir_path: final_snap.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Mid Drift Name".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "must-not-overwrite-external@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            Some(mid_drift_hook),
        )
        .await
        .expect("mid-write drift returns structured partial failure response");

        assert!(!mid_drift_resp.all_succeeded);
        assert!(mid_drift_resp.results[0].succeeded);
        assert!(!mid_drift_resp.results[1].succeeded);
        assert_eq!(
            mid_drift_resp.results[1].error.as_ref().map(|e| e.code),
            Some(AppErrorCode::StaleState)
        );
        assert_eq!(
            mid_drift_resp.snapshot.user_email.local_value.as_deref(),
            Some("external-mid-drift@turret.local"),
            "external email change during mid-write must not be overwritten"
        );
    });
}

#[test]
fn d_r1_p1_04_identity_post_write_value_mismatch_and_readback_failure_preserve_field_details() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-id-p1-04-truthful",
            "[user]\n\tname = Global Truth\n\temail = truth@turret.example\n",
        );
        let repo_dir = env.init_clean_repo("repo-truthful");
        let mgr = env.new_manager();
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-truthful");

        let snap0 = get_repo_identity(
            &handle,
            RepoIdentityRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read initial snapshot");

        // 1. 写完三项后、最终回读前外部将 user.name 改写成另一值：必须报告 all_succeeded=false 与 post_write_value_mismatch
        let repo_for_tamper = repo_dir.clone();
        let env_state_for_tamper = handle.env_state().clone();
        let envs_for_tamper = handle.git_env_overrides();
        let tamper_hook: IdentityAfterFieldHook = Box::new(move |field| {
            if field == RepoIdentityField::GpgSign {
                let out = build_isolated_test_git_cmd(
                    &env_state_for_tamper,
                    &repo_for_tamper,
                    &["config", "--local", "user.name", "Externally Tampered Name"],
                    &envs_for_tamper,
                )
                .output()
                .expect("externally tamper user.name before readback");
                assert!(out.status.success());
            }
        });

        let tampered_resp = set_repo_identity_internal(
            &handle,
            RepoIdentityUpdateRequest {
                repo_id: handle.repo_id().to_string(),
                operation_id: "op-p1-04-tamper".to_string(),
                expected_config_version: snap0.config_version.clone(),
                expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Requested Alice".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "requested@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            Some(tamper_hook),
        )
        .await
        .expect("post-write tampered readback returns structured response");

        assert!(
            !tampered_resp.all_succeeded,
            "post-write value mismatch must NOT report all_succeeded=true"
        );
        assert!(!tampered_resp.results[0].succeeded);
        assert_eq!(
            tampered_resp.results[0]
                .error
                .as_ref()
                .and_then(|e| e.details.as_ref())
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("post_write_value_mismatch")
        );
        assert!(tampered_resp.results[1].succeeded);
        assert_eq!(
            tampered_resp.snapshot.user_name.local_value.as_deref(),
            Some("Externally Tampered Name")
        );

        // 2. 写后回读异常（在写完后将 .git/config 损坏为非普通文件目录以触发最终回读失败）：
        //    返回的 AppError.details 必须完整保留已写入字段、失败字段与恢复建议，绝不丢失逐项结果
        let snap1 = get_repo_identity(
            &handle,
            RepoIdentityRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read snapshot before readback failure test");

        let cfg_path = handle.common_dir().join("config");
        let saved_cfg = fs::read(&cfg_path).expect("backup config before readback fail test");
        let cfg_for_break = cfg_path.clone();
        let break_readback_hook: IdentityAfterFieldHook = Box::new(move |field| {
            if field == RepoIdentityField::GpgSign {
                fs::remove_file(&cfg_for_break).expect("remove config before replacing with dir");
                fs::create_dir(&cfg_for_break).expect("replace config with dir to fail readback");
            }
        });

        let readback_err = set_repo_identity_internal(
            &handle,
            RepoIdentityUpdateRequest {
                repo_id: handle.repo_id().to_string(),
                operation_id: "op-p1-04-readback-fail".to_string(),
                expected_config_version: snap1.config_version.clone(),
                expected_common_git_dir_path: snap1.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Committed Before Readback Fail".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            Some(break_readback_hook),
        )
        .await
        .expect_err("broken readback must return structured AppError with preserved field results");

        // 立即恢复配置文件以便临时目录干净回收
        let _ = fs::remove_dir(&cfg_path);
        let _ = fs::write(&cfg_path, &saved_cfg);

        let details = readback_err
            .details
            .as_ref()
            .expect("readback error must carry details with preserved fieldResults");
        assert_eq!(
            details.get("reason").and_then(serde_json::Value::as_str),
            Some("identity_post_write_failure")
        );
        assert_eq!(
            details.get("stage").and_then(serde_json::Value::as_str),
            Some("post_write_identity_readback")
        );
        assert_eq!(
            details
                .get("succeededFields")
                .and_then(serde_json::Value::as_array)
                .map(|arr| arr
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["user.name"])
        );
        assert!(details
            .get("fieldResults")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|arr| arr.len() == 3));
        assert!(details
            .get("recoveryHint")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty()));
    });
}

/// D-R2-P0-01：独立验证 `.git/config.lock` 为指向仓外诱饵的符号链接、悬空符号链接与目录类型时均在写前直接拒绝，
/// 外部诱饵与本地 `.git/config` 字节 100% 不变；同时验证计算版本哈希不跟随符号链接读取仓外内容
#[test]
fn d_r2_p0_01_identity_write_rejects_config_lock_symlink_dangling_and_target_decoy() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-d-r2-p0-01-lock-guard",
                "[user]\n\tname = Global Lock Guard\n\temail = global-lock@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-lock-guard");
            let mgr = env.new_manager();
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-lock-guard");

            let local_cfg = handle.common_dir().join("config");
            let local_lock = handle.common_dir().join("config.lock");
            let cfg_before = fs::read(&local_cfg).expect("read local config before lock test");

            let snap0 = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial identity snapshot");

            // 1. config.lock 为目录（非常规文件）时必须以 local_config_lock_invalid_type 拒绝
            fs::create_dir(&local_lock).expect("create dir config.lock");
            let dir_lock_err = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-d-r2-p0-01-dir-lock".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Write Dir Lock".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("directory config.lock must be rejected before write");
            assert_eq!(dir_lock_err.code, AppErrorCode::IoError);
            assert_eq!(
                dir_lock_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_lock_invalid_type")
            );
            assert_eq!(
                fs::read(&local_cfg).expect("re-read config after dir lock reject"),
                cfg_before
            );
            fs::remove_dir(&local_lock).expect("remove dir config.lock");

            // 2a（RES-R1-P1-05 裁定二，强制无条件执行）：config.lock 为文件符号链接与悬空文件符号链接
            let decoy_lock_target = env.root_dir.join("decoy-outside-lock-target.txt");
            let decoy_bytes = b"DECOY_LOCK_TARGET_MUST_NOT_CHANGE\n";
            fs::write(&decoy_lock_target, decoy_bytes).expect("write decoy lock target");

            let _ = create_test_file_symlink(&decoy_lock_target, &local_lock);
            let _ = fs::read_link(&local_lock)
                .expect("read_link on file-symlink config.lock must succeed");
            let err_link = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-d-r2-p0-01-lock-file-symlink".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Follow File Lock Symlink".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("file symlink config.lock must be rejected");
            assert_eq!(err_link.code, AppErrorCode::IoError);
            assert_eq!(
                err_link
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_lock_symlink")
            );
            assert_eq!(
                fs::read(&decoy_lock_target).expect("re-read decoy lock target"),
                decoy_bytes
            );
            assert_eq!(
                fs::read(&local_cfg).expect("re-read local config after file lock symlink"),
                cfg_before
            );
            remove_test_link_entry(&local_lock);

            // 悬空文件符号链接 config.lock
            let missing_target = env.root_dir.join("nonexistent-dangling-lock-target.txt");
            let _ = create_test_file_symlink(&missing_target, &local_lock);
            let err_dangling = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-d-r2-p0-01-lock-dangling-file".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Follow Dangling File Lock".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("dangling file symlink config.lock must be rejected");
            assert_eq!(err_dangling.code, AppErrorCode::IoError);
            assert_eq!(
                err_dangling
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_lock_symlink")
            );
            assert!(!missing_target.exists());
            remove_test_link_entry(&local_lock);

            // 2b（全平台必跑）：config.lock 为显式目录重解析点与悬空目录重解析点
            let decoy_lock_dir = env.root_dir.join("decoy-outside-lock-dir");
            fs::create_dir_all(&decoy_lock_dir).expect("create decoy lock dir");
            let decoy_lock_dir_sentinel = decoy_lock_dir.join("sentinel.txt");
            let decoy_lock_dir_bytes = b"DECOY_LOCK_DIR_SENTINEL\n";
            fs::write(&decoy_lock_dir_sentinel, decoy_lock_dir_bytes)
                .expect("write decoy lock dir sentinel");
            let _ = create_test_directory_reparse_or_symlink(&decoy_lock_dir, &local_lock);
            let _ = fs::read_link(&local_lock)
                .expect("read_link on dir-reparse config.lock must succeed");
            let err_dir_link = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-d-r2-p0-01-lock-dir-reparse".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Follow Dir Lock Reparse".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("directory reparse config.lock must be rejected");
            assert_eq!(err_dir_link.code, AppErrorCode::IoError);
            assert_eq!(
                err_dir_link
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_lock_symlink")
            );
            assert_eq!(
                fs::read(&decoy_lock_dir_sentinel).expect("re-read decoy lock dir sentinel"),
                decoy_lock_dir_bytes
            );
            assert_eq!(
                fs::read(&local_cfg).expect("re-read local config after dir lock reparse"),
                cfg_before
            );
            remove_test_link_entry(&local_lock);

            let dangling_lock_dir = env.root_dir.join("dangling-lock-dir-target");
            fs::create_dir_all(&dangling_lock_dir).expect("create temporary dangling lock dir");
            let _ = create_test_directory_reparse_or_symlink(&dangling_lock_dir, &local_lock);
            fs::remove_dir(&dangling_lock_dir).expect("remove target dir to make dangling reparse");
            let err_dangling_dir = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-d-r2-p0-01-lock-dangling-dir".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Follow Dangling Dir Lock".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("dangling dir reparse config.lock must be rejected");
            assert_eq!(err_dangling_dir.code, AppErrorCode::IoError);
            assert_eq!(
                err_dangling_dir
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_lock_symlink")
            );
            assert!(!dangling_lock_dir.exists());
            remove_test_link_entry(&local_lock);

            // 3（RES-R1-P1-05 裁定二，强制无条件执行）. 分别验证 .git/config 为文件符号链接与目录重解析点时，compute_identity_config_version_async 均不跟随读取目标内容
            let external_target = env.root_dir.join("external-version-target.cfg");
            fs::write(&external_target, b"[user]\n\tname = Before\n")
                .expect("write external version target");
            fs::remove_file(&local_cfg).expect("remove regular config");
            let _ = create_test_file_symlink(&external_target, &local_cfg);
            let ver_a =
                compute_identity_config_version_async(handle.git_dir(), handle.common_dir())
                    .await
                    .expect("compute version for file symlink config A");
            fs::write(&external_target, b"[user]\n\tname = ExternalTargetMutated\n")
                .expect("mutate external target bytes");
            let ver_b =
                compute_identity_config_version_async(handle.git_dir(), handle.common_dir())
                    .await
                    .expect("compute version for file symlink config B");
            assert_eq!(
                ver_a, ver_b,
                "configVersion calculation must not dereference or read file symlink target bytes"
            );
            remove_test_link_entry(&local_cfg);

            let external_ver_dir = env.root_dir.join("external-version-target-dir");
            fs::create_dir_all(&external_ver_dir).expect("create external version dir");
            let external_ver_sentinel = external_ver_dir.join("sentinel.cfg");
            fs::write(&external_ver_sentinel, b"[user]\n\tname = DirBefore\n")
                .expect("write external version dir sentinel");
            let _ = create_test_directory_reparse_or_symlink(&external_ver_dir, &local_cfg);
            let ver_dir_a =
                compute_identity_config_version_async(handle.git_dir(), handle.common_dir())
                    .await
                    .expect("compute version for dir reparse config A");
            fs::write(
                &external_ver_sentinel,
                b"[user]\n\tname = DirTargetMutatedLongerPayload\n",
            )
            .expect("mutate external version dir sentinel");
            let ver_dir_b =
                compute_identity_config_version_async(handle.git_dir(), handle.common_dir())
                    .await
                    .expect("compute version for dir reparse config B");
            assert_eq!(
                ver_dir_a, ver_dir_b,
                "configVersion calculation must not dereference or inspect directory reparse target contents"
            );
            remove_test_link_entry(&local_cfg);
            fs::write(&local_cfg, &cfg_before).expect("restore regular config");
        });
}

/// D-R2-P1-01 & I-R1-P1-01 & I-R1-P1-06：全平台（含 Windows 原生 git.exe 间谍）分阶段审计 stage / commit / clone cleanup
/// 拉起的每一次真实 Git 子进程的阶段覆盖、工作目录与完整受控隔离环境（HOME / USERPROFILE / XDG_CONFIG_HOME / GIT_CONFIG_GLOBAL / GIT_CONFIG_NOSYSTEM=1）
#[test]
fn d_r2_p1_01_stage_commit_and_clone_cleanup_probes_never_read_host_gitconfig() {
    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AuditedGitSpawn {
        cwd: String,
        argv: Vec<String>,
        home: String,
        userprofile: String,
        xdg: String,
        global: String,
        system: String,
        nosystem: String,
        inner_create_no_window: bool,
    }

    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-d-r2-p1-01-env-audit",
                "[user]\n\tname = Isolated Env Audit\n\temail = iso-audit@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-env-audit");
            let env_log_path = env.root_dir.join("git-child-env-audit.jsonl");
            fs::write(&env_log_path, b"").expect("initialize audit jsonl");

            let real_git = env.env_state.resolve_git_program(None);
            let spy_bin_dir = env.root_dir.join("spy-git-bin");
            fs::create_dir_all(&spy_bin_dir).expect("create spy git bin dir");
            let spy_exe_name = if platform::current_platform() == PlatformTarget::Windows {
                "git.exe"
            } else {
                "git"
            };
            let wrapper_path = spy_bin_dir.join(spy_exe_name);
            fs::write(&wrapper_path, build_cross_platform_git_spy_binary_bytes())
                .expect("write native cross-platform git spy binary");
            if platform::current_platform() != PlatformTarget::Windows {
                platform::set_executable_permissions(&wrapper_path)
                    .expect("chmod native git spy binary");
            }
            fs::write(
                spy_bin_dir.join("git_spy.cfg"),
                format!("{real_git}\n{}\n", env_log_path.display()),
            )
            .expect("write git_spy.cfg");

            let spy_env_state = EnvFixState::with_prepended_path_for_test(spy_bin_dir);
            assert_eq!(
                Path::new(&spy_env_state.resolve_git_program(None)),
                wrapper_path.as_path(),
                "spy EnvFixState must resolve cross-platform native git spy binary"
            );

            let read_entries = || -> Vec<AuditedGitSpawn> {
                fs::read_to_string(&env_log_path)
                    .expect("read git spy jsonl")
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|line| {
                        serde_json::from_str::<AuditedGitSpawn>(line)
                            .unwrap_or_else(|e| panic!("parse spy entry '{line}': {e}"))
                    })
                    .collect()
            };

            let expected_home = path_for_git_env(&env.root_dir.join("home"))
                .to_string_lossy()
                .into_owned();
            let expected_xdg = path_for_git_env(&env.root_dir.join("xdg"))
                .to_string_lossy()
                .into_owned();
            let expected_global = path_for_git_env(&env.global_gitconfig)
                .to_string_lossy()
                .into_owned();
            let expected_system = path_for_git_env(&env.system_gitconfig)
                .to_string_lossy()
                .into_owned();
            let canon_repo = fs::canonicalize(&repo_dir).expect("canon repo_dir");

            let assert_stage_isolated =
                |stage_name: &str, entries: &[AuditedGitSpawn], expected_cwd: &Path| {
                    assert!(
                        !entries.is_empty(),
                        "{stage_name}: must observe real git subprocess invocations"
                    );
                    let expected_canon = fs::canonicalize(expected_cwd)
                        .unwrap_or_else(|_| expected_cwd.to_path_buf());
                    for entry in entries {
                        let actual_canon = fs::canonicalize(Path::new(&entry.cwd))
                            .unwrap_or_else(|_| PathBuf::from(&entry.cwd));
                        assert_eq!(
                            actual_canon, expected_canon,
                            "{stage_name}: unexpected git cwd {:?} for argv={:?}",
                            entry.cwd, entry.argv
                        );
                        assert_eq!(
                            entry.home, expected_home,
                            "{stage_name}: missed isolated HOME for argv={:?}",
                            entry.argv
                        );
                        assert_eq!(
                            entry.userprofile, expected_home,
                            "{stage_name}: missed isolated USERPROFILE for argv={:?}",
                            entry.argv
                        );
                        assert_eq!(
                            entry.xdg, expected_xdg,
                            "{stage_name}: missed isolated XDG_CONFIG_HOME for argv={:?}",
                            entry.argv
                        );
                        assert_eq!(
                            entry.global, expected_global,
                            "{stage_name}: missed isolated GIT_CONFIG_GLOBAL for argv={:?}",
                            entry.argv
                        );
                        assert_eq!(
                            entry.system, expected_system,
                            "{stage_name}: missed isolated GIT_CONFIG_SYSTEM for argv={:?}",
                            entry.argv
                        );
                        assert_eq!(
                            entry.nosystem, "1",
                            "{stage_name}: missed GIT_CONFIG_NOSYSTEM=1 for argv={:?}",
                            entry.argv
                        );
                        assert_eq!(
                            entry.inner_create_no_window,
                            platform::current_platform() == PlatformTarget::Windows,
                            "{stage_name}: inner real_git must respect CREATE_NO_WINDOW policy for argv={:?}",
                            entry.argv
                        );
                    }
                };

            let mgr = RepoManager::new_with_data_dir(spy_env_state.clone(), &env.app_data_dir);
            mgr.set_git_env_overrides(env.envs.clone());

            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-env-audit");

            // 阶段 1：stage_paths 独立切片审计
            fs::write(repo_dir.join("audited.txt"), b"audit isolation\n").expect("write file");
            let snap_pre = handle
                .refresh_snapshot(None)
                .await
                .expect("refresh snapshot");
            let offset_stage = read_entries().len();
            let snap_staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: handle.repo_id().to_string(),
                    paths: vec!["audited.txt".to_string()],
                    operation_id: "op-p1-01-stage".to_string(),
                    expected_state_version: snap_pre.state_version,
                    expected_index_version: snap_pre.index_version,
                },
                None,
            )
            .await
            .expect("stage_paths must succeed with isolated env");
            let stage_entries = &read_entries()[offset_stage..];
            assert_stage_isolated("stage_paths", stage_entries, &canon_repo);
            assert!(
                stage_entries
                    .iter()
                    .any(|e| e.argv.iter().any(|a| a == "add")),
                "stage_paths must execute git add under isolated env: {stage_entries:?}"
            );

            // 阶段 2：commit 独立切片审计
            let offset_commit = read_entries().len();
            let _snap_committed = commit(
                &handle,
                CommitRequest {
                    repo_id: handle.repo_id().to_string(),
                    subject: "feat(p1-01): isolated commit env check".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-p1-01-commit".to_string(),
                    expected_state_version: snap_staged.state_version,
                    expected_index_version: snap_staged.index_version,
                },
                None,
                None,
            )
            .await
            .expect("commit must succeed with isolated env");
            let commit_entries = &read_entries()[offset_commit..];
            assert_stage_isolated("commit", commit_entries, &canon_repo);
            assert!(
                commit_entries
                    .iter()
                    .any(|e| e.argv.iter().any(|a| a == "commit")),
                "commit must execute git commit under isolated env: {commit_entries:?}"
            );

            // 阶段 3：Clone 暂存目录清理探针独立切片审计
            let staging_target = env.root_dir.join("staging-cleanup-target");
            let resolved =
                resolve_and_validate_repo_target_path(&staging_target.to_string_lossy(), false)
                    .expect("resolve staging cleanup target");
            let staging_ctx =
                create_owned_clone_staging_dir_sync(&resolved, "op-p1-01-cleanup", None)
                    .ok()
                    .expect("create staging ctx");
            env.git_ok(
                &staging_ctx.staging_dir,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "clone",
                    "--branch",
                    "main",
                    "--",
                    &repo_dir.to_string_lossy(),
                    &staging_ctx.clone_work_dir.to_string_lossy(),
                ],
            );
            let clone_work_dir_expected = fs::canonicalize(&staging_ctx.clone_work_dir)
                .unwrap_or_else(|_| staging_ctx.clone_work_dir.clone());
            let offset_cleanup = read_entries().len();
            let (cleanup_status, _) = cleanup_clone_staging_dir_async(
                &staging_ctx,
                &spy_env_state,
                &env.envs,
                CloneCleanupBaseline::GitStartedNoManifest,
            )
            .await;
            assert_eq!(cleanup_status, CloneCleanupStatus::Cleaned);
            let cleanup_entries = &read_entries()[offset_cleanup..];
            assert!(
                !cleanup_entries.is_empty(),
                "cleanup probe must invoke audited git commands"
            );
            assert!(
                cleanup_entries
                    .iter()
                    .any(|e| e.argv.iter().any(|a| a == "ls-files")),
                "cleanup probe must invoke ls-files under audited env: {cleanup_entries:?}"
            );
            for entry in cleanup_entries {
                assert_eq!(entry.home, expected_home);
                assert_eq!(entry.userprofile, expected_home);
                assert_eq!(entry.xdg, expected_xdg);
                assert_eq!(entry.global, expected_global);
                assert_eq!(entry.system, expected_system);
                assert_eq!(entry.nosystem, "1");
                assert_eq!(
                    entry.inner_create_no_window,
                    platform::current_platform() == PlatformTarget::Windows,
                    "cleanup probe inner real_git must respect CREATE_NO_WINDOW policy"
                );
                let actual_cwd_canon = fs::canonicalize(Path::new(&entry.cwd))
                    .unwrap_or_else(|_| PathBuf::from(&entry.cwd));
                assert_eq!(
                    actual_cwd_canon, clone_work_dir_expected,
                    "cleanup probe cwd must exactly match canonical staging clone work dir: {:?}",
                    entry.cwd
                );
            }
        });
}

/// D-R2-P1-03 & I-R1-P2-01：关联工作树通过确定性等待屏障进入共享身份写锁等待后，若会话关闭并重开，
/// 旧会话排队保存必须立即唤醒返回 StaleState 且绝不写入，主仓释放锁后重开新会话可正常保存
#[test]
fn d_r2_p1_03_shared_identity_lock_aborts_waiting_linked_worktree_when_session_closes_and_reopens()
{
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread runtime for shared identity lock session test");
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-d-r2-p1-03-shared-lock",
            "[user]\n\tname = Global Shared Lock\n\temail = global-shared@turret.example\n",
        );
        let main_dir = env.init_clean_repo("main-repo");
        let wt_dir = env.root_dir.join("linked-wt");
        env.git_ok(
            &main_dir,
            &[
                "worktree",
                "add",
                "-b",
                "feat/wt-lock",
                &wt_dir.to_string_lossy(),
            ],
        );

        let mgr = Arc::new(env.new_manager());
        let (main_h, _) = mgr
            .open_repo_handle(&main_dir, None)
            .await
            .expect("open main repo");
        let (wt_h1, _) = mgr
            .open_repo_handle(&wt_dir, None)
            .await
            .expect("open linked worktree session 1");
        assert_eq!(main_h.common_dir(), wt_h1.common_dir());

        let snap_wt1 = get_repo_identity(
            &wt_h1,
            RepoIdentityRequest {
                repo_id: wt_h1.repo_id().to_string(),
            },
        )
        .await
        .expect("read wt session 1 identity snapshot");

        // 模拟主工作树持有跨工作树共享身份写锁且尚未修改任何配置版本
        let shared_mutex = get_shared_identity_write_mutex(main_h.common_dir());
        let shared_guard = shared_mutex.lock().await;

        let waiting_notify = Arc::new(tokio::sync::Notify::new());
        let waiting_notify_for_task = Arc::clone(&waiting_notify);
        let wt_h1_task = Arc::clone(&wt_h1);
        let old_req = RepoIdentityUpdateRequest {
            repo_id: wt_h1.repo_id().to_string(),
            operation_id: "op-d-r2-p1-03-stale-wt1".to_string(),
            expected_config_version: snap_wt1.config_version.clone(),
            expected_common_git_dir_path: snap_wt1.common_git_dir_path.clone(),
            user_name: StringFieldPatch::Set {
                value: "Stale Session 1 Must Not Write".to_string(),
            },
            user_email: StringFieldPatch::Keep,
            gpg_sign: GpgSignFieldPatch::Keep,
        };
        let old_save_task = tokio::spawn(async move {
            set_repo_identity_with_test_hooks(
                &wt_h1_task,
                old_req,
                IdentityWriteTestHooks {
                    waiting_on_shared_lock_notify: Some(waiting_notify_for_task),
                    ..Default::default()
                },
            )
            .await
        });

        // 确定性屏障等待 old_save_task 确实越过单仓写队列并进入第二层 shared_identity_mutex 等待（零固定睡眠）
        tokio::time::timeout(Duration::from_secs(5), waiting_notify.notified())
            .await
            .expect("old session task must reach shared identity mutex waiting stage");
        assert!(
            !old_save_task.is_finished(),
            "old session write must be blocked on shared identity mutex before session close"
        );

        // 在共享锁尚未释放期间关闭关联工作树会话 1 并立即重开会话 2
        let closed_wt1 = mgr
            .close_repo_session(wt_h1.repo_id())
            .expect("close linked worktree session 1");
        assert!(closed_wt1.session_token.is_some());
        let (wt_h2, _) = mgr
            .open_repo_handle(&wt_dir, None)
            .await
            .expect("reopen linked worktree session 2");

        // 旧会话保存任务必须在主仓尚未释放共享锁时就立即被唤醒中止并返回 StaleState
        let old_err = tokio::time::timeout(Duration::from_secs(2), old_save_task)
            .await
            .expect("old session waiting on shared lock must abort promptly on close")
            .expect("join old session task")
            .expect_err("old closed session must fail with StaleState");
        assert_eq!(old_err.code, AppErrorCode::StaleState);

        // 释放主仓持有的共享锁（模拟主仓未改变 configVersion），验证配置文件中绝无旧会话写入，且新会话可正常保存
        drop(shared_guard);
        let after_abort_snap = get_repo_identity(
            &wt_h2,
            RepoIdentityRequest {
                repo_id: wt_h2.repo_id().to_string(),
            },
        )
        .await
        .expect("read wt session 2 snapshot after old session aborted");
        assert_eq!(
            after_abort_snap.user_name.local_value, None,
            "aborted old session must have written zero values to shared config"
        );

        let new_save_resp = set_repo_identity(
            &wt_h2,
            RepoIdentityUpdateRequest {
                repo_id: wt_h2.repo_id().to_string(),
                operation_id: "op-d-r2-p1-03-fresh-wt2".to_string(),
                expected_config_version: after_abort_snap.config_version.clone(),
                expected_common_git_dir_path: after_abort_snap.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Fresh Session 2 Author".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
        )
        .await
        .expect("reopened session 2 must save cleanly after shared lock releases");
        assert!(new_save_resp.all_succeeded);
        assert_eq!(
            new_save_resp.snapshot.user_name.local_value.as_deref(),
            Some("Fresh Session 2 Author")
        );
    });
}

/// I-R1-P0-01：验证硬链接配置直接拒绝、启动边界调包目录拦截（且绑定目录句柄隔离仓外诱饵）以及失败路径绝不丢弃写后复核安全错误
#[test]
fn i_r1_p0_01_pinned_dir_protects_outside_decoy_across_validation_and_spawn_boundary() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-i-r1-p0-01-pinned",
                "[user]\n\tname = Global Pinned\n\temail = pinned@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-pinned");
            let mgr = env.new_manager();
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-pinned");

            let local_cfg = handle.common_dir().join("config");
            let cfg_backup = fs::read(&local_cfg).expect("backup local config");

            // 1. 同卷硬链接到仓外诱饵文件（nlink == 2）必须以 local_config_hardlinked 拒绝且诱饵零修改
            let decoy_hardlink_cfg = env.root_dir.join("decoy-hardlink-outside.cfg");
            let decoy_hardlink_bytes =
                b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n[user]\n\tname = Decoy Hardlink\n";
            fs::write(&decoy_hardlink_cfg, decoy_hardlink_bytes)
                .expect("write decoy hardlink target");
            fs::remove_file(&local_cfg).expect("remove original config");
            fs::hard_link(&decoy_hardlink_cfg, &local_cfg)
                .expect("create hard link from decoy outside config to .git/config");

            let snap_hl = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read snapshot with hardlinked config");
            let hl_err = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-i-r1-p0-01-hardlink".to_string(),
                    expected_config_version: snap_hl.config_version.clone(),
                    expected_common_git_dir_path: snap_hl.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Reject Hardlink".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("hardlinked .git/config must be rejected before write");
            assert_eq!(hl_err.code, AppErrorCode::IoError);
            assert_eq!(
                hl_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_hardlinked")
            );
            assert_eq!(
                fs::read(&decoy_hardlink_cfg).expect("re-read hardlink decoy"),
                decoy_hardlink_bytes
            );

            // 恢复常规本地配置文件
            fs::remove_file(&local_cfg).expect("remove hardlinked config");
            fs::write(&local_cfg, &cfg_backup).expect("restore regular local config");

            // 2. 在通过异步写前校验之后、同步 pre_spawn_check 紧邻前将 config 换为指向仓外诱饵的链接/重解析点：
            //    启动边界同步复核必须直接拦截且零子进程启动，仓外诱饵与原配置零改动
            let decoy_spawn_cfg = env.root_dir.join("decoy-spawn-boundary.cfg");
            let decoy_spawn_bytes = b"[user]\n\tname = Decoy At Spawn Boundary\n";
            fs::write(&decoy_spawn_cfg, decoy_spawn_bytes).expect("write decoy spawn cfg");

            let snap_before_spawn = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read snapshot before spawn boundary test");

            let local_cfg_swap = local_cfg.clone();
            let decoy_swap_target = decoy_spawn_cfg.clone();
            let decoy_swap_dir = env.root_dir.join("spawn-swap-decoy-dir");
            fs::create_dir_all(&decoy_swap_dir).expect("create spawn swap decoy dir");
            let decoy_swap_dir_sentinel = decoy_swap_dir.join("sentinel.cfg");
            let decoy_swap_dir_bytes = b"[user]\n\tname = Spawn Swap Dir Sentinel\n";
            fs::write(&decoy_swap_dir_sentinel, decoy_swap_dir_bytes)
                .expect("write spawn swap decoy dir sentinel");
            let _decoy_swap_dir_hook = decoy_swap_dir.clone();
            let spawn_swap_resp = set_repo_identity_with_test_hooks(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-i-r1-p0-01-spawn-swap".to_string(),
                    expected_config_version: snap_before_spawn.config_version.clone(),
                    expected_common_git_dir_path: snap_before_spawn.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Escape Spawn Boundary".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "aborted-second@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                IdentityWriteTestHooks {
                    before_spawn_hook: Some(Box::new(move |key| {
                        if key == RepoIdentityGitConfigKey::UserName {
                            fs::remove_file(&local_cfg_swap)
                                .expect("remove config right before spawn");
                            let _ = create_test_file_symlink(&decoy_swap_target, &local_cfg_swap);
                        }
                    })),
                    ..Default::default()
                },
            )
            .await;

            // 先恢复常规文件，再断言结果与诱饵零改动
            remove_test_link_entry(&local_cfg);
            fs::write(&local_cfg, &cfg_backup).expect("restore regular config after spawn swap");

            assert_eq!(
                fs::read(&decoy_spawn_cfg).expect("re-read spawn decoy"),
                decoy_spawn_bytes,
                "outside decoy config must remain byte-for-byte untouched when swapped right before spawn"
            );
            assert_eq!(
                fs::read(&decoy_swap_dir_sentinel).expect("re-read spawn decoy dir sentinel"),
                decoy_swap_dir_bytes,
                "outside decoy dir sentinel must remain byte-for-byte untouched when swapped right before spawn"
            );
            match spawn_swap_resp {
                Ok(resp) => {
                    assert!(!resp.all_succeeded);
                    assert!(!resp.results[0].succeeded);
                    assert_eq!(
                        resp.results[0]
                            .error
                            .as_ref()
                            .and_then(|e| e.details.as_ref())
                            .and_then(|d| d.get("reason"))
                            .and_then(serde_json::Value::as_str),
                        Some("local_config_symlink")
                    );
                    assert!(!resp.results[1].succeeded);
                    assert_eq!(
                        resp.results[1]
                            .error
                            .as_ref()
                            .and_then(|e| e.details.as_ref())
                            .and_then(|d| d.get("reason"))
                            .and_then(serde_json::Value::as_str),
                        Some("aborted_after_previous_field_safety_or_session_failure")
                    );
                }
                Err(err) => {
                    assert_eq!(
                        err.details
                            .as_ref()
                            .and_then(|d| d.get("anyConfigMutated"))
                            .and_then(serde_json::Value::as_bool),
                        Some(false)
                    );
                }
            }

            // 3. 验证 PinnedDirectoryHandle 贯穿写入期间对仓外目录掉包的隔离能力：
            //    钉住 common_dir 后即使外部将 common_dir 移走并替换，绑定子进程绝不写入仓外诱饵目录
            let outside_git_dir = env.root_dir.join("outside-decoy-git-dir");
            fs::create_dir_all(&outside_git_dir).expect("create outside decoy git dir");
            let outside_cfg = outside_git_dir.join("config");
            let outside_cfg_bytes = b"[user]\n\tname = Outside Dir Untouched\n";
            fs::write(&outside_cfg, outside_cfg_bytes).expect("write outside decoy dir config");

            let (pinned_direct, _) = PinnedLocalConfigSession::open_and_verify_sync(
                handle.git_dir(),
                handle.common_dir(),
                Some("op-direct-pin-check"),
                RepoIdentityGitConfigKey::UserName,
                true,
            )
            .expect("open pinned session");
            let moved_git = env.root_dir.join("moved-real-git-dir");
            let move_res = fs::rename(handle.common_dir(), &moved_git);
            if platform::current_platform() == PlatformTarget::Windows {
                // Windows 无 FILE_SHARE_DELETE 句柄在内核层直接禁止重命名 common_dir
                assert!(
                    move_res.is_err(),
                    "Windows pinned directory without FILE_SHARE_DELETE must block renaming .git"
                );
            } else {
                move_res.expect("rename .git aside on POSIX");
                let _ =
                    create_test_directory_reparse_or_symlink(&outside_git_dir, handle.common_dir());
                let runner = ProcessRunner::new(handle.env_state().clone())
                    .with_extra_envs(env.envs.clone());
                let target = IdentityGitTarget {
                    worktree_root: handle.worktree_root(),
                    git_dir: handle.git_dir(),
                    common_dir: handle.common_dir(),
                    extra_envs: &env.envs,
                };
                let args = [
                    OsString::from("config"),
                    OsString::from("--local"),
                    OsString::from("--replace-all"),
                    OsString::from("--"),
                    OsString::from("user.name"),
                    OsString::from("Confined To Pinned Inode"),
                ];
                let cmd = build_pinned_identity_write_git_command(
                    &runner,
                    &target,
                    &pinned_direct,
                    &args,
                    "op-direct-pin-check",
                )
                .expect("build pinned write command");
                let out = runner
                    .run_command(cmd, None, Some(WRITE_GIT_TIMEOUT))
                    .await
                    .expect("run pinned write command");
                assert!(out.success);
                // 仓外诱饵目录配置 100% 未受影响，写入严格落入已被移走的原真实仓库 inode
                assert_eq!(
                    fs::read(&outside_cfg).expect("re-read outside decoy dir config"),
                    outside_cfg_bytes
                );
                assert!(
                    String::from_utf8_lossy(
                        &fs::read(moved_git.join("config")).expect("read moved real config")
                    )
                    .contains("Confined To Pinned Inode")
                );
                // 写后复核必须准确捕获目录身份变更
                let post_err = pinned_direct
                    .verify_after_exec_sync(
                        Some("op-direct-pin-check"),
                        RepoIdentityGitConfigKey::UserName,
                        true,
                    )
                    .expect_err("post-write check must detect common_dir replacement");
                assert_eq!(
                    post_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("post_write_common_dir_identity_changed")
                );
                let _ = fs::remove_file(handle.common_dir());
                fs::rename(&moved_git, handle.common_dir()).expect("restore real .git dir");
            }
            drop(pinned_direct);
        });
}

/// I-R1-P1-02：在获得共享锁且完成异步写前检查之后、首个字段子进程 spawn 紧邻边界关闭并重开会话，
/// 旧会话必须返回 StaleState 且零子进程写入，新会话可正常保存
#[test]
fn i_r1_p1_02_session_close_at_field_spawn_boundary_aborts_with_stale_state_and_zero_writes() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-i-r1-p1-02-spawn-session",
            "[user]\n\tname = Global Spawn Session\n\temail = spawn-sess@turret.example\n",
        );
        let repo_dir = env.init_clean_repo("repo-spawn-session");
        let mgr = Arc::new(env.new_manager());
        let (h1, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open session 1");
        let local_cfg = h1.common_dir().join("config");
        let cfg_before = fs::read(&local_cfg).expect("read config before spawn session close");
        let snap1 = get_repo_identity(
            &h1,
            RepoIdentityRequest {
                repo_id: h1.repo_id().to_string(),
            },
        )
        .await
        .expect("read snapshot session 1");

        let mgr_for_close = Arc::clone(&mgr);
        let repo_id_for_close = h1.repo_id().to_string();
        let err = set_repo_identity_with_test_hooks(
            &h1,
            RepoIdentityUpdateRequest {
                repo_id: h1.repo_id().to_string(),
                operation_id: "op-i-r1-p1-02-stale-spawn".to_string(),
                expected_config_version: snap1.config_version.clone(),
                expected_common_git_dir_path: snap1.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Stale At Spawn Must Not Write".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "stale-spawn@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            IdentityWriteTestHooks {
                before_spawn_hook: Some(Box::new(move |key| {
                    if key == RepoIdentityGitConfigKey::UserName {
                        let closed = mgr_for_close
                            .close_repo_session(&repo_id_for_close)
                            .expect("close session 1 right before spawn");
                        assert!(closed.session_token.is_some());
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("closing session at spawn boundary must abort with StaleState");

        assert_eq!(err.code, AppErrorCode::StaleState);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("session_closed_at_identity_spawn_boundary")
        );
        assert_eq!(
            fs::read(&local_cfg).expect("re-read config after stale spawn abort"),
            cfg_before,
            "zero bytes may be written when session closes at field spawn boundary"
        );

        // 重开新会话后可正常写入
        let (h2, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("reopen session 2");
        let snap2 = get_repo_identity(
            &h2,
            RepoIdentityRequest {
                repo_id: h2.repo_id().to_string(),
            },
        )
        .await
        .expect("read snapshot session 2");
        let saved = set_repo_identity(
            &h2,
            RepoIdentityUpdateRequest {
                repo_id: h2.repo_id().to_string(),
                operation_id: "op-i-r1-p1-02-fresh-save".to_string(),
                expected_config_version: snap2.config_version,
                expected_common_git_dir_path: snap2.common_git_dir_path,
                user_name: StringFieldPatch::Set {
                    value: "Fresh Session Saved".to_string(),
                },
                user_email: StringFieldPatch::Keep,
                gpg_sign: GpgSignFieldPatch::Keep,
            },
        )
        .await
        .expect("reopened session 2 must save cleanly");
        assert!(saved.all_succeeded);
        assert_eq!(
            saved.snapshot.user_name.local_value.as_deref(),
            Some("Fresh Session Saved")
        );
    });
}

/// I-R1-P1-03：单字段 Git 子进程写入成功退出后若写后复核失败且随后回读失败，
/// 绝不可将已发生的写入记录为未修改：必须推进 write_epoch、中止后续字段并在错误详情中准确标记 anyConfigMutated=true
#[test]
fn i_r1_p1_03_post_write_verification_failure_preserves_mutation_fact_and_advances_epoch() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-i-r1-p1-03-post-fail",
                "[user]\n\tname = Global Post Fail\n\temail = post-fail@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-post-fail");
            let mgr = env.new_manager();
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-post-fail");

            let local_cfg = handle.common_dir().join("config");
            let snap0 = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial snapshot");
            let epoch_before = current_identity_write_epoch(handle.common_dir());

            let cfg_for_hook = local_cfg.clone();
            let backup_after_write = env.root_dir.join("captured-after-git-write.cfg");
            let backup_for_hook = backup_after_write.clone();

            let err = set_repo_identity_with_test_hooks(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-i-r1-p1-03-post-verify-fail".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Actually Mutated Before Post Verify Fail".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "must-not-run-after-post-fail@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                IdentityWriteTestHooks {
                    after_exec_before_post_verify_hook: Some(Box::new(move |key| {
                        if key == RepoIdentityGitConfigKey::UserName {
                            // 保存 Git 已真实落盘的配置内容，再将 config 替换为目录触发写后复核与最终回读双失败
                            let mutated_bytes =
                                fs::read(&cfg_for_hook).expect("read mutated config");
                            fs::write(&backup_for_hook, &mutated_bytes)
                                .expect("backup mutated config");
                            fs::remove_file(&cfg_for_hook)
                                .expect("remove config before post-verify");
                            fs::create_dir(&cfg_for_hook)
                                .expect("replace config with dir to fail post-verify and readback");
                        }
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("dir replacement after git write must fail readback with preserved mutation details");

            // 恢复本地配置文件确保测试目录整洁退出
            let _ = fs::remove_dir(&local_cfg);
            let written_bytes = fs::read(&backup_after_write).expect("read captured written bytes");
            fs::write(&local_cfg, &written_bytes).expect("restore written config");

            assert!(
                String::from_utf8_lossy(&written_bytes)
                    .contains("Actually Mutated Before Post Verify Fail"),
                "git config --local must have actually mutated .git/config before post-verify failure"
            );
            assert!(
                current_identity_write_epoch(handle.common_dir()) > epoch_before,
                "identity write epoch must advance when git command succeeded despite post-verify failure"
            );
            let details = err
                .details
                .as_ref()
                .expect("post-write failure must attach structured details");
            assert_eq!(
                details
                    .get("anyConfigMutated")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "anyConfigMutated must remain true even when post-write verification failed: {details}"
            );
            assert_eq!(
                details
                    .get("writeSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "writeSucceeded must remain true when git write happened: {details}"
            );
            let field_results = details
                .get("fieldResults")
                .and_then(serde_json::Value::as_array)
                .expect("fieldResults array");
            assert_eq!(field_results.len(), 3);
            assert_eq!(
                field_results[0]
                    .get("succeeded")
                    .and_then(serde_json::Value::as_bool),
                Some(false)
            );
            assert_eq!(
                field_results[1]
                    .get("error")
                    .and_then(|e| e.get("details"))
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("aborted_after_previous_field_safety_or_session_failure")
            );
        });
}

/// 跨平台零 `#[cfg]` 编译“写入后故意以 exit 1 退出”的受控 Git 替身二进制，专用于 I-R2-P1-03 确定性不确定结果回归
fn build_mutating_then_failing_git_double_bytes() -> &'static [u8] {
    static DOUBLE_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    DOUBLE_BYTES.get_or_init(|| {
            let build_dir = ExclusiveTempDir::new_or_panic("turret-mutating-fail-git-double");
            let src_path = build_dir.path().join("mutating_fail_git.rs");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let out_name = if is_windows { "git.exe" } else { "git" };
            let out_path = build_dir.path().join(out_name);
            let inner_imports = if is_windows {
                "use std::os::windows::process::CommandExt;\n"
            } else {
                ""
            };
            let inner_flag = if is_windows {
                "    const CREATE_NO_WINDOW: u32 = 0x0800_0000;\n    inner.creation_flags(CREATE_NO_WINDOW);\n"
            } else {
                ""
            };
            let src = format!(
                r#"use std::env;
use std::fs;
{inner_imports}use std::process::{{Command, Stdio}};

fn main() {{
    let exe = env::current_exe().expect("resolve double exe");
    let real_git = fs::read_to_string(exe.parent().expect("parent").join("real_git.cfg"))
        .expect("read real_git.cfg")
        .trim()
        .to_string();
    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let is_config_write = args_os.iter().any(|a| a == "config")
        && args_os.iter().any(|a| a == "--replace-all");

    let mut inner = Command::new(&real_git);
    inner
        .args(&args_os)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
{inner_flag}    let status = inner.status().expect("spawn real git");
    if is_config_write {{
        eprintln!("simulated crash after local config write");
        std::process::exit(1);
    }}
    std::process::exit(status.code().unwrap_or(1));
}}
"#
            );
            fs::write(&src_path, src).expect("write mutating_fail_git.rs");

            let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
                if is_windows {
                    OsString::from("rustc.exe")
                } else {
                    OsString::from("rustc")
                }
            });
            let template_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let compile_spec = platform::OsCommandSpec {
                program: rustc_bin,
                args: vec![
                    OsString::from("--edition=2021"),
                    src_path.as_os_str().to_os_string(),
                    OsString::from("-o"),
                    out_path.as_os_str().to_os_string(),
                ],
                cwd: Some(build_dir.path().to_path_buf()),
                policy: template_spec.policy,
            };
            let out = platform::build_std_command_os(&compile_spec)
                .output()
                .expect("compile mutating_fail_git double");
            assert!(
                out.status.success(),
                "rustc failed compiling mutating_fail_git:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read(&out_path).expect("read compiled mutating_fail_git bytes")
        })
}

/// 跨平台零 `#[cfg]` 编译挂起 Git 替身二进制（默认直接 30 秒睡眠；若同目录存在 `real_git.cfg`，则仅对 `--replace-all` 写入挂起 30 秒并透传其余只读查询），
/// 供模板探测超时与身份写入执行期取消不确定态回归在全平台无跳过运行（RES-R2-P1-12 / P1-13）
fn build_hanging_git_double_bytes() -> &'static [u8] {
    static HANG_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    HANG_BYTES.get_or_init(|| {
            let build_dir = ExclusiveTempDir::new_or_panic("turret-hanging-git-double");
            let src_path = build_dir.path().join("hanging_git.rs");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let out_name = if is_windows { "git.exe" } else { "git" };
            let out_path = build_dir.path().join(out_name);
            let inner_imports = if is_windows {
                "use std::os::windows::process::CommandExt;\n"
            } else {
                ""
            };
            let inner_flag = if is_windows {
                "        const CREATE_NO_WINDOW: u32 = 0x0800_0000;\n        inner.creation_flags(CREATE_NO_WINDOW);\n"
            } else {
                ""
            };
            let src = format!(
                r#"use std::env;
use std::fs;
{inner_imports}use std::process::{{Command, Stdio}};

fn main() {{
    let exe = env::current_exe().expect("resolve hanging exe");
    let bin_dir = exe.parent().expect("parent");
    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    if let Ok(real_git_raw) = fs::read_to_string(bin_dir.join("real_git.cfg")) {{
        let is_replace_write = args_os.iter().any(|a| a == "config")
            && args_os.iter().any(|a| a == "--replace-all");
        if !is_replace_write {{
            let mut inner = Command::new(real_git_raw.trim());
            inner
                .args(&args_os)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
{inner_flag}            let status = inner.status().expect("spawn real git");
            std::process::exit(status.code().unwrap_or(1));
        }}
    }}
    std::thread::sleep(std::time::Duration::from_secs(30));
}}
"#
            );
            fs::write(&src_path, src).expect("write hanging_git.rs");

            let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
                if is_windows {
                    OsString::from("rustc.exe")
                } else {
                    OsString::from("rustc")
                }
            });
            let template_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let compile_spec = platform::OsCommandSpec {
                program: rustc_bin,
                args: vec![
                    OsString::from("--edition=2021"),
                    src_path.as_os_str().to_os_string(),
                    OsString::from("-o"),
                    out_path.as_os_str().to_os_string(),
                ],
                cwd: Some(build_dir.path().to_path_buf()),
                policy: template_spec.policy,
            };
            let out = platform::build_std_command_os(&compile_spec)
                .output()
                .expect("compile hanging_git double");
            assert!(
                out.status.success(),
                "rustc failed compiling hanging_git:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read(&out_path).expect("read compiled hanging_git bytes")
        })
}

/// 跨平台零 `#[cfg]` 编译“指定键首次 `--replace-all` 真实写盘后 exit 1，二次回滚直接失败（并可选破坏 `./config` 触发回读失败）”的受控 Git 替身，
/// 供真实发布失败与回滚失败端到端回归（零假 hook，RES-R2-P1-12）
fn build_publish_and_rollback_fail_git_double_bytes() -> &'static [u8] {
    static DOUBLE_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    DOUBLE_BYTES.get_or_init(|| {
            let build_dir =
                ExclusiveTempDir::new_or_panic("turret-publish-rollback-fail-git-double");
            let src_path = build_dir.path().join("publish_rollback_fail_git.rs");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let out_name = if is_windows { "git.exe" } else { "git" };
            let out_path = build_dir.path().join(out_name);
            let inner_imports = if is_windows {
                "use std::os::windows::process::CommandExt;\n"
            } else {
                ""
            };
            let inner_flag = if is_windows {
                "    const CREATE_NO_WINDOW: u32 = 0x0800_0000;\n    inner.creation_flags(CREATE_NO_WINDOW);\n"
            } else {
                ""
            };
            let src = format!(
                r#"use std::env;
use std::fs;
use std::path::PathBuf;
{inner_imports}use std::process::{{Command, Stdio}};

fn main() {{
    let exe = env::current_exe().expect("resolve double exe");
    let bin_dir = exe.parent().expect("parent");
    let real_git = fs::read_to_string(bin_dir.join("real_git.cfg"))
        .expect("read real_git.cfg")
        .trim()
        .to_string();
    let target_key = fs::read_to_string(bin_dir.join("fail_target_key.cfg"))
        .expect("read fail_target_key.cfg")
        .trim()
        .to_string();
    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let is_target_replace = args_os.iter().any(|a| a == "config")
        && args_os.iter().any(|a| a == "--replace-all")
        && args_os.iter().any(|a| a.to_string_lossy() == target_key);

    if is_target_replace {{
        let counter_path = bin_dir.join("target_write_count.txt");
        let count: u32 = fs::read_to_string(&counter_path)
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0)
            + 1;
        fs::write(&counter_path, count.to_string()).expect("write counter");

        if count == 1 {{
            // 首次写入：执行真实 git config --local 落盘后以非零退出模拟发布后崩溃
            let mut inner = Command::new(&real_git);
            inner
                .args(&args_os)
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
{inner_flag}            let _ = inner.status().expect("spawn real git");
            eprintln!("simulated crash after real local config publish");
            std::process::exit(1);
        }}

        // 第二次及以后（生产自动回滚尝试）：拒绝执行并直接失败；若配置了损坏备份路径，则备份并目录化 `./config` 模拟回读失败
        let corrupt_cfg = bin_dir.join("corrupt_backup_path.cfg");
        if let Ok(backup_str) = fs::read_to_string(&corrupt_cfg) {{
            let backup_path = PathBuf::from(backup_str.trim());
            let local_cfg = PathBuf::from("config");
            if let Ok(bytes) = fs::read(&local_cfg) {{
                let _ = fs::write(&backup_path, bytes);
                let _ = fs::remove_file(&local_cfg);
                let _ = fs::create_dir(&local_cfg);
            }}
        }}
        eprintln!("simulated real rollback failure for local config");
        std::process::exit(1);
    }}

    let mut inner = Command::new(&real_git);
    inner
        .args(&args_os)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
{inner_flag}    let status = inner.status().expect("spawn real git");
    std::process::exit(status.code().unwrap_or(1));
}}
"#
            );
            fs::write(&src_path, src).expect("write publish_rollback_fail_git.rs");

            let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
                if is_windows {
                    OsString::from("rustc.exe")
                } else {
                    OsString::from("rustc")
                }
            });
            let template_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let compile_spec = platform::OsCommandSpec {
                program: rustc_bin,
                args: vec![
                    OsString::from("--edition=2021"),
                    src_path.as_os_str().to_os_string(),
                    OsString::from("-o"),
                    out_path.as_os_str().to_os_string(),
                ],
                cwd: Some(build_dir.path().to_path_buf()),
                policy: template_spec.policy,
            };
            let out = platform::build_std_command_os(&compile_spec)
                .output()
                .expect("compile publish_rollback_fail_git double");
            assert!(
                out.status.success(),
                "rustc failed compiling publish_rollback_fail_git:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read(&out_path).expect("read compiled publish_rollback_fail_git bytes")
        })
}

/// I-R2-P0-01 & D-R2-P0-01：身份配置全生命周期归属闭环回归：
/// 1) `.git/config.lock` 为仓外硬链接 -> `local_config_lock_hardlinked` 拒绝，诱饵/原配置/锁文件均零改动；
/// 2) `before_spawn_hook` 将 `.git/config` 偷换为同卷另一单链接普通文件 -> 携带已验证目标身份与版本的复核拦截（`mid_write_external_config_drift`），新旧文件均零改动；
/// 3) `build_strict_pinned_identity_write_git_command` 在 `.git` 移走后（POSIX 经 `pre_exec` 复核、Windows 经无 `FILE_SHARE_DELETE` 内核锁）直接拒写，原仓与仓外诱饵双双 100% 未变。
#[test]
fn i_r2_p0_01_config_lock_hardlink_ordinary_file_swap_and_pre_exec_dir_swap_rejected() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-i-r2-p0-01-strict-ownership",
                "[user]\n\tname = Global Strict\n\temail = strict@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-strict");
            let mgr = env.new_manager();
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-strict");

            let local_cfg = handle.common_dir().join("config");
            let local_lock = handle.common_dir().join("config.lock");
            let cfg_initial = fs::read(&local_cfg).expect("read initial config");
            let snap0 = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial identity snapshot");

            // 1. config.lock 为指向仓外文件的硬链接 -> 拒绝 local_config_lock_hardlinked 且零改动
            let decoy_hardlink_outside = env.root_dir.join("outside-hardlink-lock-decoy.txt");
            let decoy_hl_bytes = b"OUTSIDE_HARDLINK_LOCK_MUST_NOT_CHANGE\n";
            fs::write(&decoy_hardlink_outside, decoy_hl_bytes)
                .expect("write outside hardlink lock decoy");
            fs::hard_link(&decoy_hardlink_outside, &local_lock)
                .expect("create hardlinked .git/config.lock");

            let hl_err = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-i-r2-p0-01-lock-hardlink".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Reject Hardlinked Lock".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("hardlinked config.lock must be rejected");
            assert_eq!(hl_err.code, AppErrorCode::IoError);
            assert_eq!(
                hl_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_config_lock_hardlinked")
            );
            assert_eq!(
                fs::read(&decoy_hardlink_outside).expect("re-read hardlink decoy"),
                decoy_hl_bytes
            );
            assert_eq!(
                fs::read(&local_lock).expect("re-read hardlinked config.lock"),
                decoy_hl_bytes
            );
            assert_eq!(
                fs::read(&local_cfg).expect("re-read config after hardlink lock reject"),
                cfg_initial
            );
            fs::remove_file(&local_lock).expect("remove hardlinked config.lock");

            // 2. before_spawn_hook 将 .git/config 偷换为同卷另一单链接普通文件（新 inode + 新内容）->
            //    证明已验证的目标身份和版本持续携带至执行前，不被丢弃，直接以 StaleState 拒绝
            let swapped_regular_cfg = env.root_dir.join("swapped-ordinary-config.tmp");
            let swapped_regular_bytes =
                format!("{}\n# SWAPPED_REGULAR_ORDINARY_FILE\n", String::from_utf8_lossy(&cfg_initial))
                    .into_bytes();
            fs::write(&swapped_regular_cfg, &swapped_regular_bytes)
                .expect("write replacement ordinary config");
            let local_cfg_hook = local_cfg.clone();
            let swapped_src_hook = swapped_regular_cfg.clone();

            let swap_resp = set_repo_identity_with_test_hooks(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-i-r2-p0-01-ordinary-swap".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Write Swapped Regular File".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "must-abort@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                IdentityWriteTestHooks {
                    before_spawn_hook: Some(Box::new(move |key| {
                        if key == RepoIdentityGitConfigKey::UserName {
                            fs::rename(&swapped_src_hook, &local_cfg_hook)
                                .expect("atomically swap .git/config with another ordinary file");
                        }
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect("swapping .git/config to another ordinary file returns structured StaleState field failure");
            assert!(!swap_resp.all_succeeded);
            assert!(!swap_resp.results[0].succeeded);
            let f0_swap_err = swap_resp.results[0]
                .error
                .as_ref()
                .expect("field 0 must carry StaleState drift error");
            assert_eq!(f0_swap_err.code, AppErrorCode::StaleState);
            assert_eq!(
                f0_swap_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("mid_write_external_config_drift")
            );
            assert!(!swap_resp.results[1].succeeded);
            assert_eq!(
                swap_resp.results[1]
                    .error
                    .as_ref()
                    .and_then(|e| e.details.as_ref())
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("aborted_after_previous_field_safety_or_session_failure")
            );
            assert_eq!(
                fs::read(&local_cfg).expect("re-read swapped ordinary config"),
                swapped_regular_bytes,
                "swapped ordinary config must remain byte-for-byte untouched"
            );
            fs::write(&local_cfg, &cfg_initial).expect("restore initial config");

            // 3. 严格执行期路径边界：open_and_verify_expected_sync 钉住目标后将 .git 移走并掉包为仓外目录 ->
            //    build_strict_pinned_identity_write_git_command 在 exec 前直接阻断，原仓与诱饵均 100% 原字节未变
            let snap_fresh = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read fresh snapshot");
            let (base_session, base_target) = PinnedLocalConfigSession::open_and_verify_sync(
                handle.git_dir(),
                handle.common_dir(),
                Some("op-i-r2-p0-01-strict-exec"),
                RepoIdentityGitConfigKey::UserName,
                true,
            )
            .expect("open base pinned session");
            drop(base_session);

            let (strict_pinned, verified_target, _) =
                PinnedLocalConfigSession::open_and_verify_expected_sync(
                    handle.git_dir(),
                    handle.common_dir(),
                    Some("op-i-r2-p0-01-strict-exec"),
                    RepoIdentityGitConfigKey::UserName,
                    true,
                    &base_target,
                    &snap_fresh.config_version,
                )
                .expect("open_and_verify_expected_sync with matching target and version");

            let outside_decoy_git = env.root_dir.join("strict-outside-decoy-git");
            fs::create_dir_all(&outside_decoy_git).expect("create strict outside decoy git dir");
            let outside_decoy_cfg = outside_decoy_git.join("config");
            let outside_decoy_bytes = b"[user]\n\tname = Strict Outside Decoy\n";
            fs::write(&outside_decoy_cfg, outside_decoy_bytes).expect("write outside decoy cfg");

            let moved_git = env.root_dir.join("strict-moved-real-git");
            let move_res = fs::rename(handle.common_dir(), &moved_git);
            if platform::current_platform() == PlatformTarget::Windows {
                assert!(
                    move_res.is_err(),
                    "Windows pinned ancestor/dir handles without FILE_SHARE_DELETE must block renaming .git"
                );
            } else {
                move_res.expect("move real .git aside on POSIX");
                let _ = create_test_directory_reparse_or_symlink(
                    &outside_decoy_git,
                    handle.common_dir(),
                );
                let runner = ProcessRunner::new(handle.env_state().clone())
                    .with_extra_envs(env.envs.clone());
                let target = IdentityGitTarget {
                    worktree_root: handle.worktree_root(),
                    git_dir: handle.git_dir(),
                    common_dir: handle.common_dir(),
                    extra_envs: &env.envs,
                };
                let args = [
                    OsString::from("config"),
                    OsString::from("--local"),
                    OsString::from("--replace-all"),
                    OsString::from("--"),
                    OsString::from("user.name"),
                    OsString::from("Must Never Execute After Dir Swap"),
                ];
                let strict_cmd = build_strict_pinned_identity_write_git_command(
                    &runner,
                    &target,
                    &strict_pinned,
                    &verified_target,
                    Some(Arc::<[u8]>::from(cfg_initial.clone())),
                    &args,
                    "op-i-r2-p0-01-strict-exec",
                )
                .expect("build strict pinned command");
                let run_res = runner
                    .run_command(strict_cmd, None, Some(WRITE_GIT_TIMEOUT))
                    .await;
                let blocked_before_git = match &run_res {
                    Err(_) => true,
                    Ok(out) => !out.success,
                };
                assert!(
                    blocked_before_git,
                    "strict pre_exec must reject execution when .git path was swapped: {run_res:?}"
                );
                assert_eq!(
                    fs::read(&outside_decoy_cfg).expect("re-read strict outside decoy cfg"),
                    outside_decoy_bytes,
                    "outside decoy config must remain 100% untouched"
                );
                assert_eq!(
                    fs::read(moved_git.join("config")).expect("re-read moved real .git/config"),
                    cfg_initial,
                    "moved real .git/config must ALSO remain 100% untouched when strict pre_exec blocks execution"
                );
                remove_test_link_entry(handle.common_dir());
                fs::rename(&moved_git, handle.common_dir()).expect("restore real .git dir");
            }
            drop(strict_pinned);
        });
}

/// I-R2-P1-02：在 `pre_spawn_check` 完成锚定文件系统核验之后、申请 `SessionLaunchPermit` 之前关闭会话 ->
/// 会话关闭与子进程启动门闩协同拦截，返回 `StaleState` (`session_closed_at_identity_spawn_boundary`) 且 `.git/config` 零字节改动
#[test]
fn i_r2_p1_02_session_close_during_pre_spawn_fs_check_blocked_by_launch_permit() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-i-r2-p1-02-launch-permit",
            "[user]\n\tname = Global Permit\n\temail = permit@turret.example\n",
        );
        let repo_dir = env.init_clean_repo("repo-permit");
        let mgr = Arc::new(env.new_manager());
        let (h1, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-permit");

        let local_cfg = h1.common_dir().join("config");
        let cfg_before = fs::read(&local_cfg).expect("read config before launch permit test");
        let snap0 = get_repo_identity(
            &h1,
            RepoIdentityRequest {
                repo_id: h1.repo_id().to_string(),
            },
        )
        .await
        .expect("read initial snapshot");

        let mgr_close = Arc::clone(&mgr);
        let rid_close = h1.repo_id().to_string();
        let err = set_repo_identity_with_test_hooks(
            &h1,
            RepoIdentityUpdateRequest {
                repo_id: h1.repo_id().to_string(),
                operation_id: "op-i-r2-p1-02-close-mid-check".to_string(),
                expected_config_version: snap0.config_version.clone(),
                expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                user_name: StringFieldPatch::Set {
                    value: "Must Be Blocked By Launch Permit".to_string(),
                },
                user_email: StringFieldPatch::Set {
                    value: "must-not-run@turret.local".to_string(),
                },
                gpg_sign: GpgSignFieldPatch::Keep,
            },
            IdentityWriteTestHooks {
                during_pre_spawn_fs_check_hook: Some(Box::new(move |key| {
                    if key == RepoIdentityGitConfigKey::UserName {
                        let closed = mgr_close
                            .close_repo_session(&rid_close)
                            .expect("close session during pre_spawn_check");
                        assert!(closed.session_token.is_some());
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect_err("closing session during pre-spawn fs check must be blocked by launch permit");

        assert_eq!(err.code, AppErrorCode::StaleState);
        assert_eq!(
            err.details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("session_closed_at_identity_spawn_boundary")
        );
        assert_eq!(
            fs::read(&local_cfg).expect("re-read config after launch permit block"),
            cfg_before,
            ".git/config must remain 100% byte-for-byte untouched"
        );
    });
}

/// I-R2-P1-03 & D-R2-P1-04：
/// 1) 子进程实际修改 `.git/config` 后以非零退出码结束 -> `StartedOutcomeUncertain`：推进 `write_epoch`、中止后续字段、
///    且明确回报 `writeSucceeded=false`、`writeOutcomeUncertain=true`、`maybeConfigMutated=true`（绝不误报 `writeSucceeded=true`）；
/// 2) 写操作成功后若写后重扫失败 -> `RepoManager::execute_write_for_session` 错误详情保留 `needsRecovery=true`、`rescanSucceeded=false`、
///    `rescanError` 以及推进后的 `latestStateVersion` / `latestIndexVersion`。
#[test]
fn i_r2_p1_03_uncertain_write_outcome_never_reports_write_succeeded_and_rescan_fail_preserves_needs_recovery(
) {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-i-r2-p1-03-uncertain-fact",
                "[user]\n\tname = Global Uncertain\n\temail = uncertain@turret.example\n",
            );
            let repo_dir = env.init_clean_repo("repo-uncertain");

            // 1. 构造“写入后 exit 1”受控 Git 替身验证 StartedOutcomeUncertain 事实机
            let double_bin_dir = env.root_dir.join("mutating-fail-git-bin");
            fs::create_dir_all(&double_bin_dir).expect("create double bin dir");
            let double_name = if platform::current_platform() == PlatformTarget::Windows {
                "git.exe"
            } else {
                "git"
            };
            let double_exe = double_bin_dir.join(double_name);
            fs::write(&double_exe, build_mutating_then_failing_git_double_bytes())
                .expect("write mutating_fail_git binary");
            if platform::current_platform() != PlatformTarget::Windows {
                platform::set_executable_permissions(&double_exe)
                    .expect("chmod mutating_fail_git binary");
            }
            let real_git = env.env_state.resolve_git_program(None);
            fs::write(double_bin_dir.join("real_git.cfg"), format!("{real_git}\n"))
                .expect("write real_git.cfg");

            let double_env_state = EnvFixState::with_prepended_path_for_test(double_bin_dir);
            let mgr = RepoManager::new_with_data_dir(double_env_state, &env.app_data_dir);
            mgr.set_git_env_overrides(env.envs.clone());
            let (handle, _) = mgr
                .open_repo_handle(&repo_dir, None)
                .await
                .expect("open repo-uncertain");

            let snap0 = get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial snapshot via double");

            // 1a（RES-R2-P0-01 / P1-12 崩溃真实回滚回归）：写前无本地 `user.name`，`mutating_fail_git` 对真实目标仓
            //    执行 `git config --local --replace-all` 后以 exit 1 崩溃 -> 生产代码调用真实 `git config --local --unset-all`
            //    自动回滚并核验恢复 `None`，避免脏值泄漏
            let crash_resp = set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-i-r2-p1-03-tx-crash-rollback".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Must Not Leak On Git Crash".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect("failed git double returns structured response after real rollback");
            assert!(!crash_resp.all_succeeded);
            assert!(!crash_resp.results[0].succeeded);
            assert!(
                crash_resp.snapshot.user_name.local_value.is_none(),
                "RES-R2-P0-01: real rollback on git crash must restore unset user.name"
            );

            // 1b（RES-R2-P1-12 零假 hook 端到端回归）：写前存在本地 `user.name`，首次真实 `git config --local` 落盘后崩溃
            //    且自动回滚也真实失败 -> 生产代码自主推导 `StartedOutcomeUncertain`、推进 `write_epoch`、
            //    阻断第二字段 `user.email` 写入并真实置位 `needs_recovery = true`（再由 `get_snapshot` 触发恢复解除）
            let normal_seed_mgr = env.new_manager();
            let repo_uncertain_commit = env.init_clean_repo("repo-uncertain-rollback-fail");
            let (seed_handle, _) = normal_seed_mgr
                .open_repo_handle(&repo_uncertain_commit, None)
                .await
                .expect("open repo-uncertain-rollback-fail for seeding");
            let seed_snap = get_repo_identity(
                &seed_handle,
                RepoIdentityRequest {
                    repo_id: seed_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read seed snapshot");
            let seeded = set_repo_identity(
                &seed_handle,
                RepoIdentityUpdateRequest {
                    repo_id: seed_handle.repo_id().to_string(),
                    operation_id: "op-seed-initial-name".to_string(),
                    expected_config_version: seed_snap.config_version,
                    expected_common_git_dir_path: seed_snap.common_git_dir_path,
                    user_name: StringFieldPatch::Set {
                        value: "Initial Local Name".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect("seed initial local user.name");
            assert!(seeded.all_succeeded);
            drop(seed_handle);
            drop(normal_seed_mgr);

            let pr_bin_dir = env.root_dir.join("publish-rollback-fail-bin");
            fs::create_dir_all(&pr_bin_dir).expect("create publish-rollback-fail bin dir");
            let pr_exe = pr_bin_dir.join(double_name);
            fs::write(&pr_exe, build_publish_and_rollback_fail_git_double_bytes())
                .expect("write publish_rollback_fail_git binary");
            if platform::current_platform() != PlatformTarget::Windows {
                platform::set_executable_permissions(&pr_exe)
                    .expect("chmod publish_rollback_fail_git binary");
            }
            fs::write(pr_bin_dir.join("real_git.cfg"), format!("{real_git}\n"))
                .expect("write real_git.cfg for pr double");
            fs::write(pr_bin_dir.join("fail_target_key.cfg"), "user.name\n")
                .expect("write fail_target_key.cfg");

            let pr_env_state = EnvFixState::with_prepended_path_for_test(pr_bin_dir);
            let pr_mgr = RepoManager::new_with_data_dir(
                pr_env_state,
                env.root_dir.join("app-data-pr-uncertain"),
            );
            pr_mgr.set_git_env_overrides(env.envs.clone());
            let (u_handle, _) = pr_mgr
                .open_repo_handle(&repo_uncertain_commit, None)
                .await
                .expect("open repo-uncertain-rollback-fail with pr double");
            let u_snap0 = get_repo_identity(
                &u_handle,
                RepoIdentityRequest {
                    repo_id: u_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial snapshot for real rollback failure");
            let epoch_before = current_identity_write_epoch(u_handle.common_dir());

            let resp = set_repo_identity(
                &u_handle,
                RepoIdentityUpdateRequest {
                    repo_id: u_handle.repo_id().to_string(),
                    operation_id: "op-i-r2-p1-03-uncertain".to_string(),
                    expected_config_version: u_snap0.config_version.clone(),
                    expected_common_git_dir_path: u_snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Mutated Before Crash".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "must-abort-second@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect("real publish+rollback failure with valid readback returns structured partial response");

            assert!(!resp.all_succeeded);
            assert!(
                current_identity_write_epoch(u_handle.common_dir()) > epoch_before,
                "write_epoch must advance on StartedOutcomeUncertain"
            );
            assert!(!resp.results[0].succeeded);
            let f0_details = resp.results[0]
                .error
                .as_ref()
                .and_then(|e| e.details.as_ref())
                .expect("field 0 uncertain details");
            assert_eq!(
                f0_details
                    .get("writeSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(false),
                "StartedOutcomeUncertain must NEVER report writeSucceeded=true: {f0_details}"
            );
            assert_eq!(
                f0_details
                    .get("writeOutcomeUncertain")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "StartedOutcomeUncertain must set writeOutcomeUncertain=true: {f0_details}"
            );
            assert_eq!(
                f0_details
                    .get("maybeConfigMutated")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "StartedOutcomeUncertain must set maybeConfigMutated=true: {f0_details}"
            );
            assert_eq!(
                f0_details
                    .get("needsRecovery")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "StartedOutcomeUncertain must set needsRecovery=true: {f0_details}"
            );
            assert!(
                u_handle.needs_recovery(),
                "RES-R2-P0-01: unconfirmed rollback failure must trigger real RepoHandle needs_recovery"
            );
            assert!(!resp.results[1].succeeded);
            assert_eq!(
                resp.results[1]
                    .error
                    .as_ref()
                    .and_then(|e| e.details.as_ref())
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("aborted_after_previous_field_safety_or_session_failure")
            );
            // 回读后的最新快照真实反映了磁盘上被写入的值且第二字段绝对未写入
            assert_eq!(
                resp.snapshot.user_name.local_value.as_deref(),
                Some("Mutated Before Crash")
            );
            assert!(resp.snapshot.user_email.local_value.is_none());
            // 调用生产入口 RepoManager::get_snapshot 触发真实恢复并清除 needs_recovery
            let _ = pr_mgr
                .get_snapshot(u_handle.repo_id(), None)
                .await
                .expect("get_snapshot must recover repo after uncertain identity write");
            assert!(!u_handle.needs_recovery());

            // 1c（RES-R2-P1-12 真实子进程取消中断回归）：真实挂起 git 子进程已启动后被取消 ->
            //    绝不归为 VerifiedNoOp，必须自主推导 StartedOutcomeUncertain、置 needsRecovery=true 并中止后续字段
            {
                let hang_bin_dir = env.root_dir.join("identity-hang-cancel-bin");
                fs::create_dir_all(&hang_bin_dir).expect("create identity hang bin dir");
                let hang_exe = hang_bin_dir.join(double_name);
                fs::write(&hang_exe, build_hanging_git_double_bytes())
                    .expect("write hanging git double");
                if platform::current_platform() != PlatformTarget::Windows {
                    platform::set_executable_permissions(&hang_exe)
                        .expect("chmod hanging git double");
                }
                fs::write(hang_bin_dir.join("real_git.cfg"), format!("{real_git}\n"))
                    .expect("write real_git.cfg for hanging cancel double");
                let hang_env = EnvFixState::with_prepended_path_for_test(hang_bin_dir);
                let normal_hang_mgr = env.new_manager();
                let repo_hang = env.init_clean_repo("repo-identity-cancel-uncertain");
                let (h_hang, snap_hang) = normal_hang_mgr
                    .open_repo_handle(&repo_hang, None)
                    .await
                    .expect("open repo-identity-cancel-uncertain");
                let (pinned_init, _) = PinnedLocalConfigSession::open_and_verify_sync(
                    h_hang.git_dir(),
                    h_hang.common_dir(),
                    Some("op-hang-cancel"),
                    RepoIdentityGitConfigKey::UserName,
                    false,
                )
                .expect("open pinned session");
                let (exp_target, exp_ver) = pinned_init
                    .compute_target_and_version_from_pinned_sync(
                        Some("op-hang-cancel"),
                        RepoIdentityGitConfigKey::UserName,
                        false,
                        false,
                        false,
                    )
                    .expect("compute pinned baseline");
                let cancel_tok = CancellationToken::new();
                let cancel_trigger = cancel_tok.clone();
                let hang_ctx = WriteContext {
                    repo_id: h_hang.repo_id().to_string(),
                    operation_id: "op-hang-cancel".to_string(),
                    worktree_root: h_hang.worktree_root().to_path_buf(),
                    git_dir: h_hang.git_dir().to_path_buf(),
                    common_dir: h_hang.common_dir().to_path_buf(),
                    is_linked_worktree: false,
                    env_state: hang_env.clone(),
                    git_env_overrides: env.envs.clone(),
                    cancel: Some(cancel_tok),
                    base_state_version: snap_hang.state_version,
                    base_index_version: snap_hang.index_version,
                };
                let hang_runner =
                    ProcessRunner::new(hang_env).with_extra_envs(env.envs.clone());
                let hang_target = IdentityGitTarget {
                    worktree_root: &hang_ctx.worktree_root,
                    git_dir: &hang_ctx.git_dir,
                    common_dir: &hang_ctx.common_dir,
                    extra_envs: &env.envs,
                };
                let mut hooks = IdentityWriteTestHooks {
                    during_git_exec_hook: Some(Box::new(move |_| {
                        cancel_trigger.cancel();
                    })),
                    ..Default::default()
                };
                let cancel_outcome = execute_direct_local_identity_config_key(
                    &hang_runner,
                    &hang_ctx,
                    &h_hang.session_token(),
                    &hang_target,
                    RepoIdentityGitConfigKey::UserName,
                    Some("Interrupted Mid Exec"),
                    &exp_target,
                    &exp_ver,
                    &mut hooks,
                )
                .await;
                assert_eq!(
                    cancel_outcome.write_fact,
                    IdentityFieldWriteFact::StartedOutcomeUncertain,
                    "cancelling already-spawned real git config --local must yield StartedOutcomeUncertain"
                );
                assert!(cancel_outcome.abort_remaining_fields);
                let cancel_err = cancel_outcome
                    .result
                    .expect_err("cancelled execution must return Err");
                let cancel_details = cancel_err.details.as_ref().expect("cancel uncertain details");
                assert_eq!(
                    cancel_details
                        .get("writeOutcomeUncertain")
                        .and_then(serde_json::Value::as_bool),
                    Some(true)
                );
                assert_eq!(
                    cancel_details
                        .get("needsRecovery")
                        .and_then(serde_json::Value::as_bool),
                    Some(true)
                );
            }

            // 2. 验证写后重扫失败时 execute_write_for_session 保留 needsRecovery / rescanError / 最新版本号
            let normal_mgr = env.new_manager();
            let repo_rescan_dir = env.init_clean_repo("repo-rescan-fail");
            let (rescan_handle, snap_pre) = normal_mgr
                .open_repo_handle(&repo_rescan_dir, None)
                .await
                .expect("open repo-rescan-fail");
            let head_path = rescan_handle.git_dir().join("HEAD");
            let head_backup = fs::read(&head_path).expect("backup HEAD");
            let head_path_write = head_path.clone();

            let rescan_err = rescan_handle
                .execute_write(
                    WriteOpRequest::new("op-i-r2-p1-03-rescan-fail".to_string())
                        .with_expected_versions(Some(snap_pre.state_version), None),
                    None,
                    move |_ctx| {
                        let head_p = head_path_write.clone();
                        async move {
                            // 模拟写操作完成后底层 HEAD 目录项被替换导致写后重扫失败
                            fs::remove_file(&head_p).expect("remove HEAD to force rescan failure");
                            fs::create_dir(&head_p).expect("replace HEAD with directory");
                            Ok(())
                        }
                    },
                )
                .await
                .expect_err("rescan failure after write must return structured error");

            // 恢复 HEAD 以便夹具干净退出
            let _ = fs::remove_dir(&head_path);
            fs::write(&head_path, &head_backup).expect("restore HEAD");

            assert!(
                rescan_handle.needs_recovery(),
                "handle must remain marked needs_recovery after post-write rescan failure"
            );
            let rdetails = rescan_err
                .details
                .as_ref()
                .expect("rescan failure must include details");
            assert_eq!(
                rdetails
                    .get("writeSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert_eq!(
                rdetails
                    .get("needsRecovery")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "post-write rescan failure must preserve needsRecovery=true: {rdetails}"
            );
            assert!(
                rdetails
                    .get("rescanError")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "post-write rescan failure must expose non-empty rescanError: {rdetails}"
            );
            assert!(
                rdetails
                    .get("rescanErrorCode")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "post-write rescan failure must expose non-empty rescanErrorCode: {rdetails}"
            );
            assert_eq!(
                rescan_err.latest_state_version,
                Some(snap_pre.state_version),
                "post-write rescan failure must carry last known latest_state_version"
            );
            assert_eq!(
                rescan_err.latest_index_version,
                Some(snap_pre.index_version),
                "post-write rescan failure must carry last known latest_index_version"
            );

            // 3. D-R2-P1-04 联合双故障路径：set_repo_identity 写入成功后同时触发身份回读失败与写后重扫失败 ->
            //    返回的错误详情不得被 post_publish 错误吞掉，必须同时保留 writeSucceeded=true、anyConfigMutated=true、needsRecovery=true 与 rescanError
            let repo_dual_dir = env.init_clean_repo("repo-identity-dual-fail");
            let (dual_handle, _) = normal_mgr
                .open_repo_handle(&repo_dual_dir, None)
                .await
                .expect("open repo-identity-dual-fail");
            let dual_snap0 = get_repo_identity(
                &dual_handle,
                RepoIdentityRequest {
                    repo_id: dual_handle.repo_id().to_string(),
                },
            )
            .await
            .expect("read initial snapshot for dual failure");
            let dual_cfg_path = dual_handle.common_dir().join("config");
            let dual_head_path = dual_handle.git_dir().join("HEAD");
            let dual_head_backup = fs::read(&dual_head_path).expect("backup dual HEAD");
            let dual_cfg_backup_file = env.root_dir.join("dual-mutated-config.bak");
            let dual_cfg_hook = dual_cfg_path.clone();
            let dual_head_hook = dual_head_path.clone();
            let dual_bak_hook = dual_cfg_backup_file.clone();

            let dual_err = set_repo_identity_with_test_hooks(
                &dual_handle,
                RepoIdentityUpdateRequest {
                    repo_id: dual_handle.repo_id().to_string(),
                    operation_id: "op-d-r2-p1-04-dual-rescan-fail".to_string(),
                    expected_config_version: dual_snap0.config_version.clone(),
                    expected_common_git_dir_path: dual_snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Written Before Dual Fail".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                IdentityWriteTestHooks {
                    after_exec_before_post_verify_hook: Some(Box::new(move |key| {
                        if key == RepoIdentityGitConfigKey::UserName {
                            let bytes = fs::read(&dual_cfg_hook).expect("read mutated dual config");
                            fs::write(&dual_bak_hook, &bytes).expect("backup mutated dual config");
                            fs::remove_file(&dual_cfg_hook).expect("remove dual config");
                            fs::create_dir(&dual_cfg_hook)
                                .expect("replace dual config with dir to fail identity readback");
                            fs::remove_file(&dual_head_hook).expect("remove dual HEAD");
                            fs::create_dir(&dual_head_hook)
                                .expect("replace dual HEAD with dir to fail post-write rescan");
                        }
                    })),
                    ..Default::default()
                },
            )
            .await
            .expect_err("simultaneous identity readback and rescan failure must return Err");

            // 恢复双故障目录以便清理
            let _ = fs::remove_dir(&dual_cfg_path);
            fs::write(
                &dual_cfg_path,
                fs::read(&dual_cfg_backup_file).expect("read dual cfg backup"),
            )
            .expect("restore dual config");
            let _ = fs::remove_dir(&dual_head_path);
            fs::write(&dual_head_path, &dual_head_backup).expect("restore dual HEAD");

            assert!(dual_handle.needs_recovery());
            let dual_details = dual_err
                .details
                .as_ref()
                .expect("dual identity + rescan failure must carry merged details");
            assert_eq!(
                dual_details
                    .get("writeSucceeded")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "dual failure must preserve writeSucceeded=true: {dual_details}"
            );
            assert_eq!(
                dual_details
                    .get("anyConfigMutated")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "dual failure must preserve anyConfigMutated=true: {dual_details}"
            );
            assert_eq!(
                dual_details
                    .get("needsRecovery")
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "D-R2-P1-04: post_publish failure must NEVER clobber needsRecovery=true: {dual_details}"
            );
            assert!(
                dual_details
                    .get("rescanError")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "D-R2-P1-04: dual failure must preserve non-empty rescanError: {dual_details}"
            );
        });
}

/// C-R1-P0-01：非快进 Merge、强制 `--no-ff` Merge、分叉 Rebase 与 Pull(Merge/Rebase) 写前路径冲突守卫回归：
/// 覆盖根目录忽略文件、嵌套目录忽略文件、文件与目录同名碰撞，并附同目录不碰撞正例；失败后文件原始字节、HEAD、Index 100% 未变
#[test]
fn c_r1_p0_01_non_ff_merge_rebase_and_pull_protect_ignored_files_nested_dirs_and_file_dir_collisions(
) {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-c-r1-p0-01-ignored-guard",
            "[user]\n\tname = Ignored Guard\n\temail = guard@turret.local\n",
        );
        let repo_dir = env.init_clean_repo("repo-ignored-guard");
        fs::write(
            repo_dir.join(".gitignore"),
            b".env\nconfig/local.env\nout\ncache/\n",
        )
        .expect("write .gitignore");
        env.git_ok(&repo_dir, &["add", ".gitignore"]);
        env.git_ok(&repo_dir, &["commit", "-m", "chore: add gitignore"]);
        let base_oid = env
            .git_ok(&repo_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        // 分支 1：添加根目录 .env 与嵌套 config/local.env（与 main 分叉，测 3-way 非快进 Merge & Rebase）
        env.git_ok(&repo_dir, &["checkout", "-b", "feat/add-ignored-files"]);
        fs::create_dir_all(repo_dir.join("config")).expect("create config dir");
        fs::write(repo_dir.join(".env"), b"REMOTE_ENV=tracked\n").expect("write tracked .env");
        fs::write(
            repo_dir.join("config/local.env"),
            b"REMOTE_NESTED=tracked\n",
        )
        .expect("write tracked config/local.env");
        env.git_ok(&repo_dir, &["add", "-f", ".env", "config/local.env"]);
        env.git_ok(
            &repo_dir,
            &["commit", "-m", "feat: track .env and config/local.env"],
        );

        // 分支 2：添加 out/report.txt（碰撞本地被忽略普通文件 `out`）
        env.git_ok(
            &repo_dir,
            &["checkout", "-b", "feat/dir-collides-file", &base_oid],
        );
        fs::create_dir_all(repo_dir.join("out")).expect("create out dir");
        fs::write(repo_dir.join("out/report.txt"), b"tracked report\n")
            .expect("write out/report.txt");
        env.git_ok(&repo_dir, &["add", "-f", "out/report.txt"]);
        env.git_ok(&repo_dir, &["commit", "-m", "feat: track out/report.txt"]);

        // 分支 3：添加普通文件 cache（碰撞本地被忽略目录 `cache/item.bin`）
        env.git_ok(
            &repo_dir,
            &["checkout", "-b", "feat/file-collides-dir", &base_oid],
        );
        fs::write(repo_dir.join("cache"), b"tracked cache file\n").expect("write cache file");
        env.git_ok(&repo_dir, &["add", "-f", "cache"]);
        env.git_ok(&repo_dir, &["commit", "-m", "feat: track cache file"]);

        // 分支 4：在同目录 config/ 下添加不碰撞的 config/prod.toml（用于正例）
        env.git_ok(
            &repo_dir,
            &["checkout", "-b", "feat/safe-sibling", &base_oid],
        );
        fs::create_dir_all(repo_dir.join("config")).expect("create config dir");
        fs::write(repo_dir.join("config/prod.toml"), b"mode = \"prod\"\n")
            .expect("write config/prod.toml");
        env.git_ok(&repo_dir, &["add", "config/prod.toml"]);
        env.git_ok(
            &repo_dir,
            &["commit", "-m", "feat: add safe config/prod.toml"],
        );

        // 回到 main，先在 main 领先一步之前保留可快进分支 feat/noff-only，然后让 main 推进制造分叉
        env.git_ok(&repo_dir, &["checkout", "main"]);
        fs::write(repo_dir.join("main_diverge.txt"), b"main diverged\n")
            .expect("write main_diverge.txt");
        env.git_ok(&repo_dir, &["add", "main_diverge.txt"]);
        env.git_ok(&repo_dir, &["commit", "-m", "chore: diverge main"]);

        // 从当前 main 切出一个可快进分支 feat/noff-ff，用于验证强制 --no-ff Merge
        env.git_ok(&repo_dir, &["checkout", "-b", "feat/noff-ff"]);
        fs::write(repo_dir.join(".env"), b"NOFF_TRACKED_ENV=1\n").expect("write noff .env");
        env.git_ok(&repo_dir, &["add", "-f", ".env"]);
        env.git_ok(&repo_dir, &["commit", "-m", "feat: add .env on ff branch"]);
        env.git_ok(&repo_dir, &["checkout", "main"]);

        let mgr = env.new_manager();
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-ignored-guard");

        let head_before = env
            .git_ok(&repo_dir, &["rev-parse", "HEAD"])
            .trim()
            .to_string();
        let index_before = env.git_ok(&repo_dir, &["ls-files", "-s"]);
        let index_raw_bytes_before =
            fs::read(repo_dir.join(".git").join("index")).expect("read raw .git/index bytes");

        // 写入所有本地被忽略测试文件与目录
        let local_env_bytes = b"LOCAL_SECRET_DOTENV_MUST_SURVIVE\n";
        let local_nested_bytes = b"LOCAL_NESTED_SECRET_MUST_SURVIVE\n";
        let local_out_file_bytes = b"LOCAL_IGNORED_FILE_OUT\n";
        let local_cache_item_bytes = b"LOCAL_IGNORED_DIR_CACHE_ITEM\n";
        fs::write(repo_dir.join(".env"), local_env_bytes).expect("write local .env");
        fs::create_dir_all(repo_dir.join("config")).expect("create config dir");
        fs::write(repo_dir.join("config/local.env"), local_nested_bytes)
            .expect("write local config/local.env");
        fs::write(repo_dir.join("out"), local_out_file_bytes).expect("write local file out");
        fs::create_dir_all(repo_dir.join("cache")).expect("create local cache dir");
        fs::write(repo_dir.join("cache/item.bin"), local_cache_item_bytes)
            .expect("write local cache/item.bin");

        let assert_state_preserved = |label: &str| {
            assert_eq!(
                fs::read(repo_dir.join(".env")).expect("read .env"),
                local_env_bytes,
                "{label}: .env bytes must be untouched"
            );
            assert_eq!(
                fs::read(repo_dir.join("config/local.env")).expect("read config/local.env"),
                local_nested_bytes,
                "{label}: config/local.env bytes must be untouched"
            );
            assert_eq!(
                fs::read(repo_dir.join("out")).expect("read out"),
                local_out_file_bytes,
                "{label}: out file bytes must be untouched"
            );
            assert_eq!(
                fs::read(repo_dir.join("cache/item.bin")).expect("read cache/item.bin"),
                local_cache_item_bytes,
                "{label}: cache/item.bin bytes must be untouched"
            );
            assert_eq!(
                env.git_ok(&repo_dir, &["rev-parse", "HEAD"]).trim(),
                head_before,
                "{label}: HEAD must remain unchanged"
            );
            assert_eq!(
                env.git_ok(&repo_dir, &["ls-files", "-s"]),
                index_before,
                "{label}: Index must remain unchanged"
            );
            assert_eq!(
                fs::read(repo_dir.join(".git").join("index"))
                    .expect("re-read raw .git/index bytes"),
                index_raw_bytes_before,
                "{label}: raw .git/index bytes must remain byte-for-byte identical"
            );
        };

        let assert_conflict_reason = |err: AppError, label: &str| {
            assert_eq!(err.code, AppErrorCode::RepoConflict, "{label}: {err:?}");
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("local_changes_would_be_overwritten"),
                "{label}: {err:?}"
            );
        };

        // (a) 分叉 3-way Merge 碰撞根目录 .env 与嵌套 config/local.env
        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_3way = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "feat/add-ignored-files".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p001-3way".to_string(),
                expected_state_version: snap.state_version,
            },
            None,
        )
        .await
        .expect_err("diverged 3-way merge must refuse overwriting ignored files");
        assert_conflict_reason(err_3way, "3way-merge");
        assert_state_preserved("3way-merge");

        // (b) 强制 --no-ff Merge 碰撞被忽略 .env
        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_noff = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "feat/noff-ff".to_string(),
                no_fast_forward: true,
                operation_id: "op-cr1-p001-noff".to_string(),
                expected_state_version: snap.state_version,
            },
            None,
        )
        .await
        .expect_err("--no-ff merge must refuse overwriting ignored .env");
        assert_conflict_reason(err_noff, "noff-merge");
        assert_state_preserved("noff-merge");

        // (c1) 文件与目录同名碰撞：本地被忽略普通文件 out vs 目标跟踪 out/report.txt
        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_f2d = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "feat/dir-collides-file".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p001-f2d".to_string(),
                expected_state_version: snap.state_version,
            },
            None,
        )
        .await
        .expect_err("file vs dir collision must refuse overwriting ignored file 'out'");
        assert_conflict_reason(err_f2d, "file-vs-dir-merge");
        assert_state_preserved("file-vs-dir-merge");

        // (c2) 目录与文件同名碰撞：本地被忽略目录 cache/item.bin vs 目标跟踪普通文件 cache
        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_d2f = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "feat/file-collides-dir".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p001-d2f".to_string(),
                expected_state_version: snap.state_version,
            },
            None,
        )
        .await
        .expect_err("dir vs file collision must refuse overwriting ignored dir 'cache'");
        assert_conflict_reason(err_d2f, "dir-vs-file-merge");
        assert_state_preserved("dir-vs-file-merge");

        // (d) 分叉 Rebase 碰撞被忽略文件
        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_rb = rebase_branch(
            &handle,
            RebaseBranchRequest {
                repo_id: handle.repo_id().to_string(),
                onto_ref: "feat/add-ignored-files".to_string(),
                operation_id: "op-cr1-p001-rebase".to_string(),
                expected_state_version: snap.state_version,
            },
            None,
        )
        .await
        .expect_err("diverged rebase must refuse overwriting ignored files");
        assert_conflict_reason(err_rb, "diverged-rebase");
        assert_state_preserved("diverged-rebase");

        // (e) 本地裸远端 Pull(Merge) 与 Pull(Rebase) 碰撞被忽略文件
        let bare_dir = env.root_dir.join("pull-origin.git");
        fs::create_dir_all(&bare_dir).expect("create bare_dir");
        env.git_ok(&bare_dir, &["init", "--bare", "--template=", "-b", "main"]);
        let bare_str = path_for_git_env(&bare_dir).to_string_lossy().into_owned();
        env.git_ok(&repo_dir, &["remote", "add", "origin", &bare_str]);
        env.git_ok(
            &repo_dir,
            &["push", "-u", "origin", "feat/add-ignored-files:main"],
        );
        env.git_ok(
            &repo_dir,
            &["branch", "--set-upstream-to=origin/main", "main"],
        );

        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_pull_merge = pull_remote_with_env(
            &handle,
            PullRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-cr1-p001-pull-merge".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
            &env.envs,
            None,
        )
        .await
        .expect_err("pull merge must refuse overwriting ignored files");
        assert_conflict_reason(err_pull_merge, "pull-merge");
        assert_state_preserved("pull-merge");

        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let err_pull_rebase = pull_remote_with_env(
            &handle,
            PullRequest {
                repo_id: handle.repo_id().to_string(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("main".to_string()),
                strategy: PullStrategy::Rebase,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-cr1-p001-pull-rebase".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
            &env.envs,
            None,
        )
        .await
        .expect_err("pull rebase must refuse overwriting ignored files");
        assert_conflict_reason(err_pull_rebase, "pull-rebase");
        assert_state_preserved("pull-rebase");

        // (f) 正例：同目录 config/ 下被忽略 config/local.env 与目标分支新增 config/prod.toml 互不冲突时 Merge 正常成功且保留 local.env
        let snap = handle.refresh_snapshot(None).await.expect("refresh");
        let ok_merge = merge_branch(
            &handle,
            MergeBranchRequest {
                repo_id: handle.repo_id().to_string(),
                source_ref: "feat/safe-sibling".to_string(),
                no_fast_forward: false,
                operation_id: "op-cr1-p001-safe-sibling".to_string(),
                expected_state_version: snap.state_version,
            },
            None,
        )
        .await
        .expect("non-colliding sibling file inside same directory must merge cleanly");
        assert_eq!(ok_merge.snapshot.operation_kind, RepoOperationKind::None);
        assert!(repo_dir.join("config/prod.toml").exists());
        assert_eq!(
            fs::read(repo_dir.join("config/local.env")).expect("read preserved local.env"),
            local_nested_bytes
        );
    });
}

/// C-R1-P0-02：后端强制删除分支必须要求完整合法的 `expectedOid`，拒绝缺失、空串、空白、短 OID 与非法字符，且原引用 OID 不变
#[test]
fn c_r1_p0_02_force_branch_delete_rejects_missing_empty_and_invalid_expected_oid() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-c-r1-p0-02-force-oid",
            "[user]\n\tname = Force Delete Guard\n\temail = force@turret.local\n",
        );
        let repo_dir = env.init_clean_repo("repo-force-oid");
        env.git_ok(&repo_dir, &["checkout", "-b", "feat/unmerged-victim"]);
        fs::write(repo_dir.join("unmerged.txt"), b"unmerged work\n").expect("write unmerged");
        env.git_ok(&repo_dir, &["add", "unmerged.txt"]);
        env.git_ok(&repo_dir, &["commit", "-m", "feat: unmerged commit"]);
        let victim_oid = env
            .git_ok(&repo_dir, &["rev-parse", "refs/heads/feat/unmerged-victim"])
            .trim()
            .to_string();
        env.git_ok(&repo_dir, &["checkout", "main"]);

        let mgr = env.new_manager();
        let (handle, snap0) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-force-oid");

        let invalid_cases: Vec<(&str, Option<String>)> = vec![
            ("missing", None),
            ("empty", Some(String::new())),
            ("whitespace", Some("   \t ".to_string())),
            ("short-hex", Some("deadbeef".to_string())),
            ("non-hex-40", Some("z".repeat(40))),
        ];

        for (label, bad_oid) in invalid_cases {
            let err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/unmerged-victim".to_string(),
                    force: true,
                    operation_id: format!("op-cr1-p002-bad-{label}"),
                    expected_state_version: snap0.state_version,
                    expected_oid: bad_oid,
                },
                None,
            )
            .await
            .expect_err(&format!("force delete with {label} expectedOid must fail"));
            assert_eq!(
                err.code,
                AppErrorCode::InvalidInput,
                "{label}: expected InvalidInput, got {err:?}"
            );
            assert_eq!(
                env.git_ok(&repo_dir, &["rev-parse", "refs/heads/feat/unmerged-victim"])
                    .trim(),
                victim_oid,
                "{label}: victim branch ref must remain untouched"
            );
        }

        // 正例：携带完整精确 expectedOid 强删成功
        let ok = branch_delete(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "feat/unmerged-victim".to_string(),
                force: true,
                operation_id: "op-cr1-p002-valid-oid".to_string(),
                expected_state_version: snap0.state_version,
                expected_oid: Some(victim_oid),
            },
            None,
        )
        .await
        .expect("force delete with exact full expectedOid must succeed");
        assert!(
            !ok.refs
                .local_branches
                .iter()
                .any(|b| b.short_name == "feat/unmerged-victim"),
            "deleted branch must no longer appear in refs"
        );
    });
}

/// C-R2-P0-01：拒绝本地符号引用进入普通分支删除，写前复核拦截预检后被替换为符号引用的分支，并全程使用 `--no-deref` 不误删目标分支
#[test]
fn c_r2_p0_01_branch_delete_refuses_local_symrefs_and_uses_no_deref() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-c-r2-p0-01-symref-delete",
            "[user]\n\tname = Symref Guard\n\temail = symref@turret.local\n",
        );
        let repo_dir = env.init_clean_repo("repo-symref");
        let main_oid = env
            .git_ok(&repo_dir, &["rev-parse", "refs/heads/main"])
            .trim()
            .to_string();

        env.git_ok(&repo_dir, &["branch", "other", &main_oid]);
        env.git_ok(&repo_dir, &["branch", "victim", &main_oid]);
        // 构造指向当前分支 main 的符号引用与指向其他分支 other 的符号引用
        env.git_ok(
            &repo_dir,
            &["symbolic-ref", "refs/heads/alias-head", "refs/heads/main"],
        );
        env.git_ok(
            &repo_dir,
            &["symbolic-ref", "refs/heads/alias-other", "refs/heads/other"],
        );

        let mgr = env.new_manager();
        let (handle, _snap0) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo-symref");

        // 1. list_refs 排除本地符号引用，不作为普通可删分支暴露
        let refs = crate::git::reader::list_refs(
            &handle,
            ListRefsRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("list_refs must succeed");
        assert!(
            !refs
                .local_branches
                .iter()
                .any(|b| b.short_name == "alias-head" || b.short_name == "alias-other"),
            "list_refs must exclude local symbolic refs: {:?}",
            refs.local_branches
                .iter()
                .map(|b| b.short_name.as_str())
                .collect::<Vec<_>>()
        );

        // 2. 删除指向当前分支的符号引用 alias-head -> 拒绝且 main / HEAD / Index 未变
        let head_before = env
            .git_ok(&repo_dir, &["symbolic-ref", "HEAD"])
            .trim()
            .to_string();
        let index_before = env.git_ok(&repo_dir, &["ls-files", "-s"]);

        for (alias, target_ref) in [
            ("alias-head", "refs/heads/main"),
            ("alias-other", "refs/heads/other"),
        ] {
            let cur_ver = handle.latest_snapshot().state_version;
            let err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: alias.to_string(),
                    force: true,
                    operation_id: format!("op-cr2-p001-{alias}"),
                    expected_state_version: cur_ver,
                    expected_oid: Some(main_oid.clone()),
                },
                None,
            )
            .await
            .expect_err(&format!("deleting local symref '{alias}' must be refused"));
            assert_eq!(err.code, AppErrorCode::InvalidInput, "{alias}: {err:?}");
            assert_eq!(
                err.details
                    .as_ref()
                    .and_then(|d| d.get("reason"))
                    .and_then(serde_json::Value::as_str),
                Some("symbolic_branch_ref_not_deletable")
            );
            assert_eq!(
                env.git_ok(&repo_dir, &["rev-parse", target_ref]).trim(),
                main_oid,
                "{alias}: target ref {target_ref} must remain intact"
            );
            assert_eq!(
                env.git_ok(&repo_dir, &["symbolic-ref", &format!("refs/heads/{alias}")])
                    .trim(),
                target_ref,
                "{alias}: symbolic ref itself must remain intact"
            );
        }

        // 3. TOCTOU 竞态：普通直接分支 victim 通过预检后，在写入紧邻前被替换为指向同 OID `refs/heads/other` 的符号引用 ->
        //    写锁内复核拦截并返回 `symbolic_branch_ref_not_deletable`，`refs/heads/other` 完好无损
        let env_state_hook = env.env_state.clone();
        let envs_hook = env.envs.clone();
        let repo_dir_hook = repo_dir.clone();
        let snap_race = handle.refresh_snapshot(None).await.expect("refresh");
        let race_err = branch_delete_internal(
            &handle,
            BranchDeleteRequest {
                repo_id: handle.repo_id().to_string(),
                name: "victim".to_string(),
                force: true,
                operation_id: "op-cr2-p001-toctou-symref".to_string(),
                expected_state_version: snap_race.state_version,
                expected_oid: Some(main_oid.clone()),
            },
            None,
            Some(Box::new(move || {
                let out = build_isolated_test_git_cmd(
                    &env_state_hook,
                    &repo_dir_hook,
                    &["symbolic-ref", "refs/heads/victim", "refs/heads/other"],
                    &envs_hook,
                )
                .output()
                .expect("replace direct ref with symbolic-ref in hook");
                assert!(
                    out.status.success(),
                    "hook symbolic-ref failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            })),
        )
        .await
        .expect_err("mid-delete replacement of branch with symref must be refused");
        assert_eq!(race_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            race_err
                .details
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(serde_json::Value::as_str),
            Some("symbolic_branch_ref_not_deletable")
        );
        assert_eq!(
            env.git_ok(&repo_dir, &["rev-parse", "refs/heads/other"])
                .trim(),
            main_oid,
            "refs/heads/other must NOT be deleted when victim becomes symref to it"
        );
        assert_eq!(
            env.git_ok(&repo_dir, &["symbolic-ref", "HEAD"]).trim(),
            head_before
        );
        assert_eq!(env.git_ok(&repo_dir, &["ls-files", "-s"]), index_before);
    });
}

/// 11A-P0-02：Clone 安全清理基线回归：
/// 1) `GitNotStarted`（Git 未启动）时 `repo/.git/description` 绝不按名称白名单放行，必须返回 `RetainedUncertain` 且保留原字节；
/// 2) `GitStartedNoManifest` 时向 `repo/.git/description` 写入非模板自定义内容必须返回 `RetainedUncertain` 并保留原字节；
/// 3) 审计完成后对已跟踪文件执行同 inode 等长原位改写，最终删除前 SHA-256 复核必须捕获并返回 `RetainedUncertain` 且保留改写后的字节。
#[test]
fn p0_02_11a_clone_cleanup_blocks_pre_spawn_dotgit_and_post_audit_same_length_overwrite() {
    use std::io::{Seek, SeekFrom, Write};

    let rt = build_test_rt();
    rt.block_on(async {
            let remote = TempBareRemote::new("turret-11a-p0-02-remote");
            let dest_root = ExclusiveTempDir::new_or_panic("turret-11a-p0-02-dest");

            // 1. GitNotStarted：Git 尚未启动时在 staging/repo/.git/description 放入内容 -> 不得按文件名白名单放行
            let pre_target = dest_root.path().join("pre-spawn-target");
            let resolved_pre =
                resolve_and_validate_repo_target_path(&pre_target.to_string_lossy(), false)
                    .expect("resolve pre-spawn target");
            let pre_ctx = create_owned_clone_staging_dir_sync(
                &resolved_pre,
                "op-11a-p0-02-pre-spawn",
                None,
            )
            .ok()
            .expect("create pre-spawn staging ctx");
            let pre_dotgit = pre_ctx.clone_work_dir.join(".git");
            fs::create_dir_all(&pre_dotgit).expect("create fake repo/.git before git spawn");
            let pre_desc_path = pre_dotgit.join("description");
            let pre_desc_bytes = b"USER_DATA_BEFORE_GIT_SPAWN\n";
            fs::write(&pre_desc_path, pre_desc_bytes).expect("write fake .git/description");

            let (pre_status, pre_retained) = cleanup_clone_staging_dir_async(
                &pre_ctx,
                &remote.env_state,
                &remote.iso_envs,
                CloneCleanupBaseline::GitNotStarted,
            )
            .await;
            assert_eq!(pre_status, CloneCleanupStatus::RetainedUncertain);
            assert!(pre_retained.is_some());
            assert_eq!(
                fs::read(&pre_desc_path).expect("pre-spawn .git/description must survive"),
                pre_desc_bytes
            );

            // 2. GitStartedNoManifest：向 repo/.git/description 写入非 Git 模板自定义内容 -> 拒绝仅凭文件名推定归属
            let nomanifest_target = dest_root.path().join("no-manifest-target");
            let resolved_nm =
                resolve_and_validate_repo_target_path(&nomanifest_target.to_string_lossy(), false)
                    .expect("resolve no-manifest target");
            let nm_ctx = create_owned_clone_staging_dir_sync(
                &resolved_nm,
                "op-11a-p0-02-no-manifest",
                None,
            )
            .ok()
            .expect("create no-manifest staging ctx");
            let clone_out = build_isolated_test_git_cmd(
                &remote.env_state,
                &nm_ctx.staging_dir,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "clone",
                    "--branch",
                    "main",
                    "--",
                    &remote.file_url(),
                    &nm_ctx.clone_work_dir.to_string_lossy(),
                ],
                &remote.iso_envs,
            )
            .output()
            .expect("run real git clone into staging");
            assert!(clone_out.status.success());
            let forged_desc_path = nm_ctx.clone_work_dir.join(".git").join("description");
            let forged_desc_bytes = b"FORGED_NON_TEMPLATE_USER_SECRET_DESCRIPTION\n";
            fs::write(&forged_desc_path, forged_desc_bytes)
                .expect("overwrite .git/description with custom user text");

            let (nm_status, nm_retained) = cleanup_clone_staging_dir_async(
                &nm_ctx,
                &remote.env_state,
                &remote.iso_envs,
                CloneCleanupBaseline::GitStartedNoManifest,
            )
            .await;
            assert_eq!(nm_status, CloneCleanupStatus::RetainedUncertain);
            assert!(nm_retained.is_some());
            assert_eq!(
                fs::read(&forged_desc_path).expect("forged .git/description must survive"),
                forged_desc_bytes
            );

            // 3. 审计后同 inode 等长原位改写：审计通过拿到 AuditedStagingDeletePlan 后，
            //    对 README.md 在不换 inode、不改字节长度的前提下原位覆写首字节，最终删除阶段必须检出 SHA-256 漂移并保留现场
            let inplace_target = dest_root.path().join("same-len-overwrite-target");
            let resolved_ip =
                resolve_and_validate_repo_target_path(&inplace_target.to_string_lossy(), false)
                    .expect("resolve inplace target");
            let ip_ctx = create_owned_clone_staging_dir_sync(
                &resolved_ip,
                "op-11a-p0-02-same-len",
                None,
            )
            .ok()
            .expect("create inplace staging ctx");
            let clone_ip_out = build_isolated_test_git_cmd(
                &remote.env_state,
                &ip_ctx.staging_dir,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "clone",
                    "--branch",
                    "main",
                    "--",
                    &remote.file_url(),
                    &ip_ctx.clone_work_dir.to_string_lossy(),
                ],
                &remote.iso_envs,
            )
            .output()
            .expect("run real git clone for same-length overwrite test");
            assert!(clone_ip_out.status.success());

            // 3（RES-R1-P0-03）. 使用真实计划构建与两遍删除路径（不手工调整计划顺序）：
            //    在真实 cleanup 流程完成计划构建后、两遍句柄复核删除前对 README.md 执行同 inode 等长原位改写，
            //    验证不仅 README.md，而且整个暂存目录全部文件均未被提前删除并返回 RetainedUncertain
            let readme_path = ip_ctx.clone_work_dir.join("README.md");
            let original_readme = fs::read(&readme_path).expect("read original README.md");
            assert!(!original_readme.is_empty());
            let readme_identity =
                platform::symlink_file_identity(&readme_path).expect("stat README.md identity");
            let mut mutated_same_len = original_readme.clone();
            mutated_same_len[0] = if mutated_same_len[0] == b'X' { b'Y' } else { b'X' };
            assert_eq!(mutated_same_len.len(), original_readme.len());

            let readme_for_hook = readme_path.clone();
            let mutated_for_hook = mutated_same_len.clone();
            let (status_after_overwrite, retained_ip) =
                cleanup_clone_staging_dir_with_hooks_async(
                    &ip_ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                    None,
                    AUX_GIT_TIMEOUT,
                    Some(Box::new(move || {
                        let mut f = fs::OpenOptions::new()
                            .write(true)
                            .open(&readme_for_hook)
                            .expect("open README.md in-place without truncating or recreating inode");
                        f.seek(SeekFrom::Start(0)).expect("seek start");
                        f.write_all(&mutated_for_hook)
                            .expect("write same-length in-place mutation");
                        f.sync_all().expect("sync in-place mutation");
                        assert_eq!(
                            platform::symlink_file_identity(&readme_for_hook)
                                .expect("re-stat README.md"),
                            readme_identity,
                            "in-place overwrite must keep identical file identity (inode/dev)"
                        );
                        assert_eq!(
                            fs::metadata(&readme_for_hook)
                                .expect("re-meta README.md")
                                .len(),
                            mutated_for_hook.len() as u64,
                            "in-place overwrite must keep exact same file length"
                        );
                    })),
                )
                .await;
            assert_eq!(
                status_after_overwrite,
                CloneCleanupStatus::RetainedUncertain,
                "same-length in-place overwrite after real plan build must be caught by Pass-1 SHA-256 check and retained"
            );
            assert!(retained_ip.is_some());
            assert_eq!(
                fs::read(&readme_path).expect("overwritten README.md must survive untouched"),
                mutated_same_len
            );
            assert!(
                ip_ctx.clone_work_dir.join(".git").join("HEAD").is_file(),
                "Pass-1 pre-delete full verification must leave all other files untouched when any entry drifted"
            );
        });
}

/// RES-R2-P0-01 / RES-R2-P1-13：真实目标仓 `git config --local` 写入边界可控屏障全平台回归（零条件跳过）：
/// 逐项验证 (1) `before_spawn_hook` 与 `during_pre_spawn_fs_check_hook` 将 `config` 替换为指向仓外诱饵的文件符号链接；
/// (2) `during_pre_spawn_fs_check_hook` 对 `config` 执行同 inode 原地改写；
/// (3) `during_pre_spawn_fs_check_hook` 植入外部普通 `config.lock`；
/// (4) `during_pre_spawn_fs_check_hook` 将 `config` 硬链接到外部文件；
/// (5) 全平台 `.git` 目录重命名/重解析点保护（Windows OS 级禁止目录重命名；POSIX 写后检测漂移并保护诱饵零改动且置位 `needs_recovery`）。
#[test]
fn res_r2_p0_01_identity_during_exec_and_before_lock_commit_barriers_protect_repo_decoy_and_lock() {
    use std::io::{Seek, SeekFrom, Write};

    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-res-r2-p0-01-barriers",
                "[user]\n\tname = Global Barrier\n\temail = barrier@turret.local\n",
            );
            let mgr = env.new_manager();

            let decoy_cfg = env.root_dir.join("decoy-outside.gitconfig");
            let decoy_bytes =
                b"[core]\n\trepositoryformatversion = 0\n[user]\n\tname = DECOY_UNTOUCHED\n";
            fs::write(&decoy_cfg, decoy_bytes).expect("write decoy config");

            // 场景 1 & 2：分别在 before_spawn_hook 与 during_pre_spawn_fs_check_hook 将 config 替换为指向诱饵的文件符号链接
            for stage in ["before_spawn_symlink", "during_pre_spawn_symlink"] {
                let repo_dir = env.init_clean_repo(&format!("repo-{stage}"));
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo");
                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap");
                let cfg_path = handle.common_dir().join("config");
                let orig_bytes = fs::read(&cfg_path).expect("read orig cfg");
                let cfg_hook = cfg_path.clone();
                let decoy_hook = decoy_cfg.clone();
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);
                let hook_fn: Box<dyn FnMut(RepoIdentityGitConfigKey) + Send + 'static> =
                    Box::new(move |key| {
                        if key == RepoIdentityGitConfigKey::UserName {
                            hook_fired_cb.store(true, Ordering::Release);
                            fs::remove_file(&cfg_hook).expect("remove cfg in barrier");
                            let _ = create_test_file_symlink(&decoy_hook, &cfg_hook);
                        }
                    });
                let hooks = if stage == "before_spawn_symlink" {
                    IdentityWriteTestHooks {
                        before_spawn_hook: Some(hook_fn),
                        ..Default::default()
                    }
                } else {
                    IdentityWriteTestHooks {
                        during_pre_spawn_fs_check_hook: Some(hook_fn),
                        ..Default::default()
                    }
                };
                let resp = set_repo_identity_with_test_hooks(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: format!("op-{stage}"),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Must Never Reach Decoy".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    hooks,
                )
                .await
                .expect("symlink swap in barrier returns structured failure");
                assert!(
                    hook_fired.load(Ordering::Acquire),
                    "{stage}: barrier hook must have fired"
                );
                assert!(!resp.all_succeeded, "{stage}: must fail");
                assert!(!resp.results[0].succeeded, "{stage}: field 0 must fail");
                assert_eq!(
                    resp.results[0]
                        .error
                        .as_ref()
                        .and_then(|e| e.details.as_ref())
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("local_config_symlink"),
                    "{stage}: must report local_config_symlink"
                );
                assert_eq!(
                    fs::read(&decoy_cfg).expect("re-read decoy"),
                    decoy_bytes,
                    "{stage}: outside decoy must be 100% untouched"
                );
                assert!(
                    !handle.common_dir().join("config.lock").exists(),
                    "{stage}: no stale config.lock should exist"
                );
                remove_test_link_entry(&cfg_path);
                fs::write(&cfg_path, &orig_bytes).expect("restore orig cfg");
            }

            // 场景 3：during_pre_spawn_fs_check_hook 对 config 执行同 inode 原地改写 -> 拒绝且不覆盖并发写入，无残留 lock
            {
                let repo_dir = env.init_clean_repo("repo-inplace-commit");
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo");
                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap");
                let cfg_path = handle.common_dir().join("config");
                let orig_bytes = fs::read(&cfg_path).expect("read orig cfg");
                let expected_inplace = [
                    orig_bytes.as_slice(),
                    b"\n[turret]\n\tinplace = preserved\n",
                ]
                .concat();
                let cfg_hook = cfg_path.clone();
                let expected_hook = expected_inplace.clone();
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);
                let resp = set_repo_identity_with_test_hooks(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-inplace-commit".to_string(),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Must Not Clobber Inplace".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    IdentityWriteTestHooks {
                        during_pre_spawn_fs_check_hook: Some(Box::new(move |key| {
                            if key == RepoIdentityGitConfigKey::UserName {
                                hook_fired_cb.store(true, Ordering::Release);
                                let mut f = fs::OpenOptions::new()
                                    .write(true)
                                    .open(&cfg_hook)
                                    .expect("open cfg in-place");
                                f.seek(SeekFrom::Start(0)).expect("seek");
                                f.write_all(&expected_hook).expect("write in-place");
                                f.sync_all().expect("sync");
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await
                .expect("in-place mutation before spawn returns structured stale response");
                assert!(
                    hook_fired.load(Ordering::Acquire),
                    "inplace barrier hook must have fired"
                );
                assert!(!resp.all_succeeded);
                assert!(!resp.results[0].succeeded);
                assert_eq!(
                    resp.results[0].error.as_ref().map(|e| e.code),
                    Some(AppErrorCode::StaleState)
                );
                assert_eq!(
                    fs::read(&cfg_path).expect("re-read in-place config"),
                    expected_inplace,
                    "concurrent same-inode in-place edit must NOT be overwritten"
                );
                assert!(!handle.common_dir().join("config.lock").exists());
            }

            // 场景 4：during_pre_spawn_fs_check_hook 植入外部普通 config.lock -> 拒绝写入且绝不误删外部锁文件
            // 注：按 Q11 要求身份写入由原生 `git config --local` 直接在真实仓库执行（不再由 Rust 接管 config.lock 提交），
            //     原生 Git 内部不存在锁提交前 Rust 回调，故此处验证原生 Git 启动边界的外部 config.lock 保护。
            {
                let repo_dir = env.init_clean_repo("repo-lock-replaced");
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo");
                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap");
                let cfg_path = handle.common_dir().join("config");
                let orig_bytes = fs::read(&cfg_path).expect("read orig cfg");
                let lock_path = handle.common_dir().join("config.lock");
                let foreign_lock_bytes = b"EXTERNAL_LOCK_OWNER_DO_NOT_DELETE\n";
                let lock_hook = lock_path.clone();
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);
                let resp = set_repo_identity_with_test_hooks(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-lock-replaced".to_string(),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Must Not Commit Foreign Lock".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    IdentityWriteTestHooks {
                        during_pre_spawn_fs_check_hook: Some(Box::new(move |key| {
                            if key == RepoIdentityGitConfigKey::UserName {
                                hook_fired_cb.store(true, Ordering::Release);
                                fs::write(&lock_hook, foreign_lock_bytes)
                                    .expect("plant foreign config.lock");
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await
                .expect("external config.lock returns structured failure");
                assert!(
                    hook_fired.load(Ordering::Acquire),
                    "external lock barrier hook must have fired"
                );
                assert!(!resp.all_succeeded);
                assert!(!resp.results[0].succeeded);
                assert_eq!(
                    resp.results[0].error.as_ref().map(|e| e.code),
                    Some(AppErrorCode::ExternalLock)
                );
                assert_eq!(fs::read(&cfg_path).expect("orig cfg untouched"), orig_bytes);
                assert_eq!(
                    fs::read(&lock_path).expect("foreign config.lock must NOT be deleted"),
                    foreign_lock_bytes
                );
                let _ = fs::remove_file(&lock_path);
            }

            // 场景 5（全平台确定性预期，零条件放宽）：
            // 5a) 硬链接拦截；
            // 5b) 执行期重命名 `.git` 并替换为诱饵符号链接：
            //     - POSIX：必须成功重命名并替换为诱饵符号链接；不仅诱饵零改动，且移走的原始 `.git/config` 必须经钉住 fd 回滚恢复为写前精确字节、不得残留 `config.lock`，调用失败且置位 `needs_recovery`；
            //     - Windows：不含 FILE_SHARE_DELETE 的目录锚定句柄必须在内核层直接阻止 rename（确定性断言 rename Err）。
            {
                let repo_dir = env.init_clean_repo("repo-dir-rename-barrier");
                let decoy_repo = env.init_clean_repo("repo-dir-rename-decoy");
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo");
                let snap_hl = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap for hardlink check");
                let cfg_hl = handle.common_dir().join("config");
                let outside_hl = env.root_dir.join("outside-cfg-hardlink.tmp");
                let orig_hl_bytes = fs::read(&cfg_hl).expect("read cfg before hardlink");
                let cfg_hl_hook = cfg_hl.clone();
                let outside_hl_hook = outside_hl.clone();
                let hl_resp = set_repo_identity_with_test_hooks(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-hardlink-barrier".to_string(),
                        expected_config_version: snap_hl.config_version.clone(),
                        expected_common_git_dir_path: snap_hl.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Must Never Write Hardlinked Config".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    IdentityWriteTestHooks {
                        during_pre_spawn_fs_check_hook: Some(Box::new(move |key| {
                            if key == RepoIdentityGitConfigKey::UserName {
                                fs::hard_link(&cfg_hl_hook, &outside_hl_hook)
                                    .expect("create outside hardlink to config");
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await
                .expect("hardlinked config returns structured failure");
                assert!(!hl_resp.all_succeeded);
                assert!(!hl_resp.results[0].succeeded);
                assert_eq!(
                    hl_resp.results[0]
                        .error
                        .as_ref()
                        .and_then(|e| e.details.as_ref())
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("local_config_hardlinked")
                );
                assert_eq!(
                    fs::read(&outside_hl).expect("outside hl untouched"),
                    orig_hl_bytes
                );
                fs::remove_file(&outside_hl).expect("remove outside hardlink");

                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap for dir rename check");
                let orig_git_dir = repo_dir.join(".git");
                let moved_git_dir = repo_dir.join(".git_moved_aside");
                let orig_cfg_bytes = fs::read(orig_git_dir.join("config")).expect("orig cfg");
                let decoy_git_dir = decoy_repo.join(".git");
                let decoy_cfg_bytes = fs::read(decoy_git_dir.join("config")).expect("decoy cfg");
                let is_windows = platform::current_platform() == PlatformTarget::Windows;
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);
                let orig_gd_hook = orig_git_dir.clone();
                let moved_gd_hook = moved_git_dir.clone();
                let decoy_gd_hook = decoy_git_dir.clone();

                let outcome = set_repo_identity_with_test_hooks(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-dir-rename-barrier".to_string(),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Must Never Touch Decoy On Rename".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                    IdentityWriteTestHooks {
                        during_git_exec_hook: Some(Box::new(move |key| {
                            if key == RepoIdentityGitConfigKey::UserName {
                                hook_fired_cb.store(true, Ordering::Release);
                                if is_windows {
                                    assert!(
                                        fs::rename(&orig_gd_hook, &moved_gd_hook).is_err(),
                                        "Windows: pinned dir handle without FILE_SHARE_DELETE must reject .git rename"
                                    );
                                } else {
                                    fs::rename(&orig_gd_hook, &moved_gd_hook)
                                        .expect("POSIX: rename .git aside during exec must succeed");
                                    let _ = create_test_directory_reparse_or_symlink(
                                        &decoy_gd_hook,
                                        &orig_gd_hook,
                                    );
                                }
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await;

                assert!(
                    hook_fired.load(Ordering::Acquire),
                    "during_git_exec_hook must have executed"
                );
                assert_eq!(
                    fs::read(decoy_git_dir.join("config")).expect("decoy cfg"),
                    decoy_cfg_bytes,
                    "decoy .git/config must remain byte-for-byte untouched on every platform"
                );
                assert!(!decoy_git_dir.join("config.lock").exists());

                if is_windows {
                    assert!(
                        !moved_git_dir.exists(),
                        "Windows: OS-pinned directory handle must prevent .git rename"
                    );
                    let resp = outcome.expect("Windows: write succeeds safely when OS prevents dir rename");
                    assert!(resp.all_succeeded);
                } else {
                    // POSIX：恢复 dd25e4e 的完整两条断言——移走的原始 .git/config 与写前字节完全一致且无残留 config.lock
                    assert_eq!(
                        fs::read(moved_git_dir.join("config"))
                            .expect("read moved original .git/config"),
                        orig_cfg_bytes,
                        "POSIX: moved original .git/config must match pre-write bytes exactly"
                    );
                    assert!(
                        !moved_git_dir.join("config.lock").exists(),
                        "POSIX: moved original .git must NOT leave stale config.lock"
                    );
                    match outcome {
                        Ok(resp) => {
                            assert!(!resp.all_succeeded);
                            assert!(!resp.results[0].succeeded);
                            assert_eq!(
                                resp.results[0]
                                    .error
                                    .as_ref()
                                    .and_then(|e| e.details.as_ref())
                                    .and_then(|d| d.get("writeSucceeded"))
                                    .and_then(serde_json::Value::as_bool),
                                Some(false),
                                "POSIX: drifted directory rename must never report writeSucceeded=true"
                            );
                        }
                        Err(err) => {
                            assert!(matches!(
                                err.code,
                                AppErrorCode::IoError | AppErrorCode::StaleState
                            ));
                        }
                    }
                    assert!(
                        handle.needs_recovery(),
                        "POSIX: directory rename drift during exec must trigger needs_recovery"
                    );
                    remove_test_link_entry(&orig_git_dir);
                    fs::rename(&moved_git_dir, &orig_git_dir).expect("restore .git");
                }
            }
        });
}

/// 跨平台零 `#[cfg]` 编译“首次 `--replace-all` 写入后（可选追加外部编辑）以 exit 1 退出，后续调用正常透传”的 Git 替身二进制，专用于 NARROW-P0-02 回滚边界回归
fn build_fail_once_config_write_git_double_bytes() -> &'static [u8] {
    static DOUBLE_BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    DOUBLE_BYTES.get_or_init(|| {
            let build_dir = ExclusiveTempDir::new_or_panic("turret-fail-once-cfg-git-double");
            let src_path = build_dir.path().join("fail_once_cfg_git.rs");
            let is_windows = platform::current_platform() == PlatformTarget::Windows;
            let out_name = if is_windows { "git.exe" } else { "git" };
            let out_path = build_dir.path().join(out_name);
            let inner_imports = if is_windows {
                "use std::os::windows::process::CommandExt;\n"
            } else {
                ""
            };
            let inner_flag = if is_windows {
                "    const CREATE_NO_WINDOW: u32 = 0x0800_0000;\n    inner.creation_flags(CREATE_NO_WINDOW);\n"
            } else {
                ""
            };
            let src = format!(
                r#"use std::env;
use std::fs;
use std::io::Write;
{inner_imports}use std::process::{{Command, Stdio}};

fn main() {{
    let exe = env::current_exe().expect("resolve double exe");
    let dir = exe.parent().expect("parent");
    let real_git = fs::read_to_string(dir.join("real_git.cfg"))
        .expect("read real_git.cfg")
        .trim()
        .to_string();
    let args_os: Vec<std::ffi::OsString> = env::args_os().skip(1).collect();
    let is_config_write = args_os.iter().any(|a| a == "config")
        && args_os.iter().any(|a| a == "--replace-all" || a == "--unset-all");
    let arm_path = dir.join("fail_once_armed.flag");
    let trigger_fail = is_config_write && fs::remove_file(&arm_path).is_ok();

    let mut inner = Command::new(&real_git);
    inner
        .args(&args_os)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
{inner_flag}    let status = inner.status().expect("spawn real git");
    if trigger_fail {{
        let append_cfg = dir.join("extra_append.cfg");
        if let Ok(raw) = fs::read_to_string(&append_cfg) {{
            if let Some((target_path, extra_text)) = raw.split_once('\n') {{
                let mut f = fs::OpenOptions::new()
                    .append(true)
                    .open(target_path.trim())
                    .expect("open target config for simulated external edit");
                f.write_all(extra_text.as_bytes()).expect("append external edit");
                f.sync_all().expect("sync external edit");
            }}
        }}
        eprintln!("simulated crash after first local config write");
        std::process::exit(1);
    }}
    std::process::exit(status.code().unwrap_or(1));
}}
"#
            );
            fs::write(&src_path, src).expect("write fail_once_cfg_git.rs");
            let rustc_bin = std::env::var_os("RUSTC").unwrap_or_else(|| {
                if is_windows {
                    OsString::from("rustc.exe")
                } else {
                    OsString::from("rustc")
                }
            });
            let template_spec = platform::build_git_command_spec(
                platform::current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let compile_spec = platform::OsCommandSpec {
                program: rustc_bin,
                args: vec![
                    OsString::from("--edition=2021"),
                    src_path.as_os_str().to_os_string(),
                    OsString::from("-o"),
                    out_path.as_os_str().to_os_string(),
                ],
                cwd: Some(build_dir.path().to_path_buf()),
                policy: template_spec.policy,
            };
            let out = platform::build_std_command_os(&compile_spec)
                .output()
                .expect("compile fail_once_cfg_git double");
            assert!(
                out.status.success(),
                "rustc failed compiling fail_once_cfg_git:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read(&out_path).expect("read compiled fail_once_cfg_git bytes")
        })
}

/// RES-R2-P0-01 / NARROW-P0-02 专项回归：
/// 1) 无等号 `[commit]\n\tgpgSign\n` 写法下写后崩溃回滚：必须恢复为有效 `Enabled`（`"true"`，绝不写成空串关闭签名），
///    且因无法原字节精确复原，绝不误报 `VerifiedNoOp`，必须标记结果不确定并置位 `needs_recovery`；
/// 2) 写后崩溃同时存在外部并发修改 `.git/config`：回滚前必须检出非目标键变化并拒绝回滚，保留外部修改且进入真实恢复；
/// 3) 含非 UTF-8 原始字节的配置值写后崩溃：拒绝经 UTF-8 参数有损回滚，进入不确定状态并置位 `needs_recovery`。
#[test]
fn res_r2_narrow_p0_02_identity_valueless_gpgsign_rollback_and_external_edit_protection() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-res-r2-narrow-p0-02-rb",
                "[user]\n\tname = Global RB\n\temail = rb@turret.local\n",
            );
            let real_git = env.env_state.resolve_git_program(None);
            let exe_name = if platform::current_platform() == PlatformTarget::Windows {
                "git.exe"
            } else {
                "git"
            };
            let make_double_mgr = |label: &str, extra_append: Option<(PathBuf, &str)>| {
                let bin_dir = env.root_dir.join(format!("bin-{label}"));
                fs::create_dir_all(&bin_dir).expect("create double bin dir");
                let exe_path = bin_dir.join(exe_name);
                fs::write(&exe_path, build_fail_once_config_write_git_double_bytes())
                    .expect("write fail_once double");
                if platform::current_platform() != PlatformTarget::Windows {
                    platform::set_executable_permissions(&exe_path)
                        .expect("chmod fail_once double");
                }
                fs::write(bin_dir.join("real_git.cfg"), format!("{real_git}\n"))
                    .expect("write real_git.cfg");
                fs::write(bin_dir.join("fail_once_armed.flag"), b"1")
                    .expect("arm fail_once flag");
                if let Some((cfg_path, extra_text)) = extra_append {
                    fs::write(
                        bin_dir.join("extra_append.cfg"),
                        format!("{}\n{extra_text}", cfg_path.display()),
                    )
                    .expect("write extra_append.cfg");
                }
                let double_env = EnvFixState::with_prepended_path_for_test(bin_dir);
                let mgr = RepoManager::new_with_data_dir(
                    double_env,
                    env.root_dir.join(format!("app-data-{label}")),
                );
                mgr.set_git_env_overrides(env.envs.clone());
                mgr
            };

            // 场景 1：无等号 `[commit]\n\tgpgSign\n` + 写后崩溃 -> 回滚保留 Enabled 且绝不误报 VerifiedNoOp
            {
                let repo_dir = env.init_clean_repo("repo-valueless-gpgsign");
                let cfg_path = repo_dir.join(".git").join("config");
                let mut cfg_bytes = fs::read(&cfg_path).expect("read cfg");
                cfg_bytes.extend_from_slice(b"\n[commit]\n\tgpgSign\n");
                fs::write(&cfg_path, &cfg_bytes).expect("write valueless gpgSign");
                assert_eq!(
                    env.git_ok(&repo_dir, &["config", "--local", "--type=bool", "commit.gpgSign"])
                        .trim(),
                    "true",
                    "valueless commit.gpgSign must evaluate to true before write"
                );

                let mgr = make_double_mgr("valueless-gpg", None);
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo-valueless-gpgsign");
                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read identity snap");
                assert_eq!(snap.gpg_sign.local_setting, GpgSignSetting::Enabled);
                assert_eq!(snap.gpg_sign.effective_enabled, Some(true));

                let resp = set_repo_identity(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-valueless-gpg-crash".to_string(),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Keep,
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Set {
                            value: GpgSignSetting::Disabled,
                        },
                    },
                )
                .await
                .expect("valueless gpgSign crash returns structured response");

                assert!(!resp.all_succeeded);
                let gpg_res = resp
                    .results
                    .iter()
                    .find(|r| r.field == RepoIdentityField::GpgSign)
                    .expect("GpgSign field result must exist");
                assert!(!gpg_res.succeeded);
                // 绝不能因无等号写成空串而把 commit.gpgSign 静默关成 false！
                assert_eq!(
                    env.git_ok(&repo_dir, &["config", "--local", "--type=bool", "commit.gpgSign"])
                        .trim(),
                    "true",
                    "NARROW-P0-02: rollback of valueless commit.gpgSign must keep signing enabled (true)"
                );
                let details = gpg_res
                    .error
                    .as_ref()
                    .and_then(|e| e.details.as_ref())
                    .expect("error details must exist");
                assert_eq!(
                    details.get("writeOutcomeUncertain").and_then(serde_json::Value::as_bool),
                    Some(true),
                    "NARROW-P0-02: non-exact valueless rollback must report writeOutcomeUncertain=true, never VerifiedNoOp"
                );
                assert_eq!(
                    details.get("writeSucceeded").and_then(serde_json::Value::as_bool),
                    Some(false)
                );
                assert_eq!(
                    details.get("needsRecovery").and_then(serde_json::Value::as_bool),
                    Some(true)
                );
                assert!(
                    handle.needs_recovery(),
                    "NARROW-P0-02: unprovable exact restore must mark handle.needs_recovery()"
                );
            }

            // 场景 2：写后崩溃同时存在外部并发修改 `.git/config` -> 拒绝覆盖外部修改，进入不确定恢复
            {
                let repo_dir = env.init_clean_repo("repo-ext-edit-rollback");
                env.git_ok(&repo_dir, &["config", "--local", "user.name", "Original Name"]);
                let cfg_path = repo_dir.join(".git").join("config");
                let mgr = make_double_mgr(
                    "ext-edit-rb",
                    Some((cfg_path.clone(), "\n[turret]\n\texternal = keep-me\n")),
                );
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo-ext-edit-rollback");
                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap");

                let resp = set_repo_identity(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-ext-edit-rb".to_string(),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Attempted Name".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                )
                .await
                .expect("external edit rollback crash returns structured response");

                assert!(!resp.all_succeeded);
                assert!(!resp.results[0].succeeded);
                assert_eq!(
                    env.git_ok(&repo_dir, &["config", "--local", "--get", "turret.external"])
                        .trim(),
                    "keep-me",
                    "NARROW-P0-02: external concurrent config edit must survive untouched"
                );
                // 因为检测到外部并发修改，回滚必须中止而不应把 user.name 改回覆盖并发状态
                assert_eq!(
                    env.git_ok(&repo_dir, &["config", "--local", "--get", "user.name"])
                        .trim(),
                    "Attempted Name",
                    "NARROW-P0-02: rollback must refuse to write once external drift is detected"
                );
                assert!(
                    handle.needs_recovery(),
                    "NARROW-P0-02: refused rollback on external edit must trigger needs_recovery"
                );
            }

            // 场景 3：原配置含非 UTF-8 原始字节值 -> 写后崩溃拒绝有损回滚，标记不确定并进入恢复
            {
                let repo_dir = env.init_clean_repo("repo-nonutf8-rollback");
                let cfg_path = repo_dir.join(".git").join("config");
                let mut cfg_bytes = fs::read(&cfg_path).expect("read cfg");
                cfg_bytes.extend_from_slice(b"\n[user]\n\tname = \xff\xfeNonUtf8\n");
                fs::write(&cfg_path, &cfg_bytes).expect("write non-utf8 local user.name");

                let mgr = make_double_mgr("nonutf8-rb", None);
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo-nonutf8-rollback");
                let snap = get_repo_identity(
                    &handle,
                    RepoIdentityRequest {
                        repo_id: handle.repo_id().to_string(),
                    },
                )
                .await
                .expect("read snap");

                let resp = set_repo_identity(
                    &handle,
                    RepoIdentityUpdateRequest {
                        repo_id: handle.repo_id().to_string(),
                        operation_id: "op-nonutf8-rb".to_string(),
                        expected_config_version: snap.config_version.clone(),
                        expected_common_git_dir_path: snap.common_git_dir_path.clone(),
                        user_name: StringFieldPatch::Set {
                            value: "Utf8 Replacement".to_string(),
                        },
                        user_email: StringFieldPatch::Keep,
                        gpg_sign: GpgSignFieldPatch::Keep,
                    },
                )
                .await
                .expect("non-utf8 rollback crash returns structured response");

                assert!(!resp.all_succeeded);
                assert!(!resp.results[0].succeeded);
                let details = resp.results[0]
                    .error
                    .as_ref()
                    .and_then(|e| e.details.as_ref())
                    .expect("error details must exist");
                assert_eq!(
                    details.get("writeOutcomeUncertain").and_then(serde_json::Value::as_bool),
                    Some(true),
                    "NARROW-P0-02: non-UTF-8 lossy rollback must be refused and marked uncertain"
                );
                assert!(
                    handle.needs_recovery(),
                    "NARROW-P0-02: refused non-UTF-8 rollback must trigger needs_recovery"
                );
            }
        });
}

/// RES-R1-P1-11 / RES-R2-P1-13：特殊非普通文件（POSIX 无写端 FIFO / Windows 命名管道链接与 `\\.\NUL` 设备）
/// 位于 `.git/config` 或 `.git/config.lock` 时，身份读取、身份写入与会话关闭均必须在全平台有界时间内立即非阻塞拒绝（零平台提前返回）。
#[test]
fn res_r2_p1_11_fifo_config_and_lock_never_block_identity_or_close() {
    let rt = build_multi_thread_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-res-r2-p1-11-fifo",
            "[user]\n\tname = Global Fifo\n",
        );
        platform::verify_nonblocking_special_device_rejection_for_test(&env.root_dir)
            .expect("platform special non-regular device rejection must pass on all OSes");
        let mgr = env.new_manager();
        let repo_dir = env.init_clean_repo("repo-fifo");
        let (handle, _) = mgr
            .open_repo_handle(&repo_dir, None)
            .await
            .expect("open repo");
        let snap0 = get_repo_identity(
            &handle,
            RepoIdentityRequest {
                repo_id: handle.repo_id().to_string(),
            },
        )
        .await
        .expect("read baseline snapshot");
        let cfg_path = handle.common_dir().join("config");
        let lock_path = handle.common_dir().join("config.lock");
        let cfg_backup = fs::read(&cfg_path).expect("backup config");

        // 1. 特殊非普通文件置于 .git/config.lock：set_repo_identity 必须 3 秒内非阻塞返回 IoError
        platform::create_special_nonregular_entry_for_test(&lock_path)
            .expect("create special nonregular config.lock");

        let lock_res = tokio::time::timeout(
            Duration::from_secs(3),
            set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-fifo-lock".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Never Block On Fifo Lock".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            ),
        )
        .await
        .expect("RES-R1-P1-11: special nonregular config.lock must NOT hang set_repo_identity");
        let lock_err = lock_res.expect_err("special nonregular config.lock must be rejected");
        assert_eq!(lock_err.code, AppErrorCode::IoError);
        let _ = platform::remove_special_nonregular_entry_for_test(&lock_path);

        // 2. 特殊非普通文件置于 .git/config：get_repo_identity、set_repo_identity 与 close_repo_session 均必须立即非阻塞返回
        fs::remove_file(&cfg_path).expect("remove regular config");
        platform::create_special_nonregular_entry_for_test(&cfg_path)
            .expect("create special nonregular config");

        let get_res = tokio::time::timeout(
            Duration::from_secs(3),
            get_repo_identity(
                &handle,
                RepoIdentityRequest {
                    repo_id: handle.repo_id().to_string(),
                },
            ),
        )
        .await
        .expect("RES-R1-P1-11: special nonregular config must NOT hang get_repo_identity");
        assert_eq!(
            get_res
                .expect_err("special nonregular config must fail get_repo_identity")
                .code,
            AppErrorCode::IoError
        );

        let cfg_res = tokio::time::timeout(
            Duration::from_secs(3),
            set_repo_identity(
                &handle,
                RepoIdentityUpdateRequest {
                    repo_id: handle.repo_id().to_string(),
                    operation_id: "op-fifo-cfg".to_string(),
                    expected_config_version: snap0.config_version.clone(),
                    expected_common_git_dir_path: snap0.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Never Block On Fifo Config".to_string(),
                    },
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            ),
        )
        .await
        .expect("RES-R1-P1-11: special nonregular config must NOT hang set_repo_identity");
        let cfg_err = cfg_res.expect_err("special nonregular config must be rejected");
        assert_eq!(cfg_err.code, AppErrorCode::IoError);

        let mgr_arc = Arc::new(mgr);
        let mgr_for_close = Arc::clone(&mgr_arc);
        let repo_id_for_close = handle.repo_id().to_string();
        let close_res = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || {
                mgr_for_close.close_repo_session(&repo_id_for_close)
            }),
        )
        .await
        .expect("RES-R1-P1-11: close_repo_session must NOT hang after special entry rejection");
        assert!(close_res.expect("join close_repo_session").is_some());

        let _ = platform::remove_special_nonregular_entry_for_test(&cfg_path);
        fs::write(&cfg_path, &cfg_backup).expect("restore config");
    });
}

/// RES-R1-P1-01 / RES-R2-P1-12：混合字段写入事实与 `VerifiedNoOp` 写后重扫失败精确汇总回归（零假 hook）：
/// 1) 经真实受控 Git 替身产生字段 1 `VerifiedMutated` + 字段 2 发布/回滚双失败自主推导 `StartedOutcomeUncertain` + 回读失败 ->
///    `anyConfigMutated == true`、`writeOutcomeUncertain == true`、`writeSucceeded == false`、`needsRecovery == true`；
/// 2) 仅清除不存在的配置键（`VerifiedNoOp`）+ 写后重扫失败 ->
///    `anyConfigMutated == false`、`writeOutcomeUncertain == false`、`writeSucceeded == false`、`needsRecovery == true`，
///    且调用 `RepoManager::get_snapshot` 真正触发 `recover_snapshot` 清除 `needs_recovery`。
#[test]
fn res_r2_p1_01_mixed_identity_facts_and_noop_rescan_recovery_loop() {
    let rt = build_test_rt();
    rt.block_on(async {
            let env = IsolatedIdentityTestHarness::new(
                "turret-res-r2-p1-01-mixed-facts",
                "[user]\n\tname = Global Mixed\n\temail = mixed@turret.local\n",
            );
            let mgr = env.new_manager();

            // 1. 字段 1 真实 VerifiedMutated + 字段 2 真实发布/回滚双失败推导 StartedOutcomeUncertain + 真实回读失败（零假 hook）
            let repo1 = env.init_clean_repo("repo-mixed-uncertain");
            let (seed_h1, _) = mgr
                .open_repo_handle(&repo1, None)
                .await
                .expect("open repo1 for seeding");
            let seed_snap1 = get_repo_identity(
                &seed_h1,
                RepoIdentityRequest {
                    repo_id: seed_h1.repo_id().to_string(),
                },
            )
            .await
            .expect("seed snap1");
            let seeded_email = set_repo_identity(
                &seed_h1,
                RepoIdentityUpdateRequest {
                    repo_id: seed_h1.repo_id().to_string(),
                    operation_id: "op-seed-mixed-email".to_string(),
                    expected_config_version: seed_snap1.config_version,
                    expected_common_git_dir_path: seed_snap1.common_git_dir_path,
                    user_name: StringFieldPatch::Keep,
                    user_email: StringFieldPatch::Set {
                        value: "initial-email@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect("seed initial local user.email");
            assert!(seeded_email.all_succeeded);
            drop(seed_h1);

            let mixed_bin_dir = env.root_dir.join("mixed-publish-rollback-fail-bin");
            fs::create_dir_all(&mixed_bin_dir).expect("create mixed double bin dir");
            let double_name = if platform::current_platform() == PlatformTarget::Windows {
                "git.exe"
            } else {
                "git"
            };
            let mixed_exe = mixed_bin_dir.join(double_name);
            fs::write(
                &mixed_exe,
                build_publish_and_rollback_fail_git_double_bytes(),
            )
            .expect("write mixed double exe");
            if platform::current_platform() != PlatformTarget::Windows {
                platform::set_executable_permissions(&mixed_exe).expect("chmod mixed double");
            }
            let real_git = env.env_state.resolve_git_program(None);
            let cfg1_bak = env.root_dir.join("repo1-cfg.bak");
            fs::write(mixed_bin_dir.join("real_git.cfg"), format!("{real_git}\n"))
                .expect("write real_git.cfg");
            fs::write(mixed_bin_dir.join("fail_target_key.cfg"), "user.email\n")
                .expect("write fail_target_key.cfg");
            fs::write(
                mixed_bin_dir.join("corrupt_backup_path.cfg"),
                format!("{}\n", cfg1_bak.display()),
            )
            .expect("write corrupt_backup_path.cfg");

            let mixed_env = EnvFixState::with_prepended_path_for_test(mixed_bin_dir);
            let mixed_mgr = RepoManager::new_with_data_dir(
                mixed_env,
                env.root_dir.join("app-data-mixed-facts"),
            );
            mixed_mgr.set_git_env_overrides(env.envs.clone());
            let (h1, _) = mixed_mgr
                .open_repo_handle(&repo1, None)
                .await
                .expect("open repo1 with mixed double");
            let snap1 = get_repo_identity(
                &h1,
                RepoIdentityRequest {
                    repo_id: h1.repo_id().to_string(),
                },
            )
            .await
            .expect("snap1");
            let cfg1 = h1.common_dir().join("config");

            let mixed_err = set_repo_identity(
                &h1,
                RepoIdentityUpdateRequest {
                    repo_id: h1.repo_id().to_string(),
                    operation_id: "op-mixed-facts".to_string(),
                    expected_config_version: snap1.config_version.clone(),
                    expected_common_git_dir_path: snap1.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Set {
                        value: "Field One Confirmed".to_string(),
                    },
                    user_email: StringFieldPatch::Set {
                        value: "field2-uncertain@turret.local".to_string(),
                    },
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
            )
            .await
            .expect_err("mixed mutated + uncertain + readback failure must return Err");

            let _ = fs::remove_dir(&cfg1);
            fs::write(&cfg1, fs::read(&cfg1_bak).expect("read cfg1 bak")).expect("restore cfg1");
            let d1 = mixed_err.details.as_ref().expect("mixed error details");
            assert_eq!(
                d1.get("anyConfigMutated").and_then(serde_json::Value::as_bool),
                Some(true),
                "mixed facts must keep anyConfigMutated=true: {d1}"
            );
            assert_eq!(
                d1.get("writeOutcomeUncertain").and_then(serde_json::Value::as_bool),
                Some(true),
                "RES-R1-P1-01: mixed mutated + uncertain must NEVER report writeOutcomeUncertain=false: {d1}"
            );
            assert_eq!(
                d1.get("writeSucceeded").and_then(serde_json::Value::as_bool),
                Some(false),
                "RES-R1-P1-01: uncertain field must force writeSucceeded=false: {d1}"
            );
            assert_eq!(
                d1.get("needsRecovery").and_then(serde_json::Value::as_bool),
                Some(true),
                "RES-R2-P0-01: mixed uncertain failure must mark needsRecovery=true: {d1}"
            );
            assert!(
                h1.needs_recovery(),
                "RES-R2-P0-01: mixed uncertain failure must set RepoHandle needs_recovery=true"
            );

            // 2. 仅 Clear 不存在的本地键（VerifiedNoOp）+ 写后重扫失败 -> anyConfigMutated=false、writeSucceeded=false、needsRecovery=true；
            //    恢复 HEAD 后调用 RepoManager::get_snapshot 必须真正执行 recover_snapshot 解除 needs_recovery
            let repo2 = env.init_clean_repo("repo-noop-rescan");
            let (h2, _) = mgr.open_repo_handle(&repo2, None).await.expect("open repo2");
            let snap2 = get_repo_identity(
                &h2,
                RepoIdentityRequest {
                    repo_id: h2.repo_id().to_string(),
                },
            )
            .await
            .expect("snap2");
            assert!(snap2.user_name.local_value.is_none());
            let head2 = h2.git_dir().join("HEAD");
            let head2_bak = fs::read(&head2).expect("backup head2");
            let head2_hook = head2.clone();
            let noop_err = set_repo_identity_internal(
                &h2,
                RepoIdentityUpdateRequest {
                    repo_id: h2.repo_id().to_string(),
                    operation_id: "op-noop-rescan".to_string(),
                    expected_config_version: snap2.config_version.clone(),
                    expected_common_git_dir_path: snap2.common_git_dir_path.clone(),
                    user_name: StringFieldPatch::Clear,
                    user_email: StringFieldPatch::Keep,
                    gpg_sign: GpgSignFieldPatch::Keep,
                },
                Some(Box::new(move |field| {
                    if field == RepoIdentityField::GpgSign {
                        fs::remove_file(&head2_hook).expect("remove head2");
                        fs::create_dir(&head2_hook).expect("dirify head2 to fail post rescan");
                    }
                })),
            )
            .await
            .expect_err("VerifiedNoOp followed by rescan failure must return Err");

            let _ = fs::remove_dir(&head2);
            fs::write(&head2, &head2_bak).expect("restore head2");
            let d2 = noop_err.details.as_ref().expect("noop rescan details");
            assert_eq!(
                d2.get("anyConfigMutated").and_then(serde_json::Value::as_bool),
                Some(false),
                "RES-R1-P1-01: VerifiedNoOp must NOT infer mutation from r.succeeded: {d2}"
            );
            assert_eq!(
                d2.get("writeSucceeded").and_then(serde_json::Value::as_bool),
                Some(false),
                "RES-R1-P1-01: VerifiedNoOp must report writeSucceeded=false: {d2}"
            );
            assert_eq!(
                d2.get("needsRecovery").and_then(serde_json::Value::as_bool),
                Some(true)
            );
            assert!(h2.needs_recovery());

            // 调用生产入口 RepoManager::get_snapshot 必须自动路由至 recover_snapshot 并清除 needs_recovery
            let recovered_snap = mgr
                .get_snapshot(h2.repo_id(), None)
                .await
                .expect("RepoManager::get_snapshot must recover needs_recovery repo");
            assert!(!h2.needs_recovery());
            assert_eq!(recovered_snap.repo_id, h2.repo_id());
        });
}

/// RES-R1-P0-02 + P1-08 + P1-09：忽略文件保护边界（Rebase 增删重放、末尾换行、大小写别名、Fetch 后重采样）
/// 以及 Pull 纯来源 refspec 校验、无上游拒绝、`not-for-merge` 过滤与 `pull.ff=false` 原生策略一致性回归。
#[test]
fn res_r2_p0_02_p1_08_p1_09_ignored_edge_cases_pull_refspec_and_strategy_parity() {
    let rt = build_test_rt();
    rt.block_on(async {
        let env = IsolatedIdentityTestHarness::new(
            "turret-res-r2-p0-02-pull",
            "[user]\n\tname = Pull Guard\n\temail = pullguard@turret.local\n",
        );
        let mgr = env.new_manager();

        // 1. Rebase 待重放历史中先新增 .env 后删除 .env（当前 HEAD 无 .env），本地存在被忽略 .env -> 必须拦截且 Index 原始字节不变
        {
            let repo_dir = env.init_clean_repo("repo-rebase-add-del");
            fs::write(repo_dir.join(".gitignore"), b".env\n").expect("write gitignore");
            env.git_ok(&repo_dir, &["add", ".gitignore"]);
            env.git_ok(&repo_dir, &["commit", "-m", "chore: ignore .env"]);

            env.git_ok(&repo_dir, &["checkout", "-b", "onto-branch"]);
            fs::write(repo_dir.join("onto.txt"), b"onto\n").expect("write onto");
            env.git_ok(&repo_dir, &["add", "onto.txt"]);
            env.git_ok(&repo_dir, &["commit", "-m", "feat: onto commit"]);

            env.git_ok(&repo_dir, &["checkout", "main"]);
            fs::write(repo_dir.join(".env"), b"TEMP_TRACKED\n").expect("write tracked .env");
            env.git_ok(&repo_dir, &["add", "-f", ".env"]);
            env.git_ok(&repo_dir, &["commit", "-m", "feat: temporarily add .env"]);
            env.git_ok(&repo_dir, &["rm", ".env"]);
            env.git_ok(&repo_dir, &["commit", "-m", "chore: remove .env"]);

            let local_secret = b"LOCAL_IGNORED_SECRET_ADD_DEL\n";
            fs::write(repo_dir.join(".env"), local_secret).expect("write local ignored .env");
            let idx_before =
                fs::read(repo_dir.join(".git").join("index")).expect("read index before");

            let (handle, snap) = mgr.open_repo_handle(&repo_dir, None).await.expect("open");
            let err = rebase_branch(
                &handle,
                RebaseBranchRequest {
                    repo_id: handle.repo_id().to_string(),
                    onto_ref: "refs/heads/onto-branch".to_string(),
                    operation_id: "op-rebase-add-del".to_string(),
                    expected_state_version: snap.state_version,
                },
                None,
            )
            .await
            .expect_err("rebase replaying add-then-delete .env must be blocked");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                fs::read(repo_dir.join(".env")).expect("read .env"),
                local_secret
            );
            assert_eq!(
                fs::read(repo_dir.join(".git").join("index")).expect("read index after"),
                idx_before
            );
        }

        // 2. 全平台特殊原始字节文件名保护（绝不跳过 Windows，RES-R2-P1-13）：
        //    先在所有平台断言原始字节 `b"secret_nl\n"` 精确保留换行且不与 `b"secret_nl"` 混淆，
        //    再在当前平台合法的特殊文件名上运行真实磁盘 `merge_branch` 拦截与 `.git/index` 字节不变回归
        {
            let mut raw_byte_set = IgnoredWorktreePaths {
                case_sensitive: true,
                ..Default::default()
            };
            raw_byte_set.files.insert(b"secret_nl\n".to_vec());
            assert!(raw_byte_set.conflicts_with_target_file(&env.root_dir, b"secret_nl\n"));
            assert!(!raw_byte_set.conflicts_with_target_file(&env.root_dir, b"secret_nl"));

            let repo_dir = env.init_clean_repo("repo-trailing-nl");
            let (ignore_pat, special_name) =
                if platform::current_platform() == PlatformTarget::Windows {
                    ("secret_sp*\n", "secret_sp_trailing_01")
                } else {
                    ("secret_nl*\n", "secret_nl\n")
                };
            fs::write(repo_dir.join(".gitignore"), ignore_pat.as_bytes()).expect("write gitignore");
            env.git_ok(&repo_dir, &["add", ".gitignore"]);
            env.git_ok(&repo_dir, &["commit", "-m", "chore: ignore special name"]);

            env.git_ok(&repo_dir, &["checkout", "-b", "other-nl"]);
            fs::write(repo_dir.join(special_name), b"REMOTE_NL\n").expect("write special file");
            env.git_ok(&repo_dir, &["add", "-f", special_name]);
            env.git_ok(&repo_dir, &["commit", "-m", "feat: add special filename"]);
            env.git_ok(&repo_dir, &["checkout", "main"]);
            fs::write(repo_dir.join("main_div.txt"), b"div\n").expect("write div");
            env.git_ok(&repo_dir, &["add", "main_div.txt"]);
            env.git_ok(&repo_dir, &["commit", "-m", "feat: diverge main"]);

            let local_nl_secret = b"LOCAL_TRAILING_NL_SECRET\n";
            fs::write(repo_dir.join(special_name), local_nl_secret)
                .expect("write local special file");
            let idx_before =
                fs::read(repo_dir.join(".git").join("index")).expect("read idx before");

            let (handle, snap) = mgr.open_repo_handle(&repo_dir, None).await.expect("open");
            let err = merge_branch(
                &handle,
                MergeBranchRequest {
                    repo_id: handle.repo_id().to_string(),
                    source_ref: "refs/heads/other-nl".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-merge-trailing-nl".to_string(),
                    expected_state_version: snap.state_version,
                },
                None,
            )
            .await
            .expect_err("special-byte ignored file must be protected");
            assert_eq!(err.code, AppErrorCode::RepoConflict);
            assert_eq!(
                fs::read(repo_dir.join(special_name)).expect("read local special file"),
                local_nl_secret
            );
            assert_eq!(
                fs::read(repo_dir.join(".git").join("index")).expect("read idx after"),
                idx_before
            );
        }

        // 3. 文件系统别名保护（全卷零跳过，RES-R2-P1-13）：
        //    大小写不敏感卷验证 `.env` vs `.ENV` 别名拦截；大小写敏感卷验证同 `FileIdentity` 硬链接别名拦截
        {
            let repo_dir = env.init_clean_repo("repo-case-alias");
            if !platform::is_dir_case_sensitive(&repo_dir) {
                fs::write(repo_dir.join(".gitignore"), b".env\n").expect("write gitignore");
                env.git_ok(&repo_dir, &["add", ".gitignore"]);
                env.git_ok(&repo_dir, &["commit", "-m", "chore: ignore .env"]);
                env.git_ok(&repo_dir, &["checkout", "-b", "upper-env"]);
                fs::write(repo_dir.join(".ENV"), b"REMOTE_UPPER_ENV\n").expect("write .ENV");
                env.git_ok(&repo_dir, &["add", "-f", ".ENV"]);
                env.git_ok(&repo_dir, &["commit", "-m", "feat: add .ENV"]);
                env.git_ok(&repo_dir, &["checkout", "main"]);
                fs::write(repo_dir.join("div.txt"), b"div\n").expect("write div");
                env.git_ok(&repo_dir, &["add", "div.txt"]);
                env.git_ok(&repo_dir, &["commit", "-m", "feat: diverge"]);

                let local_lower = b"LOCAL_LOWER_DOTENV_MUST_SURVIVE\n";
                fs::write(repo_dir.join(".env"), local_lower).expect("write .env");
                let idx_before = fs::read(repo_dir.join(".git").join("index")).expect("read idx");
                let (handle, snap) = mgr.open_repo_handle(&repo_dir, None).await.expect("open");
                let err = merge_branch(
                    &handle,
                    MergeBranchRequest {
                        repo_id: handle.repo_id().to_string(),
                        source_ref: "refs/heads/upper-env".to_string(),
                        no_fast_forward: false,
                        operation_id: "op-merge-case-alias".to_string(),
                        expected_state_version: snap.state_version,
                    },
                    None,
                )
                .await
                .expect_err("case-insensitive alias .env vs .ENV must be blocked");
                assert_eq!(err.code, AppErrorCode::RepoConflict);
                assert_eq!(
                    fs::read(repo_dir.join(".env")).expect("read .env"),
                    local_lower
                );
                assert_eq!(
                    fs::read(repo_dir.join(".git").join("index")).expect("re-read idx"),
                    idx_before
                );
            } else {
                // 仅忽略 `.env`，不忽略 `alias.env`：确保通过硬链接同文件身份别名检测拦截而非直接匹配忽略路径
                fs::write(repo_dir.join(".gitignore"), b".env\n").expect("write gitignore");
                env.git_ok(&repo_dir, &["add", ".gitignore"]);
                env.git_ok(&repo_dir, &["commit", "-m", "chore: ignore .env only"]);
                env.git_ok(&repo_dir, &["checkout", "-b", "alias-branch"]);
                fs::write(repo_dir.join("alias.env"), b"REMOTE_ALIAS_ENV\n")
                    .expect("write alias.env");
                env.git_ok(&repo_dir, &["add", "-f", "alias.env"]);
                env.git_ok(&repo_dir, &["commit", "-m", "feat: add alias.env"]);
                env.git_ok(&repo_dir, &["checkout", "main"]);
                fs::write(repo_dir.join("div.txt"), b"div\n").expect("write div");
                env.git_ok(&repo_dir, &["add", "div.txt"]);
                env.git_ok(&repo_dir, &["commit", "-m", "feat: diverge"]);

                let local_secret = b"LOCAL_HARDLINK_ALIAS_MUST_SURVIVE\n";
                fs::write(repo_dir.join(".env"), local_secret).expect("write .env");
                fs::hard_link(repo_dir.join(".env"), repo_dir.join("alias.env"))
                    .expect("hardlink .env to alias.env");
                let idx_before = fs::read(repo_dir.join(".git").join("index")).expect("read idx");
                let (handle, snap) = mgr.open_repo_handle(&repo_dir, None).await.expect("open");
                let err = merge_branch(
                    &handle,
                    MergeBranchRequest {
                        repo_id: handle.repo_id().to_string(),
                        source_ref: "refs/heads/alias-branch".to_string(),
                        no_fast_forward: false,
                        operation_id: "op-merge-hardlink-alias".to_string(),
                        expected_state_version: snap.state_version,
                    },
                    None,
                )
                .await
                .expect_err("same-identity alias on case-sensitive FS must be blocked");
                assert_eq!(err.code, AppErrorCode::RepoConflict);
                assert_eq!(
                    err.details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("local_changes_would_be_overwritten")
                );
                let conflict_paths: Vec<&str> = err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("conflictingPaths"))
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                assert!(
                    conflict_paths.contains(&"alias.env"),
                    "conflictingPaths must contain hardlink alias.env: {conflict_paths:?}"
                );
                assert_eq!(
                    fs::read(repo_dir.join(".env")).expect("read .env"),
                    local_secret
                );
                assert_eq!(
                    fs::read(repo_dir.join(".git").join("index")).expect("re-read idx"),
                    idx_before
                );
            }
        }

        // 4. Pull Fetch 后重采样（长时间 Fetch 期间新增被忽略 .env）+ 纯来源 refspec 校验 + 无上游拒绝 + pull.ff=false 同结果回归
        {
            let remote = TempBareRemote::new("turret-res-r2-pull-remote");
            let work = ExclusiveTempDir::new_or_panic("turret-res-r2-pull-work");
            let pusher = work.path().join("pusher");
            let local_post = work.path().join("local-post-fetch");
            let local_bad_cfg = work.path().join("local-bad-cfg");
            let local_ff_with_ign = work.path().join("local-ff-with-ign");
            let local_ff_no_ign = work.path().join("local-ff-no-ign");

            for dst in [
                &pusher,
                &local_post,
                &local_bad_cfg,
                &local_ff_with_ign,
                &local_ff_no_ign,
            ] {
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    work.path(),
                    &["clone", &remote.file_url(), &dst.to_string_lossy()],
                );
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    dst,
                    &["config", "--local", "user.name", "Pull Test"],
                );
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    dst,
                    &["config", "--local", "user.email", "pull@turret.local"],
                );
            }

            // 远端推送含 .env 的提交
            fs::write(pusher.join(".env"), b"REMOTE_ENV_PAYLOAD\n").expect("write remote .env");
            run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["add", ".env"]);
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &pusher,
                &["commit", "-m", "feat: remote adds .env"],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &pusher,
                &["push", "origin", "main"],
            );

            // 4a. Pull Fetch 前工作区无 .env，Fetch 完成瞬间通过钩子写入被忽略 .env -> Fetch 后重采样必须拦截且保留 .env 与 Index 字节
            fs::write(local_post.join(".gitignore"), b".env\n").expect("write gitignore");
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_post,
                &["add", ".gitignore"],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_post,
                &["commit", "-m", "chore: ignore .env locally"],
            );
            let idx_before = fs::read(local_post.join(".git").join("index")).expect("idx before");
            let post_mgr = remote.new_isolated_manager(work.path().join("data-post"));
            let (post_h, post_snap) = post_mgr
                .open_repo_handle(&local_post, None)
                .await
                .expect("open local_post");
            let post_env_path = local_post.join(".env");
            let post_env_bytes = b"CREATED_DURING_FETCH_MUST_SURVIVE\n";
            let post_env_hook = post_env_path.clone();
            let post_err = pull_remote_with_env_and_hook(
                &post_h,
                PullRequest {
                    repo_id: post_h.repo_id().to_string(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-pull-post-fetch-resample".to_string(),
                    expected_state_version: post_snap.state_version,
                },
                |_| {},
                &remote.iso_envs,
                None,
                Some(Box::new(move || {
                    fs::write(&post_env_hook, post_env_bytes)
                        .expect("inject ignored .env after fetch");
                })),
            )
            .await
            .expect_err("ignored file created during fetch must be caught by post-fetch resample");
            assert_eq!(post_err.code, AppErrorCode::RepoConflict);
            assert_eq!(fs::read(&post_env_path).expect("read .env"), post_env_bytes);
            assert_eq!(
                fs::read(local_post.join(".git").join("index")).expect("idx after"),
                idx_before
            );

            // 4b. RES-R1-P1-08：branch.main.merge 含恶意目标映射 +refs/heads/main:refs/heads/victim -> 拒绝且本地 refs 零变化
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_bad_cfg,
                &["branch", "victim", "HEAD"],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_bad_cfg,
                &[
                    "config",
                    "--local",
                    "branch.main.merge",
                    "+refs/heads/main:refs/heads/victim",
                ],
            );
            let refs_before = run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_bad_cfg,
                &["show-ref", "--heads"],
            );
            let bad_mgr = remote.new_isolated_manager(work.path().join("data-bad"));
            let (bad_h, bad_snap) = bad_mgr
                .open_repo_handle(&local_bad_cfg, None)
                .await
                .expect("open local_bad_cfg");
            let bad_err = pull_remote_with_env(
                &bad_h,
                PullRequest {
                    repo_id: bad_h.repo_id().to_string(),
                    remote_name: None,
                    branch_name: None,
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-pull-bad-merge-refspec".to_string(),
                    expected_state_version: bad_snap.state_version,
                },
                |_| {},
                &remote.iso_envs,
                None,
            )
            .await
            .expect_err("branch.main.merge with src:dst must be rejected");
            assert_eq!(bad_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &local_bad_cfg,
                    &["show-ref", "--heads"],
                ),
                refs_before
            );

            // 无上游分支（取消 branch.main.merge）执行无参数 Pull -> 拒绝且 refs 不变
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_bad_cfg,
                &["config", "--local", "--unset-all", "branch.main.merge"],
            );
            let missing_up_err = pull_remote_with_env(
                &bad_h,
                PullRequest {
                    repo_id: bad_h.repo_id().to_string(),
                    remote_name: None,
                    branch_name: None,
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-pull-missing-upstream".to_string(),
                    expected_state_version: bad_h.latest_snapshot().state_version,
                },
                |_| {},
                &remote.iso_envs,
                None,
            )
            .await
            .expect_err("pull without upstream config must be rejected");
            assert_eq!(missing_up_err.code, AppErrorCode::InvalidInput);

            // FETCH_HEAD 仅含 not-for-merge -> 解析必须拒绝
            let fake_fh_dir = work.path().join("fake-fetch-head");
            fs::create_dir_all(&fake_fh_dir).expect("create fake fh dir");
            fs::write(
                fake_fh_dir.join("FETCH_HEAD"),
                format!(
                    "{}\tnot-for-merge\tbranch 'main' of origin\n",
                    remote.main_head_oid
                ),
            )
            .expect("write not-for-merge FETCH_HEAD");
            let fh_err = parse_single_for_merge_fetch_head_oid(&fake_fh_dir)
                .expect_err("not-for-merge only FETCH_HEAD must be rejected");
            assert_eq!(fh_err.code, AppErrorCode::InvalidInput);

            // 4c. RES-R1-P1-09：配置 pull.ff=false，有无无关忽略文件时 Pull(Merge) 均生成相同的 2-parent 非快进合并提交
            fs::write(local_ff_with_ign.join(".gitignore"), b"unrelated.tmp\n")
                .expect("write unrelated gitignore");
            fs::write(local_ff_with_ign.join("unrelated.tmp"), b"keep me\n")
                .expect("write unrelated ignored file");
            for dst in [&local_ff_with_ign, &local_ff_no_ign] {
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    dst,
                    &["config", "--local", "pull.ff", "false"],
                );
            }
            let ff_mgr = remote.new_isolated_manager(work.path().join("data-ff"));
            let (h_with, s_with) = ff_mgr
                .open_repo_handle(&local_ff_with_ign, None)
                .await
                .expect("open ff with ign");
            let (h_without, s_without) = ff_mgr
                .open_repo_handle(&local_ff_no_ign, None)
                .await
                .expect("open ff without ign");
            let _ = pull_remote_with_env(
                &h_with,
                PullRequest {
                    repo_id: h_with.repo_id().to_string(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-ff-with-ign".to_string(),
                    expected_state_version: s_with.state_version,
                },
                |_| {},
                &remote.iso_envs,
                None,
            )
            .await
            .expect("pull.ff=false with unrelated ignored file must succeed");
            let _ = pull_remote_with_env(
                &h_without,
                PullRequest {
                    repo_id: h_without.repo_id().to_string(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-ff-without-ign".to_string(),
                    expected_state_version: s_without.state_version,
                },
                |_| {},
                &remote.iso_envs,
                None,
            )
            .await
            .expect("pull.ff=false without ignored file must succeed");

            let parents_with: Vec<String> = run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_ff_with_ign,
                &["rev-list", "--parents", "-n", "1", "HEAD"],
            )
            .split_whitespace()
            .skip(1)
            .map(ToString::to_string)
            .collect();
            let parents_without: Vec<String> = run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &local_ff_no_ign,
                &["rev-list", "--parents", "-n", "1", "HEAD"],
            )
            .split_whitespace()
            .skip(1)
            .map(ToString::to_string)
            .collect();
            assert_eq!(
                parents_with.len(),
                2,
                "pull.ff=false with ignored file must create 2-parent merge commit"
            );
            assert_eq!(
                parents_without.len(),
                2,
                "pull.ff=false without ignored file must create 2-parent merge commit"
            );
            assert_eq!(
                parents_with, parents_without,
                "presence of unrelated ignored file must produce identical commit graph"
            );
        }
    });
}

/// RES-R1-P1-10：普通分支删除上游优先判定 + linked worktree Detached HEAD 阶段 Rebase/Bisect 占用保护回归
#[test]
fn res_r2_p1_10_branch_delete_upstream_first_and_linked_worktree_rebase_bisect_occupation() {
    let rt = build_test_rt();
    rt.block_on(async {
            let remote = TempBareRemote::new("turret-res-r2-p1-10-remote");
            let work = ExclusiveTempDir::new_or_panic("turret-res-r2-p1-10-work");
            let repo_dir = work.path().join("main-repo");
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                work.path(),
                &["clone", &remote.file_url(), &repo_dir.to_string_lossy()],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["config", "--local", "user.name", "Del Guard"],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["config", "--local", "user.email", "del@turret.local"],
            );

            // 1. 分支 feat/up 已合入 HEAD（main），但尚未推送到其有效上游 origin/feat/up -> force=false 必须拒绝
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["checkout", "-b", "feat/up"],
            );
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["push", "-u", "origin", "feat/up"],
            );
            fs::write(repo_dir.join("up_local.txt"), b"unpushed commit\n").expect("write up_local");
            run_unit_isolated_git(&remote.env_state, work.path(), &repo_dir, &["add", "up_local.txt"]);
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["commit", "-m", "feat: commit merged to main but unpushed to upstream"],
            );
            let feat_up_oid = run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["rev-parse", "refs/heads/feat/up"],
            )
            .trim()
            .to_string();
            run_unit_isolated_git(&remote.env_state, work.path(), &repo_dir, &["checkout", "main"]);
            run_unit_isolated_git(&remote.env_state, work.path(), &repo_dir, &["merge", "feat/up"]);

            let mgr = remote.new_isolated_manager(work.path().join("app-data"));
            let (handle, snap) = mgr.open_repo_handle(&repo_dir, None).await.expect("open repo");
            let unmerged_up_err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/up".to_string(),
                    force: false,
                    operation_id: "op-del-unmerged-upstream".to_string(),
                    expected_state_version: snap.state_version,
                    expected_oid: Some(feat_up_oid.clone()),
                },
                None,
            )
            .await
            .expect_err("branch merged into HEAD but unmerged into valid upstream must be rejected on force=false");
            assert_eq!(unmerged_up_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &repo_dir,
                    &["rev-parse", "refs/heads/feat/up"],
                )
                .trim(),
                feat_up_oid
            );

            // 2. linked worktree 处于 Rebase 冲突暂停（Detached HEAD，rebase-merge/head-name = refs/heads/feat/wt-rebase）-> 即使 force=true 也必须拒绝删除
            let wt_rebase_dir = work.path().join("wt-rebase");
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["worktree", "add", "-b", "feat/wt-rebase", &wt_rebase_dir.to_string_lossy()],
            );
            fs::write(wt_rebase_dir.join("README.md"), b"WT_REBASE_CONFLICT\n").expect("write wt");
            run_unit_isolated_git(&remote.env_state, work.path(), &wt_rebase_dir, &["add", "README.md"]);
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &wt_rebase_dir,
                &["commit", "-m", "feat: wt conflict"],
            );
            let wt_rebase_oid = run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["rev-parse", "refs/heads/feat/wt-rebase"],
            )
            .trim()
            .to_string();
            // 在 main 制造冲突提交，再在 linked worktree 执行 rebase main 使其停在 Detached HEAD 冲突态
            fs::write(repo_dir.join("README.md"), b"MAIN_CONFLICT\n").expect("write main");
            run_unit_isolated_git(&remote.env_state, work.path(), &repo_dir, &["add", "README.md"]);
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["commit", "-m", "feat: main conflict"],
            );
            let rb_out = build_isolated_test_git_cmd(
                &remote.env_state,
                &wt_rebase_dir,
                &["rebase", "main"],
                &remote.iso_envs,
            )
            .output()
            .expect("trigger rebase conflict in linked worktree");
            assert!(!rb_out.status.success(), "linked worktree rebase should pause on conflict");

            let fresh_snap = handle.refresh_snapshot(None).await.expect("refresh snap");
            let wt_rb_err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/wt-rebase".to_string(),
                    force: true,
                    operation_id: "op-del-wt-rebase".to_string(),
                    expected_state_version: fresh_snap.state_version,
                    expected_oid: Some(wt_rebase_oid.clone()),
                },
                None,
            )
            .await
            .expect_err("branch occupied by detached rebase in linked worktree must be rejected");
            assert_eq!(wt_rb_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &repo_dir,
                    &["rev-parse", "refs/heads/feat/wt-rebase"],
                )
                .trim(),
                wt_rebase_oid
            );

            // 3. linked worktree 处于 Bisect（Detached HEAD，BISECT_START = feat/wt-bisect）-> 必须拒绝删除
            let wt_bisect_dir = work.path().join("wt-bisect");
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["worktree", "add", "-b", "feat/wt-bisect", &wt_bisect_dir.to_string_lossy()],
            );
            let wt_bisect_oid = run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &repo_dir,
                &["rev-parse", "refs/heads/feat/wt-bisect"],
            )
            .trim()
            .to_string();
            run_unit_isolated_git(
                &remote.env_state,
                work.path(),
                &wt_bisect_dir,
                &["bisect", "start", "HEAD", "HEAD~2"],
            );
            let fresh_snap2 = handle.refresh_snapshot(None).await.expect("refresh snap2");
            let wt_bs_err = branch_delete(
                &handle,
                BranchDeleteRequest {
                    repo_id: handle.repo_id().to_string(),
                    name: "feat/wt-bisect".to_string(),
                    force: true,
                    operation_id: "op-del-wt-bisect".to_string(),
                    expected_state_version: fresh_snap2.state_version,
                    expected_oid: Some(wt_bisect_oid.clone()),
                },
                None,
            )
            .await
            .expect_err("branch occupied by bisect in linked worktree must be rejected");
            assert_eq!(wt_bs_err.code, AppErrorCode::InvalidInput);
            assert_eq!(
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &repo_dir,
                    &["rev-parse", "refs/heads/feat/wt-bisect"],
                )
                .trim(),
                wt_bisect_oid
            );
        });
}

/// RES-R1-P0-03 + P1-14：
/// 1) `GitNotStarted` 时外部预建空 `repo/` 目录必须返回 `RetainedUncertain` 并保留该空目录；
/// 2) `GitStartedNoManifest` 时伪造 `DIRC` 开头的 `.git/index.lock` 与仅满足 `len >= 1024` 的伪造 `.idx` 必须返回 `RetainedUncertain`；
/// 3) 模板探测进程挂起时受监管超时机制及时终止子进程树并返回 `RetainedUncertain`，绝不永久卡死。
#[test]
fn res_r2_p0_03_p1_14_clone_cleanup_empty_repo_forged_artifacts_and_bounded_template_probe() {
    let rt = build_test_rt();
    rt.block_on(async {
        let remote = TempBareRemote::new("turret-res-r2-p0-03-remote");
        let dest_root = ExclusiveTempDir::new_or_panic("turret-res-r2-p0-03-dest");

        // 1. GitNotStarted + 外部创建的空 repo/ 目录 -> RetainedUncertain 且保留空 repo/
        let empty_target = dest_root.path().join("empty-repo-not-started");
        let resolved_empty =
            resolve_and_validate_repo_target_path(&empty_target.to_string_lossy(), false)
                .expect("resolve empty target");
        let empty_ctx =
            create_owned_clone_staging_dir_sync(&resolved_empty, "op-p0-03-empty-repo", None)
                .ok()
                .expect("create staging ctx");
        fs::create_dir(&empty_ctx.clone_work_dir).expect("create external empty repo/ dir");
        let (st_empty, ret_empty) = cleanup_clone_staging_dir_async(
            &empty_ctx,
            &remote.env_state,
            &remote.iso_envs,
            CloneCleanupBaseline::GitNotStarted,
        )
        .await;
        assert_eq!(st_empty, CloneCleanupStatus::RetainedUncertain);
        assert!(ret_empty.is_some());
        assert!(
            empty_ctx.clone_work_dir.is_dir(),
            "RES-R1-P0-03: external empty repo/ dir under GitNotStarted must survive"
        );

        // 2. GitStartedNoManifest：伪造 DIRC index.lock 与伪造 2048 字节 .idx -> 均必须返回 RetainedUncertain
        for case in ["forged_index_lock", "forged_idx_len"] {
            let target = dest_root.path().join(case);
            let resolved = resolve_and_validate_repo_target_path(&target.to_string_lossy(), false)
                .expect("resolve case target");
            let ctx = create_owned_clone_staging_dir_sync(&resolved, case, None)
                .ok()
                .expect("create ctx")
                .with_expected_remote_url(remote.file_url());
            let clone_out = build_isolated_test_git_cmd(
                &remote.env_state,
                &ctx.staging_dir,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "clone",
                    "--branch",
                    "main",
                    "--",
                    &remote.file_url(),
                    &ctx.clone_work_dir.to_string_lossy(),
                ],
                &remote.iso_envs,
            )
            .output()
            .expect("run real clone");
            assert!(clone_out.status.success());

            let planted_path = if case == "forged_index_lock" {
                let p = ctx.clone_work_dir.join(".git").join("index.lock");
                fs::write(&p, b"DIRC_FOREIGN_USER_SECRET_PAYLOAD_12345\n")
                    .expect("plant forged DIRC index.lock");
                p
            } else {
                let pack_dir = ctx.clone_work_dir.join(".git").join("objects").join("pack");
                fs::create_dir_all(&pack_dir).expect("ensure pack dir");
                let p = pack_dir.join("pack-0123456789abcdef0123456789abcdef01234567.idx");
                fs::write(&p, vec![0x42u8; 2048]).expect("plant forged 2048-byte .idx");
                p
            };

            let (st, ret) = cleanup_clone_staging_dir_async(
                &ctx,
                &remote.env_state,
                &remote.iso_envs,
                CloneCleanupBaseline::GitStartedNoManifest,
            )
            .await;
            assert_eq!(
                st,
                CloneCleanupStatus::RetainedUncertain,
                "RES-R1-P0-03: {case} must never pass by magic prefix or length"
            );
            assert!(ret.is_some());
            assert!(planted_path.is_file(), "{case}: planted file must survive");
        }

        // 3. RES-R1-P1-14 / RES-R2-P1-13：挂起模板探测受监管超时并在短时间内返回 RetainedUncertain（全平台零跳过）
        {
            let target = dest_root.path().join("hanging-tpl-probe");
            let resolved = resolve_and_validate_repo_target_path(&target.to_string_lossy(), false)
                .expect("resolve hanging tpl target");
            let ctx = create_owned_clone_staging_dir_sync(&resolved, "op-hang-tpl", None)
                .ok()
                .expect("create ctx")
                .with_expected_remote_url(remote.file_url());
            let clone_out = build_isolated_test_git_cmd(
                &remote.env_state,
                &ctx.staging_dir,
                &[
                    "-c",
                    "core.autocrlf=false",
                    "clone",
                    "--branch",
                    "main",
                    "--",
                    &remote.file_url(),
                    &ctx.clone_work_dir.to_string_lossy(),
                ],
                &remote.iso_envs,
            )
            .output()
            .expect("run real clone");
            assert!(clone_out.status.success());

            let hang_bin = dest_root.path().join("hang-git-bin");
            fs::create_dir_all(&hang_bin).expect("create hang bin");
            let hang_name = if platform::current_platform() == PlatformTarget::Windows {
                "git.exe"
            } else {
                "git"
            };
            let hang_git = hang_bin.join(hang_name);
            fs::write(&hang_git, build_hanging_git_double_bytes())
                .expect("write native hanging git binary");
            if platform::current_platform() != PlatformTarget::Windows {
                platform::set_executable_permissions(&hang_git).expect("chmod hanging git");
            }
            let hang_env = EnvFixState::with_prepended_path_for_test(hang_bin);

            let started = std::time::Instant::now();
            let (st_hang, ret_hang) = cleanup_clone_staging_dir_with_hooks_async(
                &ctx,
                &remote.env_state,
                &remote.iso_envs,
                CloneCleanupBaseline::GitStartedNoManifest,
                Some(&hang_env),
                Duration::from_millis(300),
                None,
            )
            .await;
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "RES-R1-P1-14: hanging template probe must time out quickly, took {:?}",
                started.elapsed()
            );
            assert_eq!(
                st_hang,
                CloneCleanupStatus::RetainedUncertain,
                "RES-R1-P1-14: unavailable template hashes must retain uncertain content"
            );
            assert!(ret_hang.is_some());
        }
    });
}

/// RES-R2-P0-02 专项回归：
/// 1) Pull 在 Fetch 期间发生分支/HEAD 漂移（包括漂移到等于 `FETCH_HEAD` 的原旧 HEAD 跳过漏洞场景）或 Index 漂移 ->
///    整合前重验必须立即返回 `StaleState("pull_state_drifted_during_fetch")` 中止，忽略文件与 `.git/index` 字节原样保留；
/// 2) 目录改名（`old/` -> `new/` 且对端在 `old/` 新增跟踪文件 `old/secret.env`，合并算法最终写入工作树 `new/secret.env`）
///    碰撞本地被忽略的 `new/secret.env` -> `merge_branch`、`pull_remote_with_env`（Merge/Rebase）与 `rebase_branch` 均拦截并保持忽略文件与 `.git/index` 字节 100% 未变。
#[test]
fn res_r2_narrow_p0_02_pull_fetch_head_drift_and_directory_rename_ignored_protection() {
    let rt = build_test_rt();
    rt.block_on(async {
            // 场景 1：Pull Fetch 期间 HEAD / 分支漂移与 Index 漂移中止回归
            {
                let remote = TempBareRemote::new("turret-r2-p002-drift-remote");
                let work = ExclusiveTempDir::new_or_panic("turret-r2-p002-drift-work");
                let pusher = work.path().join("pusher");
                let local_head_drift = work.path().join("local-head-drift");
                let local_idx_drift = work.path().join("local-idx-drift");

                for dst in [&pusher, &local_head_drift, &local_idx_drift] {
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        work.path(),
                        &["clone", &remote.file_url(), &dst.to_string_lossy()],
                    );
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        dst,
                        &["config", "--local", "user.name", "Drift Test"],
                    );
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        dst,
                        &["config", "--local", "user.email", "drift@turret.local"],
                    );
                }

                // 远端新增提交并推送
                fs::write(pusher.join("remote_new.txt"), b"remote update\n")
                    .expect("write remote_new");
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &pusher,
                    &["add", "remote_new.txt"],
                );
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &pusher,
                    &["commit", "-m", "feat: remote commit"],
                );
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &pusher,
                    &["push", "origin", "main"],
                );

                // 1a. Fetch 后钩子内把本地 HEAD 切到新分支（并写入被忽略文件）-> 必须报 StaleState 中止
                let ign_bytes = b"LOCAL_IGNORED_DURING_HEAD_DRIFT\n";
                fs::write(local_head_drift.join(".gitignore"), b"local.ign\n")
                    .expect("write gitignore");
                fs::write(local_head_drift.join("local.ign"), ign_bytes).expect("write local.ign");
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &local_head_drift,
                    &["add", ".gitignore"],
                );
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &local_head_drift,
                    &["commit", "-m", "chore: ignore local.ign"],
                );
                let drift_mgr = remote.new_isolated_manager(work.path().join("data-head-drift"));
                let (drift_h, drift_snap) = drift_mgr
                    .open_repo_handle(&local_head_drift, None)
                    .await
                    .expect("open local_head_drift");

                let env_for_hook = remote.env_state.clone();
                let work_for_hook = work.path().to_path_buf();
                let repo_for_hook = local_head_drift.clone();
                let hook_idx_snapshot = Arc::new(StdMutex::new(Vec::<u8>::new()));
                let hook_idx_slot = Arc::clone(&hook_idx_snapshot);
                let head_drift_err = pull_remote_with_env_and_hook(
                    &drift_h,
                    PullRequest {
                        repo_id: drift_h.repo_id().to_string(),
                        remote_name: Some("origin".to_string()),
                        branch_name: Some("main".to_string()),
                        strategy: PullStrategy::Merge,
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-r2-p002-head-drift".to_string(),
                        expected_state_version: drift_snap.state_version,
                    },
                    |_| {},
                    &remote.iso_envs,
                    None,
                    Some(Box::new(move || {
                        // 在 Fetch 后、整合前外部切换分支并移动 HEAD
                        run_unit_isolated_git(
                            &env_for_hook,
                            &work_for_hook,
                            &repo_for_hook,
                            &["checkout", "-b", "drifted-branch"],
                        );
                        *lock_std_mutex(&hook_idx_slot) =
                            fs::read(repo_for_hook.join(".git").join("index"))
                                .expect("capture index bytes right after drift");
                    })),
                )
                .await
                .expect_err("HEAD/branch drift during pull fetch must abort with StaleState");
                assert_eq!(head_drift_err.code, AppErrorCode::StaleState);
                assert_eq!(
                    head_drift_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("pull_state_drifted_during_fetch")
                );
                assert_eq!(
                    fs::read(local_head_drift.join("local.ign")).expect("re-read local.ign"),
                    ign_bytes
                );
                assert_eq!(
                    fs::read(local_head_drift.join(".git").join("index"))
                        .expect("re-read index after abort"),
                    *lock_std_mutex(&hook_idx_snapshot),
                    "aborted pull must not mutate .git/index after drift"
                );

                // 1b. Fetch 后钩子内修改 Index（`git add` 新暂存文件）但 HEAD 不变 -> 同样以 StaleState 中止
                let idx_mgr = remote.new_isolated_manager(work.path().join("data-idx-drift"));
                let (idx_h, idx_snap) = idx_mgr
                    .open_repo_handle(&local_idx_drift, None)
                    .await
                    .expect("open local_idx_drift");
                let env_idx_hook = remote.env_state.clone();
                let work_idx_hook = work.path().to_path_buf();
                let repo_idx_hook = local_idx_drift.clone();
                let idx_after_hook = Arc::new(StdMutex::new(Vec::<u8>::new()));
                let idx_after_slot = Arc::clone(&idx_after_hook);
                let idx_drift_err = pull_remote_with_env_and_hook(
                    &idx_h,
                    PullRequest {
                        repo_id: idx_h.repo_id().to_string(),
                        remote_name: Some("origin".to_string()),
                        branch_name: Some("main".to_string()),
                        strategy: PullStrategy::Merge,
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-r2-p002-idx-drift".to_string(),
                        expected_state_version: idx_snap.state_version,
                    },
                    |_| {},
                    &remote.iso_envs,
                    None,
                    Some(Box::new(move || {
                        fs::write(repo_idx_hook.join("staged_mid_fetch.txt"), b"staged\n")
                            .expect("write staged_mid_fetch.txt");
                        run_unit_isolated_git(
                            &env_idx_hook,
                            &work_idx_hook,
                            &repo_idx_hook,
                            &["add", "staged_mid_fetch.txt"],
                        );
                        *lock_std_mutex(&idx_after_slot) =
                            fs::read(repo_idx_hook.join(".git").join("index"))
                                .expect("capture index after mid-fetch git add");
                    })),
                )
                .await
                .expect_err("Index drift during pull fetch must abort with StaleState");
                assert_eq!(idx_drift_err.code, AppErrorCode::StaleState);
                assert_eq!(
                    idx_drift_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("indexDrifted"))
                        .and_then(serde_json::Value::as_bool),
                    Some(true)
                );
                assert_eq!(
                    fs::read(local_idx_drift.join(".git").join("index"))
                        .expect("re-read idx after abort"),
                    *lock_std_mutex(&idx_after_hook)
                );
            }

            // 场景 2：目录改名（本地 `old/` -> `new/`，对端新增 `old/secret.env` -> 合并/变基实际落地 `new/secret.env`）
            //        覆盖 `merge_branch`、`rebase_branch` 与 `pull_remote_with_env`（Merge 与 Rebase），
            //        验证失败时本地被忽略 `new/secret.env` 与 `.git/index` 原始字节 100% 未变
            {
                let env = IsolatedIdentityTestHarness::new(
                    "turret-r2-p002-dir-rename",
                    "[user]\n\tname = Dir Rename Guard\n\temail = dirrename@turret.local\n",
                );
                let bare_remote = env.root_dir.join("dir-rename-origin.git");
                env.git_ok(
                    &env.root_dir,
                    &["init", "--bare", &bare_remote.to_string_lossy()],
                );
                let repo_dir = env.init_clean_repo("repo-dir-rename");
                fs::create_dir_all(repo_dir.join("old")).expect("create old/");
                fs::write(repo_dir.join(".gitignore"), b"new/secret.env\n")
                    .expect("write .gitignore");
                // 在 `old/` 放置多个含足够熵的文件，确保 Git merge-ort 稳定判定 `old/ -> new/` 目录改名
                for idx in 0..4 {
                    fs::write(
                        repo_dir.join(format!("old/mod_{idx}.txt")),
                        format!("module-{idx}-stable-content-for-directory-rename-detection\n"),
                    )
                    .expect("write old file");
                }
                env.git_ok(&repo_dir, &["add", ".gitignore", "old"]);
                env.git_ok(&repo_dir, &["commit", "-m", "chore: seed old dir"]);
                env.git_ok(
                    &repo_dir,
                    &["remote", "add", "origin", &bare_remote.to_string_lossy()],
                );

                // 对端分支在 `old/` 下新增跟踪文件 `old/secret.env`（注意不在 `new/` 中！）
                env.git_ok(&repo_dir, &["checkout", "-b", "remote-adds-in-old"]);
                fs::write(
                    repo_dir.join("old/secret.env"),
                    b"REMOTE_OLD_SECRET_MOVED_TO_NEW\n",
                )
                .expect("write old/secret.env");
                env.git_ok(&repo_dir, &["add", "old/secret.env"]);
                env.git_ok(&repo_dir, &["commit", "-m", "feat: add old/secret.env"]);
                env.git_ok(
                    &repo_dir,
                    &["push", "origin", "remote-adds-in-old:refs/heads/main"],
                );

                // 回到本地 `main` 将 `old/` 整目录改名为 `new/`
                env.git_ok(&repo_dir, &["checkout", "main"]);
                env.git_ok(&repo_dir, &["mv", "old", "new"]);
                env.git_ok(&repo_dir, &["commit", "-m", "refactor: rename old to new"]);

                // 写入被忽略的本地机密文件 `new/secret.env`
                let local_secret = b"LOCAL_IGNORED_NEW_SECRET_MUST_SURVIVE_DIR_RENAME\n";
                fs::write(repo_dir.join("new/secret.env"), local_secret)
                    .expect("write local ignored new/secret.env");
                let head_before = env
                    .git_ok(&repo_dir, &["rev-parse", "HEAD"])
                    .trim()
                    .to_string();
                let idx_before =
                    fs::read(repo_dir.join(".git").join("index")).expect("read index before");

                let mgr = env.new_manager();
                let (handle, _) = mgr
                    .open_repo_handle(&repo_dir, None)
                    .await
                    .expect("open repo-dir-rename");

                let assert_untouched = |label: &str| {
                    assert_eq!(
                        fs::read(repo_dir.join("new/secret.env")).expect("read new/secret.env"),
                        local_secret,
                        "{label}: ignored new/secret.env must remain untouched"
                    );
                    assert_eq!(
                        fs::read(repo_dir.join(".git").join("index")).expect("read index"),
                        idx_before,
                        "{label}: raw .git/index bytes must remain untouched"
                    );
                    assert_eq!(
                        env.git_ok(&repo_dir, &["rev-parse", "HEAD"]).trim(),
                        head_before,
                        "{label}: HEAD must remain unchanged"
                    );
                };

                let assert_dir_rename_conflict = |label: &str, err: &AppError| {
                    assert_eq!(err.code, AppErrorCode::RepoConflict, "{label}: code");
                    assert_eq!(
                        err.details
                            .as_ref()
                            .and_then(|d| d.get("reason"))
                            .and_then(serde_json::Value::as_str),
                        Some("local_changes_would_be_overwritten"),
                        "{label}: reason must be local_changes_would_be_overwritten"
                    );
                    let paths: Vec<&str> = err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("conflictingPaths"))
                        .and_then(serde_json::Value::as_array)
                        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                        .unwrap_or_default();
                    assert!(
                        paths.contains(&"new/secret.env"),
                        "{label}: conflictingPaths must contain new/secret.env: {paths:?}"
                    );
                };

                // 2a. merge_branch 必须通过 merge-tree 捕获 `old/secret.env` -> `new/secret.env` 目录改名碰撞
                let snap = handle.refresh_snapshot(None).await.expect("refresh");
                let merge_err = merge_branch(
                    &handle,
                    MergeBranchRequest {
                        repo_id: handle.repo_id().to_string(),
                        source_ref: "refs/heads/remote-adds-in-old".to_string(),
                        no_fast_forward: false,
                        operation_id: "op-dir-rename-merge".to_string(),
                        expected_state_version: snap.state_version,
                    },
                    None,
                )
                .await
                .expect_err(
                    "directory rename colliding with ignored new/secret.env must block merge",
                );
                assert_dir_rename_conflict("merge_branch", &merge_err);
                assert_untouched("merge_branch");

                // 2b. rebase_branch 同样必须在重放前拦截目录改名碰撞
                let snap = handle.refresh_snapshot(None).await.expect("refresh");
                let rebase_err = rebase_branch(
                    &handle,
                    RebaseBranchRequest {
                        repo_id: handle.repo_id().to_string(),
                        onto_ref: "refs/heads/remote-adds-in-old".to_string(),
                        operation_id: "op-dir-rename-rebase".to_string(),
                        expected_state_version: snap.state_version,
                    },
                    None,
                )
                .await
                .expect_err(
                    "directory rename colliding with ignored new/secret.env must block rebase",
                );
                assert_dir_rename_conflict("rebase_branch", &rebase_err);
                assert_untouched("rebase_branch");

                // 2c. pull_remote_with_env（Merge 与 Rebase）同样拦截目录改名碰撞
                for (strategy, op_id) in [
                    (PullStrategy::Merge, "op-dir-rename-pull-merge"),
                    (PullStrategy::Rebase, "op-dir-rename-pull-rebase"),
                ] {
                    let snap = handle.refresh_snapshot(None).await.expect("refresh");
                    let pull_err = pull_remote_with_env_and_hook(
                        &handle,
                        PullRequest {
                            repo_id: handle.repo_id().to_string(),
                            remote_name: Some("origin".to_string()),
                            branch_name: Some("main".to_string()),
                            strategy,
                            auth_mode: SyncAuthMode::NonInteractive,
                            operation_id: op_id.to_string(),
                            expected_state_version: snap.state_version,
                        },
                        |_| {},
                        &env.envs,
                        None,
                        None,
                    )
                    .await
                    .expect_err(
                        "directory rename colliding with ignored new/secret.env must block pull",
                    );
                    assert_dir_rename_conflict(op_id, &pull_err);
                    assert_untouched(op_id);
                }
            }

            // 场景 3（NARROW-P0-03）：Fetch 后重验通过且 `mid_probe.head_oid == FETCH_HEAD`，
            //        随后在整合派发紧邻前（`before_integrate_dispatch_hook`）外部切到分叉旧分支并写入碰撞忽略文件 ->
            //        最终整合前复核必须以 `StaleState("pull_state_drifted_before_integrate")` 中止，忽略文件与 `.git/index` 字节原样保留
            {
                let remote = TempBareRemote::new("turret-r2-p003-pre-integ-remote");
                let work = ExclusiveTempDir::new_or_panic("turret-r2-p003-pre-integ-work");
                let pusher = work.path().join("pusher");
                let local_repo = work.path().join("local-pre-integ");

                for dst in [&pusher, &local_repo] {
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        work.path(),
                        &["clone", &remote.file_url(), &dst.to_string_lossy()],
                    );
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        dst,
                        &["config", "--local", "user.name", "PreInteg"],
                    );
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        dst,
                        &["config", "--local", "user.email", "preinteg@turret.local"],
                    );
                }
                // 先在本地打好 behind-branch（不含 collide.env，但忽略 collide.env）
                fs::write(pusher.join(".gitignore"), b"collide.env\n").expect("write gitignore");
                run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["add", ".gitignore"]);
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &pusher,
                    &["commit", "-m", "chore: ignore collide.env"],
                );
                run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["push", "origin", "main"]);
                run_unit_isolated_git(&remote.env_state, work.path(), &local_repo, &["pull", "--ff-only", "origin", "main"]);
                run_unit_isolated_git(&remote.env_state, work.path(), &local_repo, &["branch", "behind-branch"]);

                // 远端新增跟踪 collide.env，同时把本地 main 快进到与远端一致（确保 mid_probe.head_oid == FETCH_HEAD！）
                fs::write(pusher.join("collide.env"), b"REMOTE_COLLIDE_ENV\n").expect("write remote collide");
                run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["add", "-f", "collide.env"]);
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &pusher,
                    &["commit", "-m", "feat: add collide.env"],
                );
                run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["push", "origin", "main"]);
                run_unit_isolated_git(&remote.env_state, work.path(), &local_repo, &["pull", "--ff-only", "origin", "main"]);

                let mgr = remote.new_isolated_manager(work.path().join("data-pre-integ"));
                let (handle, snap) = mgr
                    .open_repo_handle(&local_repo, None)
                    .await
                    .expect("open local-pre-integ");

                let local_secret = b"LOCAL_IGNORED_COLLIDE_PRE_INTEGRATE\n";
                let env_h = remote.env_state.clone();
                let work_h = work.path().to_path_buf();
                let repo_h = local_repo.clone();
                let idx_snap = Arc::new(StdMutex::new(Vec::<u8>::new()));
                let idx_slot = Arc::clone(&idx_snap);
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);

                let err = pull_remote_with_env_and_hooks(
                    &handle,
                    PullRequest {
                        repo_id: handle.repo_id().to_string(),
                        remote_name: Some("origin".to_string()),
                        branch_name: Some("main".to_string()),
                        strategy: PullStrategy::Merge,
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-n-p0-03-pre-integ".to_string(),
                        expected_state_version: snap.state_version,
                    },
                    |_| {},
                    &remote.iso_envs,
                    None,
                    None,
                    Some(Box::new(move || {
                        hook_fired_cb.store(true, Ordering::Release);
                        run_unit_isolated_git(
                            &env_h,
                            &work_h,
                            &repo_h,
                            &["checkout", "behind-branch"],
                        );
                        fs::write(repo_h.join("collide.env"), local_secret)
                            .expect("write local ignored collide.env");
                        *lock_std_mutex(&idx_slot) =
                            fs::read(repo_h.join(".git").join("index")).expect("capture idx");
                    })),
                )
                .await
                .expect_err("NARROW-P0-03: drift before integrate dispatch must abort with StaleState");

                assert!(hook_fired.load(Ordering::Acquire), "before_integrate_dispatch_hook must fire");
                assert_eq!(err.code, AppErrorCode::StaleState);
                assert_eq!(
                    err.details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("pull_state_drifted_before_integrate")
                );
                assert_eq!(
                    fs::read(local_repo.join("collide.env")).expect("collide.env must survive"),
                    local_secret
                );
                assert_eq!(
                    fs::read(local_repo.join(".git").join("index")).expect("index must survive"),
                    *lock_std_mutex(&idx_snap)
                );
            }

            // 场景 4（NARROW-P0-04）：
            // 4a) 本地普通文件 `d` vs 对端目录 `d/x` 触发文件/目录冲突落地 `d~HEAD` 碰撞本地被忽略 `d~HEAD` ->
            //     merge-tree 侧名称对齐 `"HEAD"` 后，`merge_branch` 与 `Pull(Merge)` 均精确拦截并保护 `d~HEAD`；
            // 4b) `rebase.rebaseMerges = true` 且待重放范围含多父 merge 提交 + 本地忽略文件 ->
            //     独立 `rebase_branch` 不再硬编码 `rebase_merges=false`，必须保守拒绝 `ignored_protection_output_paths_unverifiable`。
            {
                let env = IsolatedIdentityTestHarness::new(
                    "turret-r2-n-p004-merge-side-and-rebase-merges",
                    "[user]\n\tname = P004 Guard\n\temail = p004@turret.local\n",
                );
                let bare_remote = env.root_dir.join("p004-origin.git");
                env.git_ok(&env.root_dir, &["init", "--bare", &bare_remote.to_string_lossy()]);
                let repo_fd = env.init_clean_repo("repo-d-tilde-head");
                fs::write(repo_fd.join(".gitignore"), b"d~HEAD\n").expect("write .gitignore");
                env.git_ok(&repo_fd, &["add", ".gitignore"]);
                env.git_ok(&repo_fd, &["commit", "-m", "chore: ignore d~HEAD"]);
                env.git_ok(
                    &repo_fd,
                    &["remote", "add", "origin", &bare_remote.to_string_lossy()],
                );

                // 对端分支创建目录 `d/x`
                env.git_ok(&repo_fd, &["checkout", "-b", "remote-dir-d"]);
                fs::create_dir_all(repo_fd.join("d")).expect("create dir d");
                fs::write(repo_fd.join("d/x"), b"REMOTE_DIR_D_X\n").expect("write d/x");
                env.git_ok(&repo_fd, &["add", "d/x"]);
                env.git_ok(&repo_fd, &["commit", "-m", "feat: add d/x"]);
                env.git_ok(&repo_fd, &["push", "origin", "remote-dir-d:refs/heads/main"]);

                // 本地 main 创建普通文件 `d` 并在工作树放入被忽略的 `d~HEAD`
                env.git_ok(&repo_fd, &["checkout", "main"]);
                fs::write(repo_fd.join("d"), b"LOCAL_FILE_D\n").expect("write file d");
                env.git_ok(&repo_fd, &["add", "d"]);
                env.git_ok(&repo_fd, &["commit", "-m", "feat: add file d"]);
                let secret_tilde = b"LOCAL_IGNORED_D_TILDE_HEAD_SECRET\n";
                fs::write(repo_fd.join("d~HEAD"), secret_tilde).expect("write ignored d~HEAD");
                let idx_before = fs::read(repo_fd.join(".git").join("index")).expect("idx before");

                let mgr = env.new_manager();
                let (h_fd, snap_fd) = mgr.open_repo_handle(&repo_fd, None).await.expect("open repo-d");

                let m_err = merge_branch(
                    &h_fd,
                    MergeBranchRequest {
                        repo_id: h_fd.repo_id().to_string(),
                        source_ref: "refs/heads/remote-dir-d".to_string(),
                        no_fast_forward: false,
                        operation_id: "op-n-p0-04-merge-d-tilde".to_string(),
                        expected_state_version: snap_fd.state_version,
                    },
                    None,
                )
                .await
                .expect_err("NARROW-P0-04: merge_branch must block collision with ignored d~HEAD");
                assert_eq!(m_err.code, AppErrorCode::RepoConflict);
                assert_eq!(
                    m_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("local_changes_would_be_overwritten")
                );
                let m_paths: Vec<&str> = m_err
                    .details
                    .as_ref()
                    .and_then(|d| d.get("conflictingPaths"))
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                assert!(
                    m_paths.contains(&"d~HEAD"),
                    "NARROW-P0-04: conflictingPaths must contain d~HEAD: {m_paths:?}"
                );
                assert_eq!(fs::read(repo_fd.join("d~HEAD")).expect("d~HEAD"), secret_tilde);
                assert_eq!(fs::read(repo_fd.join(".git").join("index")).expect("idx"), idx_before);

                let snap_fd2 = h_fd.refresh_snapshot(None).await.expect("refresh");
                let p_err = pull_remote_with_env_and_hooks(
                    &h_fd,
                    PullRequest {
                        repo_id: h_fd.repo_id().to_string(),
                        remote_name: Some("origin".to_string()),
                        branch_name: Some("main".to_string()),
                        strategy: PullStrategy::Merge,
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-n-p0-04-pull-d-tilde".to_string(),
                        expected_state_version: snap_fd2.state_version,
                    },
                    |_| {},
                    &env.envs,
                    None,
                    None,
                    None,
                )
                .await
                .expect_err("NARROW-P0-04: Pull(Merge) must block collision with ignored d~HEAD");
                assert_eq!(p_err.code, AppErrorCode::RepoConflict);
                assert_eq!(
                    p_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("local_changes_would_be_overwritten")
                );
                assert_eq!(fs::read(repo_fd.join("d~HEAD")).expect("d~HEAD"), secret_tilde);
                assert_eq!(fs::read(repo_fd.join(".git").join("index")).expect("idx"), idx_before);

                // 4b) 独立 rebase_branch 尊重 `rebase.rebaseMerges = true` 并对多父 merge 提交保守拒绝
                let repo_rm = env.init_clean_repo("repo-rebase-merges-cfg");
                fs::write(repo_rm.join(".gitignore"), b"secret.ign\n").expect("write .gitignore");
                env.git_ok(&repo_rm, &["add", ".gitignore"]);
                env.git_ok(&repo_rm, &["commit", "-m", "chore: ignore secret.ign"]);
                env.git_ok(&repo_rm, &["checkout", "-b", "onto-branch"]);
                fs::write(repo_rm.join("onto.txt"), b"onto\n").expect("write onto");
                env.git_ok(&repo_rm, &["add", "onto.txt"]);
                env.git_ok(&repo_rm, &["commit", "-m", "feat: onto commit"]);
                env.git_ok(&repo_rm, &["checkout", "main"]);
                env.git_ok(&repo_rm, &["checkout", "-b", "side-feature"]);
                fs::write(repo_rm.join("side.txt"), b"side\n").expect("write side");
                env.git_ok(&repo_rm, &["add", "side.txt"]);
                env.git_ok(&repo_rm, &["commit", "-m", "feat: side commit"]);
                env.git_ok(&repo_rm, &["checkout", "main"]);
                fs::write(repo_rm.join("main_div.txt"), b"main\n").expect("write main_div");
                env.git_ok(&repo_rm, &["add", "main_div.txt"]);
                env.git_ok(&repo_rm, &["commit", "-m", "feat: main commit"]);
                env.git_ok(&repo_rm, &["merge", "--no-ff", "-m", "merge side", "side-feature"]);
                env.git_ok(&repo_rm, &["config", "--local", "rebase.rebaseMerges", "true"]);

                let secret_ign = b"LOCAL_IGNORED_REBASE_MERGES_SECRET\n";
                fs::write(repo_rm.join("secret.ign"), secret_ign).expect("write secret.ign");
                let rm_idx_before = fs::read(repo_rm.join(".git").join("index")).expect("idx");
                let (h_rm, snap_rm) = mgr.open_repo_handle(&repo_rm, None).await.expect("open repo-rm");
                let rm_err = rebase_branch(
                    &h_rm,
                    RebaseBranchRequest {
                        repo_id: h_rm.repo_id().to_string(),
                        onto_ref: "refs/heads/onto-branch".to_string(),
                        operation_id: "op-n-p0-04-rebase-merges".to_string(),
                        expected_state_version: snap_rm.state_version,
                    },
                    None,
                )
                .await
                .expect_err("NARROW-P0-04: standalone rebase_branch with rebase.rebaseMerges=true and merge commit must refuse conservatively");
                assert_eq!(rm_err.code, AppErrorCode::RepoConflict);
                assert_eq!(
                    rm_err
                        .details
                        .as_ref()
                        .and_then(|d| d.get("reason"))
                        .and_then(serde_json::Value::as_str),
                    Some("ignored_protection_output_paths_unverifiable")
                );
                assert_eq!(fs::read(repo_rm.join("secret.ign")).expect("secret.ign"), secret_ign);
                assert_eq!(fs::read(repo_rm.join(".git").join("index")).expect("idx"), rm_idx_before);
            }

            // 场景 5（NARROW-P1-01 / 11I 回归）：`git rebase --continue` 正常完成后遗留独立 `.git/REBASE_HEAD`
            //        （不含 `rebase-merge`/`rebase-apply`）时，Pull(Merge) 不得误报 `pull_operation_state_drifted_during_fetch`
            {
                let remote = TempBareRemote::new("turret-r2-n-p101-rebase-head-remote");
                let work = ExclusiveTempDir::new_or_panic("turret-r2-n-p101-rebase-head-work");
                let pusher = work.path().join("pusher");
                let local = work.path().join("local-rebase-head");
                for dst in [&pusher, &local] {
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        work.path(),
                        &["clone", &remote.file_url(), &dst.to_string_lossy()],
                    );
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        dst,
                        &["config", "--local", "user.name", "RebaseHeadTest"],
                    );
                    run_unit_isolated_git(
                        &remote.env_state,
                        work.path(),
                        dst,
                        &["config", "--local", "user.email", "rh@turret.local"],
                    );
                }
                fs::write(pusher.join("upstream_ok.txt"), b"from upstream\n").expect("write");
                run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["add", "upstream_ok.txt"]);
                run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &pusher,
                    &["commit", "-m", "feat: upstream ok"],
                );
                run_unit_isolated_git(&remote.env_state, work.path(), &pusher, &["push", "origin", "main"]);

                // 模拟刚结束的 rebase --continue 遗留独立 REBASE_HEAD（无 rebase-merge/rebase-apply）
                let local_head = run_unit_isolated_git(
                    &remote.env_state,
                    work.path(),
                    &local,
                    &["rev-parse", "HEAD"],
                );
                fs::write(local.join(".git").join("REBASE_HEAD"), format!("{local_head}\n"))
                    .expect("write leftover REBASE_HEAD");
                assert!(!local.join(".git").join("rebase-merge").exists());
                assert!(!local.join(".git").join("rebase-apply").exists());

                let mgr = remote.new_isolated_manager(work.path().join("data-rebase-head"));
                let (handle, snap) = mgr.open_repo_handle(&local, None).await.expect("open local");
                let pull_res = pull_remote_with_env_and_hooks(
                    &handle,
                    PullRequest {
                        repo_id: handle.repo_id().to_string(),
                        remote_name: Some("origin".to_string()),
                        branch_name: Some("main".to_string()),
                        strategy: PullStrategy::Merge,
                        auth_mode: SyncAuthMode::NonInteractive,
                        operation_id: "op-n-p1-01-leftover-rebase-head".to_string(),
                        expected_state_version: snap.state_version,
                    },
                    |_| {},
                    &remote.iso_envs,
                    None,
                    None,
                    None,
                )
                .await
                .expect("NARROW-P1-01: standalone leftover REBASE_HEAD must NOT block Pull");
                assert!(!pull_res.has_conflicts);
                assert!(!pull_res.refresh_failed);
                assert!(local.join("upstream_ok.txt").is_file());
            }
        });
}

/// RES-R2-P0-03 & RES-R2-P1-12 专项回归：
/// 1) 无 manifest 场景植入 0 字节 `tmp_pack_*`、带合法 12 字节 `PACK` 头的外来 `tmp_pack_*` 以及未被引用的真实完整外来 `.pack/.idx` ->
///    全部返回 `RetainedUncertain` 且外来文件原字节完整保留；
/// 2) 单次流建立基线期间（`during_baseline_stream_hook`）对 `README.md` 执行同 inode 等长原地改写 ->
///    单流校验/Pass-1 核验绝不将改写后字节吸纳为可信基线，返回 `RetainedUncertain` 且改写后文件原样保留；
/// 3) 删除紧邻前（`before_each_unlink_hook`）将目标普通文件替换为外来同长度内容或另一新文件 ->
///    `unlink_verified_child_entry_nofollow` 拒绝删除替换后对象、返回 `RetainedUncertain` 且外来内容毫发无损；
/// 4) 自证 `before_delete_pass_hook` 内部 `panic!` 强制传播而不被 `let _ = spawn_blocking(...).await` 静默吞掉。
#[test]
fn res_r2_narrow_p0_03_clone_cleanup_foreign_tmp_pack_baseline_stream_mutation_and_pre_unlink_swap()
{
    use std::io::{Seek, SeekFrom, Write};

    let remote = TempBareRemote::new("turret-r2-p003-narrow-remote");
    let dest_root = ExclusiveTempDir::new_or_panic("turret-r2-p003-narrow-dest");
    let make_staging = |label: &str| {
        let target = dest_root.path().join(label);
        let resolved = resolve_and_validate_repo_target_path(&target.to_string_lossy(), false)
            .expect("resolve target");
        let ctx = create_owned_clone_staging_dir_sync(&resolved, label, None)
            .ok()
            .expect("create staging ctx")
            .with_expected_remote_url(remote.file_url());
        let out = build_isolated_test_git_cmd(
            &remote.env_state,
            &ctx.staging_dir,
            &[
                "-c",
                "core.autocrlf=false",
                "clone",
                "--branch",
                "main",
                "--",
                &remote.file_url(),
                &ctx.clone_work_dir.to_string_lossy(),
            ],
            &remote.iso_envs,
        )
        .output()
        .expect("run real clone");
        assert!(out.status.success(), "clone failed: {out:?}");
        ctx
    };

    let rt = build_test_rt();
    rt.block_on(async {
            // 1a & 1b：0 字节 tmp_pack_* 与 12 字节合法 PACK 头外来 tmp_pack_* -> 必须全部保留并返回 RetainedUncertain
            for (label, fname, payload) in [
                ("foreign-empty-tmp-pack", "tmp_pack_empty01", b"".as_slice()),
                (
                    "foreign-hdr-tmp-pack",
                    "tmp_pack_hdr01",
                    b"PACK\x00\x00\x00\x02\x00\x00\x00\x01FOREIGN_SECRET_PAYLOAD".as_slice(),
                ),
            ] {
                let ctx = make_staging(label);
                let pack_dir = ctx.clone_work_dir.join(".git").join("objects").join("pack");
                fs::create_dir_all(&pack_dir).expect("ensure pack dir");
                let foreign_path = pack_dir.join(fname);
                fs::write(&foreign_path, payload).expect("plant foreign tmp_pack");
                let (st, ret) = cleanup_clone_staging_dir_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                )
                .await;
                assert_eq!(
                    st,
                    CloneCleanupStatus::RetainedUncertain,
                    "RES-R2-P0-03: {label} must NEVER be deleted without manifest"
                );
                assert!(ret.is_some());
                assert_eq!(
                    fs::read(&foreign_path).expect("foreign tmp_pack must survive"),
                    payload
                );
            }

            // 1c（NARROW-P2-02）：外部另一仓库生成的真实合法 `.pack + .idx` 对（固定提交时间并逐命令断言成功）->
            //    本地 `fsck --full --strict` 检出 dangling/unreachable 对象，绝不误删并返回 RetainedUncertain
            {
                let foreign_remote = TempBareRemote::new("turret-r2-p003-foreign-pack-src");
                let foreign_work = dest_root.path().join("foreign-pack-builder");
                let mut foreign_envs = foreign_remote.iso_envs.clone();
                foreign_envs.extend([
                    (
                        OsString::from("GIT_AUTHOR_DATE"),
                        OsString::from("1700000200 +0000"),
                    ),
                    (
                        OsString::from("GIT_COMMITTER_DATE"),
                        OsString::from("1700000200 +0000"),
                    ),
                ]);
                let out_fc = build_isolated_test_git_cmd(
                    &foreign_remote.env_state,
                    dest_root.path(),
                    &[
                        "clone",
                        &foreign_remote.file_url(),
                        &foreign_work.to_string_lossy(),
                    ],
                    &foreign_envs,
                )
                .output()
                .expect("clone foreign repo");
                assert!(out_fc.status.success(), "clone foreign failed: {out_fc:?}");
                fs::write(
                    foreign_work.join("unrelated_foreign.txt"),
                    b"FOREIGN_UNREACHABLE_PACK_PAYLOAD\n",
                )
                .expect("write unrelated file");
                for setup_args in [
                    &["config", "--local", "user.name", "Foreign"][..],
                    &["config", "--local", "user.email", "foreign@turret.local"][..],
                    &["add", "unrelated_foreign.txt"][..],
                    &["commit", "-m", "foreign commit"][..],
                    &["repack", "-a", "-d"][..],
                ] {
                    let out = build_isolated_test_git_cmd(
                        &foreign_remote.env_state,
                        &foreign_work,
                        setup_args,
                        &foreign_envs,
                    )
                    .output()
                    .unwrap_or_else(|e| panic!("run foreign setup {setup_args:?}: {e}"));
                    assert!(
                        out.status.success(),
                        "foreign setup {setup_args:?} failed: {out:?}"
                    );
                }

                let foreign_pack_dir = foreign_work.join(".git").join("objects").join("pack");
                let mut copied_files = Vec::new();
                let ctx = make_staging("foreign-valid-pack-pair");
                let dst_pack_dir = ctx.clone_work_dir.join(".git").join("objects").join("pack");
                fs::create_dir_all(&dst_pack_dir).expect("ensure dst pack dir");
                for entry in fs::read_dir(&foreign_pack_dir).expect("read foreign pack dir") {
                    let entry = entry.expect("entry");
                    let name = entry.file_name();
                    let name_s = name.to_string_lossy();
                    if name_s.ends_with(".pack") || name_s.ends_with(".idx") {
                        let dst = dst_pack_dir.join(&name);
                        let bytes = fs::read(entry.path()).expect("read foreign pack/idx");
                        fs::write(&dst, &bytes).expect("plant foreign pack/idx");
                        copied_files.push((dst, bytes));
                    }
                }
                assert!(copied_files.len() >= 2, "must have planted a real pack+idx pair");

                let (st, ret) = cleanup_clone_staging_dir_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                )
                .await;
                assert_eq!(
                    st,
                    CloneCleanupStatus::RetainedUncertain,
                    "RES-R2-P0-03: valid but unreachable foreign pack+idx must be retained"
                );
                assert!(ret.is_some());
                for (path, orig_bytes) in copied_files {
                    assert_eq!(
                        fs::read(&path).expect("foreign pack/idx must survive untouched"),
                        orig_bytes
                    );
                }
            }

            // 1d（NARROW-P0-05）：向合法克隆暂存仓植入格式合法的 `.git/FETCH_HEAD`（非全新 clone 产物，无独立归属证据）->
            //    必须返回 RetainedUncertain 且 `.git/FETCH_HEAD` 原字节完好保留
            {
                let ctx = make_staging("foreign-valid-fetch-head");
                let head_oid_out = build_isolated_test_git_cmd(
                    &remote.env_state,
                    &ctx.clone_work_dir,
                    &["rev-parse", "HEAD"],
                    &remote.iso_envs,
                )
                .output()
                .expect("rev-parse HEAD");
                assert!(head_oid_out.status.success());
                let head_oid = String::from_utf8_lossy(&head_oid_out.stdout)
                    .trim()
                    .to_string();
                let planted_fh = ctx.clone_work_dir.join(".git").join("FETCH_HEAD");
                let fh_bytes = format!("{head_oid}\t\tbranch 'main' of {}\n", remote.file_url());
                fs::write(&planted_fh, fh_bytes.as_bytes()).expect("plant valid FETCH_HEAD");

                let (st, ret) = cleanup_clone_staging_dir_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                )
                .await;
                assert_eq!(
                    st,
                    CloneCleanupStatus::RetainedUncertain,
                    "NARROW-P0-05: planted valid .git/FETCH_HEAD without ownership evidence must be retained"
                );
                assert!(ret.is_some());
                assert_eq!(
                    fs::read(&planted_fh).expect("planted FETCH_HEAD must survive"),
                    fh_bytes.as_bytes()
                );
            }

            // 2（NARROW-P1-05）：单流建立基线期间（during_baseline_stream_hook）尝试对 README.md 执行同 inode 等长原地改写 ->
            //    POSIX 强制要求改写成功且单流/Pass-1 拦截保留；Windows 确定性断言 FILE_SHARE_READ 句柄锁拒绝并发写打开
            {
                let ctx = make_staging("baseline-stream-same-len");
                let readme_path = ctx.clone_work_dir.join("README.md");
                let orig = fs::read(&readme_path).expect("read README.md");
                let mut mutated = orig.clone();
                mutated[0] = if mutated[0] == b'Z' { b'Q' } else { b'Z' };
                assert_eq!(mutated.len(), orig.len());

                let is_windows = platform::current_platform() == PlatformTarget::Windows;
                let readme_hook = readme_path.clone();
                let mutated_hook = mutated.clone();
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);
                let (st, ret) = cleanup_clone_staging_dir_with_detailed_hooks_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                    None,
                    AUX_GIT_TIMEOUT,
                    CloneCleanupTestHooks {
                        during_baseline_stream_hook: Some(Arc::new(move |cur_path| {
                            if cur_path == readme_hook {
                                hook_fired_cb.store(true, Ordering::Release);
                                if is_windows {
                                    assert!(
                                        fs::OpenOptions::new().write(true).open(cur_path).is_err(),
                                        "Windows: FILE_SHARE_READ handle must block concurrent write open during baseline stream"
                                    );
                                } else {
                                    let mut f = fs::OpenOptions::new()
                                        .write(true)
                                        .open(cur_path)
                                        .expect("POSIX: open README.md in-place during stream");
                                    f.seek(SeekFrom::Start(0)).expect("POSIX: seek start");
                                    f.write_all(&mutated_hook)
                                        .expect("POSIX: write same-len mutation");
                                    f.sync_all().expect("POSIX: sync mutation");
                                }
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await;
                assert!(
                    hook_fired.load(Ordering::Acquire),
                    "during_baseline_stream_hook must have fired"
                );
                if is_windows {
                    assert_eq!(st, CloneCleanupStatus::Cleaned);
                } else {
                    assert_eq!(
                        st,
                        CloneCleanupStatus::RetainedUncertain,
                        "RES-R2-P0-03: same-length mutation during baseline stream must be retained"
                    );
                    assert!(ret.is_some());
                    assert_eq!(
                        fs::read(&readme_path).expect("mutated README must survive"),
                        mutated
                    );
                }
            }

            // 3a. 删除紧邻前（before_each_unlink_hook）替换目标文件为新 inode 外来文件 ->
            //     `unlink_verified_child_entry_nofollow_with_barrier` 拒绝删除替换后对象，返回 RetainedUncertain 且外来文件毫发无损
            {
                let ctx = make_staging("pre-unlink-replace");
                let readme_path = ctx.clone_work_dir.join("README.md");
                let foreign_payload = b"FOREIGN_SWAPPED_RIGHT_BEFORE_UNLINK_MUST_SURVIVE\n";
                let readme_hook = readme_path.clone();
                let swapped_once = Arc::new(AtomicBool::new(false));
                let swapped_flag = Arc::clone(&swapped_once);
                let (st, ret) = cleanup_clone_staging_dir_with_detailed_hooks_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                    None,
                    AUX_GIT_TIMEOUT,
                    CloneCleanupTestHooks {
                        before_each_unlink_hook: Some(Arc::new(move |cur_path| {
                            if cur_path == readme_hook && !swapped_flag.swap(true, Ordering::AcqRel)
                            {
                                let replacement =
                                    cur_path.with_file_name(".turret-pre-unlink-swap.tmp");
                                fs::write(&replacement, foreign_payload)
                                    .expect("write pre-unlink replacement");
                                fs::rename(&replacement, cur_path)
                                    .expect("swap target right before unlink");
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await;
                assert!(swapped_once.load(Ordering::Acquire), "hook must have fired");
                assert_eq!(
                    st,
                    CloneCleanupStatus::RetainedUncertain,
                    "RES-R2-P0-03: pre-unlink file swap must be rejected"
                );
                assert!(ret.is_some());
                assert_eq!(
                    fs::read(&readme_path).expect("swapped foreign file must survive"),
                    foreign_payload
                );
            }

            // 3b（NARROW-P0-06）：在平台内部“最后核验完成之后、原子提交交换/删除紧邻前”
            //    （`inside_platform_unlink_before_commit_hook`）将 `README.md` 替换为外来文件 ->
            //    POSIX 经原子 guard 交换检出非预期对象身份后自动换回外来文件、清理守卫槽并返回 RetainedUncertain；
            //    Windows 句柄共享锁直接阻止重命名替换。
            {
                let ctx = make_staging("platform-commit-barrier-swap");
                let readme_path = ctx.clone_work_dir.join("README.md");
                let foreign_payload = b"FOREIGN_SWAPPED_INSIDE_PLATFORM_COMMIT_BARRIER\n";
                let is_windows = platform::current_platform() == PlatformTarget::Windows;
                let readme_hook = readme_path.clone();
                let hook_fired = Arc::new(AtomicBool::new(false));
                let hook_fired_cb = Arc::clone(&hook_fired);
                let (st, ret) = cleanup_clone_staging_dir_with_detailed_hooks_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                    None,
                    AUX_GIT_TIMEOUT,
                    CloneCleanupTestHooks {
                        inside_platform_unlink_before_commit_hook: Some(Arc::new(move |cur_path| {
                            if cur_path == readme_hook
                                && !hook_fired_cb.swap(true, Ordering::AcqRel)
                            {
                                let replacement = cur_path
                                    .with_file_name(".turret-platform-commit-swap.tmp");
                                fs::write(&replacement, foreign_payload)
                                    .expect("write platform-commit replacement");
                                if is_windows {
                                    assert!(
                                        fs::rename(&replacement, cur_path).is_err(),
                                        "Windows: pinned file handle must block rename before disposition"
                                    );
                                    let _ = fs::remove_file(&replacement);
                                } else {
                                    fs::rename(&replacement, cur_path).expect(
                                        "POSIX: swap target inside platform commit barrier must succeed",
                                    );
                                }
                            }
                        })),
                        ..Default::default()
                    },
                )
                .await;
                assert!(
                    hook_fired.load(Ordering::Acquire),
                    "NARROW-P0-06: inside_platform_unlink_before_commit_hook must have fired"
                );
                if is_windows {
                    assert_eq!(st, CloneCleanupStatus::Cleaned);
                } else {
                    assert_eq!(
                        st,
                        CloneCleanupStatus::RetainedUncertain,
                        "NARROW-P0-06: swap inside final platform unlink window must return RetainedUncertain"
                    );
                    assert!(ret.is_some());
                    assert_eq!(
                        fs::read(&readme_path).expect("foreign file must survive at README.md"),
                        foreign_payload
                    );
                    // 核验守卫交换槽文件绝无残留
                    for entry in fs::read_dir(&ctx.clone_work_dir).expect("read work dir") {
                        let name = entry.expect("entry").file_name();
                        assert!(
                            !name.to_string_lossy().starts_with(".turret-unlink-guard-"),
                            "NARROW-P0-06: must not leak .turret-unlink-guard-* file: {name:?}"
                        );
                    }
                }
            }
        });

    // 4（NARROW-P1-03）：移出外层 `rt.block_on` 在纯同步上下文真自证钩子 panic 强制冒泡传播，
    //   分别校验 `before_delete_pass_hook` 与 `inside_platform_unlink_before_commit_hook` 的 `hook_fired == true`
    //   且捕获的 panic payload 精确匹配唯一哨兵消息（彻底杜绝嵌套 `block_on` 自身 panic 假通过）。
    let extract_panic_msg = |payload: Box<dyn std::any::Any + Send>| -> String {
        if let Some(s) = payload.downcast_ref::<&'static str>() {
            (*s).to_string()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            String::new()
        }
    };

    {
        const SENTINEL_BEFORE_DELETE: &str = "RES-R2-P1-12-SENTINEL-HOOK-PANIC-9941";
        let ctx = make_staging("hook-panic-before-delete");
        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_cb = Arc::clone(&hook_fired);
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let sync_rt = build_test_rt();
            sync_rt.block_on(async {
                let _ = cleanup_clone_staging_dir_with_hooks_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                    None,
                    AUX_GIT_TIMEOUT,
                    Some(Box::new(move || {
                        hook_fired_cb.store(true, Ordering::Release);
                        panic!("{SENTINEL_BEFORE_DELETE}");
                    })),
                )
                .await;
            });
        }));
        assert!(
            hook_fired.load(Ordering::Acquire),
            "NARROW-P1-03: before_delete_pass_hook must actually execute before panic"
        );
        let panic_msg =
            extract_panic_msg(panic_res.expect_err("before_delete_pass_hook panic must propagate"));
        assert!(
            panic_msg.contains(SENTINEL_BEFORE_DELETE),
            "NARROW-P1-03: panic payload must contain exact sentinel, got: {panic_msg:?}"
        );
    }

    {
        const SENTINEL_PLATFORM_COMMIT: &str = "RES-R2-P1-12-SENTINEL-COMMIT-BARRIER-9942";
        let ctx = make_staging("hook-panic-platform-commit");
        let readme_path = ctx.clone_work_dir.join("README.md");
        let hook_fired = Arc::new(AtomicBool::new(false));
        let hook_fired_cb = Arc::clone(&hook_fired);
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let sync_rt = build_test_rt();
            sync_rt.block_on(async {
                let _ = cleanup_clone_staging_dir_with_detailed_hooks_async(
                    &ctx,
                    &remote.env_state,
                    &remote.iso_envs,
                    CloneCleanupBaseline::GitStartedNoManifest,
                    None,
                    AUX_GIT_TIMEOUT,
                    CloneCleanupTestHooks {
                        inside_platform_unlink_before_commit_hook: Some(Arc::new(
                            move |cur_path| {
                                if cur_path == readme_path {
                                    hook_fired_cb.store(true, Ordering::Release);
                                    panic!("{SENTINEL_PLATFORM_COMMIT}");
                                }
                            },
                        )),
                        ..Default::default()
                    },
                )
                .await;
            });
        }));
        assert!(
                hook_fired.load(Ordering::Acquire),
                "NARROW-P1-03: inside_platform_unlink_before_commit_hook must actually execute before panic"
            );
        let panic_msg = extract_panic_msg(
            panic_res.expect_err("inside_platform_unlink_before_commit_hook panic must propagate"),
        );
        assert!(
                panic_msg.contains(SENTINEL_PLATFORM_COMMIT),
                "NARROW-P1-03: commit barrier panic payload must contain exact sentinel, got: {panic_msg:?}"
            );
    }
}
