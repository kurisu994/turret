//! 波次 11C.4 · M1.1 b 轨（b01–b07 + 并发多窗不串流）端到端后端验收套件
//!
//! 隔离与安全红线：
//! - 全部测试使用独立临时根目录、`AppState::with_data_dir` 隔离应用数据目录及独立诱饵 `bookmarks.json` 哨兵；
//! - 全部隔离 gitconfig（`HOME`/`USERPROFILE`/`XDG_CONFIG_HOME`/`GIT_CONFIG_GLOBAL`/`GIT_CONFIG_NOSYSTEM=1`），
//!   并前后只读审计宿主 `~/.gitconfig` 哈希（绝不输出原文）；
//! - 全部只读 Git 探针显式注入 `GIT_OPTIONAL_LOCKS=0`；
//! - 严禁使用任何 Tokio 宏（手动构造运行时）及任何平台条件编译分支（统一走 `current_platform()` / `std::env::consts::OS`）。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use crate::support::m11_fixtures::{
    audit_host_gitconfig_readonly, BareRemoteFixture, CloneSide, DualCloneFixture,
    HostGitConfigAuditSnapshot, IsolatedGitConfigFixture,
};

use turret_lib::env_fix::EnvFixState;
use turret_lib::git::cli_writer::{
    active_sync_operation_count, cancel_sync, execute_operation_exit, fetch_remote_with_env,
    pull_remote_with_env, push_remote_with_env, stage_paths, OperationExitRequest,
};
use turret_lib::git::state::OperationExitAction;
use turret_lib::ipc::{
    validate_sync_stream_frame, AmendBaselineRequest, AppError, AppErrorCode,
    BookmarkMutationRequest, BranchCreateRequest, BranchDeleteRequest, BranchOperationResponse,
    BranchRenameRequest, CheckoutRefRequest, CommitDetailRequest, CommitHistoryRequest,
    CommitRequest, DiffBasis, DiffKind, DiffRequest, FetchRequest, FileChangeStatus, HeadKind,
    InitRepoRequest, LayoutSnapshot, ListRefsRequest, MergeBranchRequest, PullRequest,
    PullStrategy, PushRequest, RebaseBranchRequest, RefKind, RefSelectionIntent, RepoOperationKind,
    RepoSnapshot, StagePathsRequest, SyncAuthMode, SyncStreamFrame, WindowFocusOutcome,
    WindowFocusRequest, WindowKind,
};
use turret_lib::platform::{
    build_git_command_spec, build_std_command_os, current_platform, default_git_program,
    is_executable_file, is_process_alive, set_executable_permissions, strip_inherited_git_env,
    AuthMode, ExclusiveTempDir, OsCommandSpec, PathResolutionMode, PlatformTarget,
};
use turret_lib::{
    cancel_repo_operation, commands, dispatch_action_envelope_to_targets,
    focus_or_open_repo_in_state, handle_native_menu_event_to_targets, layout_load_in_dir,
    layout_save_in_dir, release_window_resources, ActionTargetWindow, AppState,
    OperationCancelStatus, ACTION_DISPATCH_EVENT,
};

/// 进程内同步测试串行锁（隔离进程级 `active_sync_operation_count()` 零泄漏断言；并发多窗用例内部仍通过多线程真正并发执行）
static WAVE_11C_SYNC_SERIAL_LOCK: Mutex<()> = Mutex::new(());

/// 构造多线程 Tokio 运行时（不使用 Tokio 宏）
fn build_multi_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("build multi-thread tokio runtime")
}

/// 纯标准库 SHA-256 十六进制摘要（仅用于诱饵 `bookmarks.json` 与文件内容比对）
fn compute_sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

/// 隔离诱饵书签文件只读摘要（仅保留存在性、字节数与 SHA-256 哈希，不输出原始内容）
#[derive(Debug, Clone, PartialEq, Eq)]
struct DecoyBookmarksDigest {
    exists: bool,
    byte_len: usize,
    sha256_hex: Option<String>,
}

fn digest_bookmarks_file(path: &Path) -> DecoyBookmarksDigest {
    match fs::read(path) {
        Ok(bytes) => {
            let byte_len = bytes.len();
            let sha256_hex = Some(compute_sha256_hex(&bytes));
            DecoyBookmarksDigest {
                exists: true,
                byte_len,
                sha256_hex,
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => DecoyBookmarksDigest {
            exists: false,
            byte_len: 0,
            sha256_hex: None,
        },
        Err(err) => panic!(
            "failed reading isolated decoy bookmarks digest at '{}': {err}",
            path.display()
        ),
    }
}

fn canonicalize_path_within_fixture(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut suffix = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        suffix.push(name.to_os_string());
        let Some(parent) = existing.parent() else {
            break;
        };
        existing = parent.to_path_buf();
    }
    let mut resolved = fs::canonicalize(&existing).unwrap_or(existing);
    for part in suffix.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

/// 全隔离应用数据夹具 + 独立诱饵 `bookmarks.json` 守卫 + 宿主 `~/.gitconfig` 只读哈希审计
struct IsolatedBAppDataFixture {
    _root_guard: ExclusiveTempDir,
    fixture_root: PathBuf,
    active_data_dir: PathBuf,
    decoy_data_dir: PathBuf,
    decoy_bookmarks_path: PathBuf,
    decoy_digest_before: DecoyBookmarksDigest,
    gitconfig_before: HostGitConfigAuditSnapshot,
}

impl IsolatedBAppDataFixture {
    fn new(label: &str) -> Self {
        let root_guard = ExclusiveTempDir::new_or_panic(&format!("turret-11c-b-{label}"));
        let fixture_root =
            fs::canonicalize(root_guard.path()).unwrap_or_else(|_| root_guard.path().to_path_buf());
        let active_data_dir = fixture_root.join("active-app-data");
        let decoy_data_dir = fixture_root.join("decoy-app-data");
        fs::create_dir_all(&active_data_dir).expect("create isolated active app-data dir");
        fs::create_dir_all(&decoy_data_dir).expect("create isolated decoy app-data dir");

        let decoy_bookmarks_path = decoy_data_dir.join("bookmarks.json");
        let decoy_payload = json!({
            "schemaVersion": 1,
            "folders": [{
                "id": "decoy-11c-folder",
                "name": format!("Decoy 11C Folder ({label})"),
                "parentId": null,
                "sortOrder": 0
            }],
            "bookmarks": [{
                "id": "decoy-11c-bm",
                "name": "Decoy Protected Repo",
                "worktreePath": "/decoy/nonexistent/turret-11c",
                "canonicalGitDirPath": "/decoy/nonexistent/turret-11c/.git",
                "folderId": "decoy-11c-folder",
                "sortOrder": 0,
                "addedAtMs": 1_720_000_000_000_u64,
                "summary": null
            }],
            "recents": []
        });
        let decoy_bytes =
            serde_json::to_vec_pretty(&decoy_payload).expect("serialize decoy bookmarks.json");
        fs::write(&decoy_bookmarks_path, &decoy_bytes)
            .expect("write isolated decoy bookmarks.json");
        let decoy_digest_before = digest_bookmarks_file(&decoy_bookmarks_path);
        assert!(decoy_digest_before.exists && decoy_digest_before.byte_len > 0);
        assert_ne!(
            canonicalize_path_within_fixture(&active_data_dir),
            canonicalize_path_within_fixture(&decoy_data_dir),
            "active and decoy app-data directories must remain disjoint"
        );

        let gitconfig_before =
            audit_host_gitconfig_readonly().expect("audit host ~/.gitconfig before test");

        Self {
            _root_guard: root_guard,
            fixture_root,
            active_data_dir,
            decoy_data_dir,
            decoy_bookmarks_path,
            decoy_digest_before,
            gitconfig_before,
        }
    }

    fn active_data_dir(&self) -> &Path {
        &self.active_data_dir
    }

    fn assert_state_confined(&self, state: &AppState) {
        let configured = state
            .repo_manager
            .configured_data_dir()
            .expect("test AppState must explicitly configure an isolated data_dir");
        let effective = state.repo_manager.data_dir();
        let configured_canon = canonicalize_path_within_fixture(&configured);
        let effective_canon = canonicalize_path_within_fixture(&effective);
        assert!(
            configured_canon.starts_with(&self.fixture_root)
                && effective_canon.starts_with(&self.fixture_root),
            "AppState data_dir escaped isolated fixture root '{}'",
            self.fixture_root.display()
        );
        assert!(
            configured_canon.starts_with(&self.active_data_dir)
                && effective_canon.starts_with(&self.active_data_dir),
            "AppState data_dir must remain inside active_data_dir '{}'",
            self.active_data_dir.display()
        );
        assert!(
            !effective_canon.starts_with(&self.decoy_data_dir),
            "AppState data_dir must never touch decoy_data_dir '{}'",
            self.decoy_data_dir.display()
        );
    }

    fn assert_isolated_unchanged(&self) {
        let digest_after = digest_bookmarks_file(&self.decoy_bookmarks_path);
        assert_eq!(
            digest_after, self.decoy_digest_before,
            "isolated decoy bookmarks.json must remain byte-for-byte unchanged"
        );

        let active_bookmarks = self.active_data_dir.join("bookmarks.json");
        if let Ok(meta) = fs::symlink_metadata(&active_bookmarks) {
            assert!(
                !meta.file_type().is_symlink(),
                "active bookmarks.json must not be a symlink"
            );
            let canon = canonicalize_path_within_fixture(&active_bookmarks);
            assert!(
                canon.starts_with(&self.active_data_dir) && canon.starts_with(&self.fixture_root),
                "active bookmarks.json '{}' escaped fixture root '{}'",
                canon.display(),
                self.fixture_root.display()
            );
        }

        let gitconfig_after =
            audit_host_gitconfig_readonly().expect("audit host ~/.gitconfig after test");
        assert_eq!(
            gitconfig_after, self.gitconfig_before,
            "host ~/.gitconfig must remain unchanged across b-track acceptance tests"
        );
    }
}

/// 剥离 Windows 扩展长度前缀 `\\?\` / `\\?\UNC\`
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc_rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc_rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// 构造隔离宿主全局/系统配置与 `HOME`/`XDG_CONFIG_HOME` 的环境变量列表
fn build_isolated_extra_envs(
    isolation_root: &Path,
    global_gitconfig: Option<&Path>,
) -> Vec<(OsString, OsString)> {
    let home_dir = isolation_root.join("iso-home");
    let xdg_dir = isolation_root.join("iso-xdg");
    let default_global = isolation_root.join("iso-global.gitconfig");
    let system_cfg = isolation_root.join("iso-system.gitconfig");

    fs::create_dir_all(&home_dir).expect("create isolated home");
    fs::create_dir_all(&xdg_dir).expect("create isolated xdg");
    if !default_global.exists() {
        fs::write(&default_global, b"").expect("create isolated global gitconfig");
    }
    if !system_cfg.exists() {
        fs::write(&system_cfg, b"").expect("create isolated system gitconfig");
    }

    let global_path = global_gitconfig.unwrap_or(&default_global);
    vec![
        (OsString::from("HOME"), home_dir.clone().into_os_string()),
        (OsString::from("USERPROFILE"), home_dir.into_os_string()),
        (OsString::from("XDG_CONFIG_HOME"), xdg_dir.into_os_string()),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            global_path.as_os_str().to_os_string(),
        ),
        (
            OsString::from("GIT_CONFIG_SYSTEM"),
            system_cfg.into_os_string(),
        ),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
    ]
}

/// 构造隔离 Git 命令（`readonly_probe == true` 时强制同时注入 `GIT_OPTIONAL_LOCKS=0` 与 `--no-optional-locks`）
fn build_isolated_git_cmd(
    cwd: &Path,
    isolation_root: &Path,
    args: &[&str],
    readonly_probe: bool,
) -> Command {
    let extra_envs = build_isolated_extra_envs(isolation_root, None);
    let env_state = EnvFixState::new();
    let template_spec = build_git_command_spec(
        current_platform(),
        None,
        &[],
        None,
        AuthMode::BackgroundNonInteractive,
        PathResolutionMode::BuiltinFastPaths,
    );
    let mut final_args = Vec::with_capacity(args.len() + usize::from(readonly_probe));
    if readonly_probe {
        final_args.push(OsString::from("--no-optional-locks"));
    }
    final_args.extend(args.iter().map(OsString::from));
    let os_spec = OsCommandSpec {
        program: OsString::from(default_git_program(current_platform())),
        args: final_args,
        cwd: Some(cwd.to_path_buf()),
        policy: template_spec.policy,
    };
    let mut cmd = build_std_command_os(&os_spec);
    strip_inherited_git_env(&mut cmd);
    cmd.env("PATH", env_state.merged_path_env());
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    if readonly_probe {
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
    } else {
        cmd.env("GIT_AUTHOR_NAME", "Turret Wave11C")
            .env("GIT_AUTHOR_EMAIL", "wave11c@turret.local")
            .env("GIT_COMMITTER_NAME", "Turret Wave11C")
            .env("GIT_COMMITTER_EMAIL", "wave11c@turret.local")
            .env("GIT_AUTHOR_DATE", "1720000000 +0000")
            .env("GIT_COMMITTER_DATE", "1720000000 +0000");
    }
    cmd
}

/// 执行只读 Git 探针（强制 `GIT_OPTIONAL_LOCKS=0`）并返回裁剪后的 stdout
fn run_readonly_git_probe(repo_dir: &Path, isolation_root: &Path, args: &[&str]) -> String {
    let output = build_isolated_git_cmd(repo_dir, isolation_root, args, true)
        .output()
        .unwrap_or_else(|err| panic!("failed spawning readonly git probe {args:?}: {err}"));
    assert!(
        output.status.success(),
        "readonly git probe {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        repo_dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// 只读探针检查指定引用是否存在（强制 `GIT_OPTIONAL_LOCKS=0`）
fn readonly_git_ref_exists(repo_dir: &Path, isolation_root: &Path, full_ref: &str) -> bool {
    build_isolated_git_cmd(
        repo_dir,
        isolation_root,
        &["show-ref", "--verify", "--quiet", full_ref],
        true,
    )
    .status()
    .expect("spawn readonly show-ref")
    .success()
}

/// 在隔离环境中执行夹具准备 Git 命令并断言成功
fn run_isolated_git_setup(cwd: &Path, isolation_root: &Path, args: &[&str]) -> String {
    let output = build_isolated_git_cmd(cwd, isolation_root, args, false)
        .output()
        .unwrap_or_else(|err| panic!("failed spawning isolated git {args:?}: {err}"));
    assert!(
        output.status.success(),
        "isolated git {args:?} failed in {}:\nstdout: {}\nstderr: {}",
        cwd.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// 为通过 `repo_init_in_state` 初始化的新仓库写入隔离本地身份与空 Hook 路径
fn configure_local_test_identity(repo_dir: &Path, isolation_root: &Path) {
    let hooks_dir = isolation_root.join("empty-hooks");
    fs::create_dir_all(&hooks_dir).expect("create empty hooks dir");
    let hooks_str = hooks_dir.to_string_lossy().into_owned();
    for (key, val) in [
        ("user.name", "Turret Wave11C"),
        ("user.email", "wave11c@turret.local"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
        ("core.autocrlf", "false"),
        ("core.hooksPath", hooks_str.as_str()),
    ] {
        run_isolated_git_setup(repo_dir, isolation_root, &["config", "--local", key, val]);
    }
}

/// 采集工作区非 `.git` 文件清单（验证零客户端私有文件侵入用户工作区）
fn collect_worktree_non_git_entries(repo_root: &Path) -> BTreeSet<String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for entry_res in fs::read_dir(dir).expect("read worktree directory") {
            let entry = entry_res.expect("read dir entry");
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            let rel = path
                .strip_prefix(base)
                .expect("strip worktree root")
                .to_string_lossy()
                .replace('\\', "/");
            let meta = fs::symlink_metadata(&path).expect("stat worktree entry");
            out.insert(rel);
            if meta.is_dir() {
                walk(base, &path, out);
            }
        }
    }
    let mut set = BTreeSet::new();
    walk(repo_root, repo_root, &mut set);
    set
}

/// 只读探针调用 `git diff-tree -r --no-commit-id --name-status -M [--root] -z` 提取提交变更真值
fn collect_diff_tree_ground_truth(
    repo_dir: &Path,
    isolation_root: &Path,
    commit_oid: &str,
    parent_oid: Option<&str>,
) -> BTreeMap<String, (FileChangeStatus, Option<String>)> {
    let mut args = vec![
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--name-status",
        "-M",
        "-z",
    ];
    if let Some(parent) = parent_oid {
        args.push(parent);
        args.push(commit_oid);
    } else {
        args.push("--root");
        args.push(commit_oid);
    }

    let out = build_isolated_git_cmd(repo_dir, isolation_root, &args, true)
        .output()
        .expect("spawn readonly git diff-tree");
    assert!(
        out.status.success(),
        "readonly git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let mut expected = BTreeMap::new();
    let mut parts = out.stdout.split(|&b| b == 0);
    while let Some(status_raw) = parts.next() {
        if status_raw.is_empty() {
            continue;
        }
        let status_code = std::str::from_utf8(status_raw).expect("valid utf8 status");
        let first = status_code.as_bytes()[0];
        match first {
            b'A' | b'M' | b'D' | b'T' => {
                let path_bytes = parts.next().expect("missing path in diff-tree output");
                let path = std::str::from_utf8(path_bytes)
                    .expect("valid utf8 path")
                    .to_string();
                let mapped = match first {
                    b'A' => FileChangeStatus::Added,
                    b'M' => FileChangeStatus::Modified,
                    b'D' => FileChangeStatus::Deleted,
                    b'T' => FileChangeStatus::TypeChanged,
                    _ => unreachable!(),
                };
                assert!(expected.insert(path, (mapped, None)).is_none());
            }
            b'R' | b'C' => {
                let old_bytes = parts.next().expect("missing old path");
                let new_bytes = parts.next().expect("missing new path");
                let old_path = std::str::from_utf8(old_bytes)
                    .expect("valid utf8 old path")
                    .to_string();
                let new_path = std::str::from_utf8(new_bytes)
                    .expect("valid utf8 new path")
                    .to_string();
                let mapped = if first == b'R' {
                    FileChangeStatus::Renamed
                } else {
                    FileChangeStatus::Copied
                };
                assert!(expected
                    .insert(new_path, (mapped, Some(old_path)))
                    .is_none());
            }
            other => panic!("unexpected diff-tree status '{status_code}' (0x{other:02x})"),
        }
    }
    expected
}

/// 统一校验 `SyncStreamFrame` 契约合法性、`operation_id` 归属、`seq` 严格递增与唯一互斥终态
fn assert_sync_stream_invariants(
    frames: &[SyncStreamFrame],
    expected_op_id: &str,
    expected_terminal: &str,
) {
    assert!(
        !frames.is_empty(),
        "sync stream for '{expected_op_id}' must emit at least one frame"
    );
    let mut prev_seq = 0u64;
    let mut terminal_count = 0usize;
    let mut observed_terminal = "";

    for (idx, frame) in frames.iter().enumerate() {
        validate_sync_stream_frame(frame)
            .unwrap_or_else(|err| panic!("invalid SyncStreamFrame at index {idx}: {err:?}"));
        let (op_id, seq, term_label) = match frame {
            SyncStreamFrame::Progress {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, None),
            SyncStreamFrame::AuthWaiting {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, None),
            SyncStreamFrame::Completed {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, Some("completed")),
            SyncStreamFrame::Failed {
                operation_id, seq, ..
            } => (operation_id.as_str(), *seq, Some("failed")),
            SyncStreamFrame::Cancelled { operation_id, seq } => {
                (operation_id.as_str(), *seq, Some("cancelled"))
            }
        };
        assert_eq!(
            op_id, expected_op_id,
            "SyncStreamFrame operation_id cross-talk detected: expected '{expected_op_id}', got '{op_id}'"
        );
        assert!(
            seq > prev_seq,
            "SyncStreamFrame seq must strictly increase: prev={prev_seq}, cur={seq}"
        );
        prev_seq = seq;
        if let Some(kind) = term_label {
            terminal_count += 1;
            observed_terminal = kind;
            assert_eq!(
                idx,
                frames.len() - 1,
                "terminal frame '{kind}' must be the final frame in stream"
            );
        }
    }

    assert_eq!(
        terminal_count, 1,
        "sync stream must emit strictly one terminal frame"
    );
    assert_eq!(
        observed_terminal, expected_terminal,
        "unexpected terminal frame kind for '{expected_op_id}'"
    );
}

/// 严格校验分支 Merge / Rebase 冲突响应（Codex §6.2 ⑤）：
/// 分支写命令冲突必须严格返回 `Err(AppErrorCode::RepoConflict)`（绝不再允许以 `Ok` 返回冲突），
/// 并在重扫后断言进入预期 `RepoOperationKind`、存在目标冲突路径且允许 Abort。
async fn assert_branch_op_entered_conflict(
    state: &AppState,
    repo_id: &str,
    result: Result<BranchOperationResponse, AppError>,
    expected_kind: RepoOperationKind,
    expected_conflict_path: &str,
    label: &str,
) -> RepoSnapshot {
    let err = match result {
        Ok(resp) => panic!(
            "{label}: branch conflict must strictly return Err(AppErrorCode::RepoConflict), never Ok({resp:?})"
        ),
        Err(err) => err,
    };
    assert_eq!(
        err.code,
        AppErrorCode::RepoConflict,
        "{label}: conflict error must have code RepoConflict, got {err:?}"
    );
    let snap = commands::repo_get_snapshot_in_state(state, repo_id.to_string())
        .await
        .expect("refresh snapshot after RepoConflict");
    assert_eq!(
        snap.operation_kind, expected_kind,
        "{label}: expected operation_kind={expected_kind:?}, got {:?}",
        snap.operation_kind
    );
    assert!(
        snap.conflict_count > 0,
        "{label}: conflict_count must be > 0"
    );
    assert!(
        snap.conflicted_paths
            .iter()
            .any(|p| p == expected_conflict_path),
        "{label}: conflicted_paths {:?} must include '{expected_conflict_path}'",
        snap.conflicted_paths
    );
    assert!(
        snap.allowed_actions.can_abort_operation,
        "{label}: conflicted state must expose can_abort_operation=true"
    );
    snap
}

/// 纯运行时跨平台解析本机 Python 3 路径（使用 `std::env::consts::OS` / `current_platform()`）
fn resolve_python3_for_test(env_state: &EnvFixState) -> PathBuf {
    let candidates: &[&str] = if std::env::consts::OS == "windows" {
        &["python3.exe", "python.exe", "python3", "python"]
    } else {
        &["python3", "python"]
    };
    let check_py3 = |program: &Path| -> bool {
        let Ok(out) = Command::new(program).arg("--version").output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        combined.contains("Python 3.")
    };
    for dir in std::env::split_paths(&env_state.merged_path_env()) {
        for name in candidates {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) && check_py3(&candidate) {
                return candidate;
            }
        }
    }
    for name in candidates {
        let candidate = PathBuf::from(name);
        if check_py3(&candidate) {
            return candidate;
        }
    }
    panic!("unable to locate python3 executable for wave_11c tests");
}

// ============================================================================
// 本地纯标准库 Basic-Auth Git Smart HTTP 服务器与可控 GIT_ASKPASS 替身
// ============================================================================

fn encode_base64_standard(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut idx = 0usize;
    while idx < input.len() {
        let b0 = input[idx];
        let b1 = if idx + 1 < input.len() {
            input[idx + 1]
        } else {
            0
        };
        let b2 = if idx + 2 < input.len() {
            input[idx + 2]
        } else {
            0
        };
        let triple = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if idx + 1 < input.len() {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if idx + 2 < input.len() {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        idx += 3;
    }
    out
}

struct LocalBasicAuthGitHttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalBasicAuthGitHttpServer {
    fn start(
        bare_dir: PathBuf,
        isolation_root: PathBuf,
        expected_user: &str,
        expected_pass: &str,
    ) -> Self {
        let listener =
            TcpListener::bind("127.0.0.1:0").expect("bind local basic-auth git http server");
        let addr = listener.local_addr().expect("resolve local server addr");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");

        let expected_auth = format!(
            "Basic {}",
            encode_base64_standard(format!("{expected_user}:{expected_pass}").as_bytes())
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                        handle_git_http_connection(
                            stream,
                            &bare_dir,
                            &isolation_root,
                            &expected_auth,
                        );
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn repo_url(&self) -> String {
        format!("http://{}/repo.git", self.addr)
    }
}

impl Drop for LocalBasicAuthGitHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_line(stream: &mut TcpStream, buf: &mut Vec<u8>) -> std::io::Result<Option<String>> {
    loop {
        if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
            let line = String::from_utf8_lossy(&buf[..pos]).into_owned();
            buf.drain(..pos + 2);
            return Ok(Some(line));
        }
        let mut chunk = [0u8; 1024];
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() > 256 * 1024 {
            return Err(std::io::Error::other("HTTP line too large"));
        }
    }
}

fn read_exact_buffered(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    len: usize,
) -> std::io::Result<Vec<u8>> {
    while buf.len() < len {
        let mut chunk = [0u8; 4096];
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(std::io::Error::new(
                ErrorKind::UnexpectedEof,
                "unexpected EOF while reading HTTP body",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(buf.drain(..len).collect())
}

fn handle_git_http_connection(
    mut stream: TcpStream,
    bare_dir: &Path,
    isolation_root: &Path,
    expected_auth: &str,
) {
    let mut buf = Vec::new();
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let mut chunk = [0u8; 2048];
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 64 * 1024 {
                    return;
                }
            }
        }
    };

    let header_bytes: Vec<u8> = buf.drain(..header_end + 4).collect();
    let header_text = String::from_utf8_lossy(&header_bytes[..header_end]);
    let mut lines = header_text.split("\r\n");
    let Some(request_line) = lines.next() else {
        return;
    };
    let mut req_parts = request_line.split_ascii_whitespace();
    let (Some(method), Some(target)) = (req_parts.next(), req_parts.next()) else {
        return;
    };

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let auth_ok = headers
        .get("authorization")
        .is_some_and(|val| val == expected_auth);
    if !auth_ok {
        let resp = "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"TurretWave11C\"\r\nContent-Type: text/plain\r\nContent-Length: 13\r\nConnection: close\r\n\r\nUnauthorized\n";
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        return;
    }

    if headers
        .get("expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
    {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        let mut decoded = Vec::new();
        loop {
            let Ok(Some(size_line)) = read_http_line(&mut stream, &mut buf) else {
                return;
            };
            let size_hex = size_line.split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(size_hex, 16) else {
                return;
            };
            if chunk_len == 0 {
                let _ = read_http_line(&mut stream, &mut buf);
                break;
            }
            let Ok(data) = read_exact_buffered(&mut stream, &mut buf, chunk_len) else {
                return;
            };
            decoded.extend_from_slice(&data);
            let _ = read_exact_buffered(&mut stream, &mut buf, 2);
        }
        decoded
    } else if let Some(len_str) = headers.get("content-length") {
        let Ok(len) = len_str.parse::<usize>() else {
            return;
        };
        let Ok(data) = read_exact_buffered(&mut stream, &mut buf, len) else {
            return;
        };
        data
    } else {
        Vec::new()
    };

    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let run_stateless_rpc =
        |subcmd: &str, advertise: bool, stdin_bytes: &[u8]| -> Option<Vec<u8>> {
            let extra_envs = build_isolated_extra_envs(isolation_root, None);
            let env_state = EnvFixState::new();
            let mut args = vec![OsString::from(subcmd), OsString::from("--stateless-rpc")];
            if advertise {
                args.push(OsString::from("--advertise-refs"));
            }
            args.push(strip_windows_verbatim_prefix(bare_dir).into_os_string());

            let template_spec = build_git_command_spec(
                current_platform(),
                None,
                &[],
                None,
                AuthMode::BackgroundNonInteractive,
                PathResolutionMode::BuiltinFastPaths,
            );
            let os_spec = OsCommandSpec {
                program: OsString::from(default_git_program(current_platform())),
                args,
                cwd: Some(bare_dir.to_path_buf()),
                policy: template_spec.policy,
            };
            let mut cmd = build_std_command_os(&os_spec);
            strip_inherited_git_env(&mut cmd);
            cmd.env("PATH", env_state.merged_path_env());
            for (k, v) in extra_envs {
                cmd.env(k, v);
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn().ok()?;
            if let Some(mut stdin) = child.stdin.take() {
                let owned_stdin = stdin_bytes.to_vec();
                let writer = thread::spawn(move || {
                    let _ = stdin.write_all(&owned_stdin);
                    let _ = stdin.flush();
                });
                let out = child.wait_with_output().ok()?;
                let _ = writer.join();
                return out.status.success().then_some(out.stdout);
            }
            let out = child.wait_with_output().ok()?;
            out.status.success().then_some(out.stdout)
        };

    if method == "GET" && path == "/repo.git/info/refs" {
        let service = query.split('&').find_map(|kv| kv.strip_prefix("service="));
        let subcmd = match service {
            Some("git-upload-pack") => "upload-pack",
            Some("git-receive-pack") => "receive-pack",
            _ => {
                let _ = stream.write_all(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\nConnection: close\r\n\r\nForbidden",
                );
                return;
            }
        };
        let service_name = service.expect("matched above");
        let Some(refs_out) = run_stateless_rpc(subcmd, true, &[]) else {
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError",
            );
            return;
        };
        let mut resp_body = format!(
            "{:04x}# service={service_name}\n0000",
            service_name.len() + 15
        )
        .into_bytes();
        resp_body.extend_from_slice(&refs_out);
        let resp_head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-{service_name}-advertisement\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            resp_body.len()
        );
        let _ = stream.write_all(resp_head.as_bytes());
        let _ = stream.write_all(&resp_body);
        let _ = stream.flush();
        return;
    }

    if method == "POST"
        && (path == "/repo.git/git-upload-pack" || path == "/repo.git/git-receive-pack")
    {
        let (service_name, subcmd) = if path.ends_with("git-upload-pack") {
            ("git-upload-pack", "upload-pack")
        } else {
            ("git-receive-pack", "receive-pack")
        };
        let Some(rpc_out) = run_stateless_rpc(subcmd, false, &body) else {
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError",
            );
            return;
        };
        let resp_head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-{service_name}-result\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            rpc_out.len()
        );
        let _ = stream.write_all(resp_head.as_bytes());
        let _ = stream.write_all(&rpc_out);
        let _ = stream.flush();
        return;
    }

    let _ = stream.write_all(
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found",
    );
    let _ = stream.flush();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AskpassMode {
    Allow,
    Deny,
    SilentWaitUncooperative,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AskpassPidMarker {
    wrapper_pid: u32,
    child_pid: u32,
    #[serde(default)]
    grandchild_pid: Option<u32>,
}

const ASKPASS_DOUBLE_PY: &str = r#"import json
import os
import signal
import subprocess
import sys
import time

if len(sys.argv) >= 2 and sys.argv[1] == "--role-grandchild":
    for sig_name in ("SIGTERM", "SIGINT"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                signal.signal(sig, signal.SIG_IGN)
            except (OSError, ValueError):
                pass
    time.sleep(45)
    sys.exit(0)

if len(sys.argv) >= 4 and sys.argv[1] == "--role-child":
    for sig_name in ("SIGTERM", "SIGINT"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                signal.signal(sig, signal.SIG_IGN)
            except (OSError, ValueError):
                pass
    wrapper_pid = int(sys.argv[2])
    marker_path = sys.argv[3]
    grand = subprocess.Popen(
        [sys.executable, os.path.abspath(__file__), "--role-grandchild"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    tmp_pid = marker_path + ".tmp"
    with open(tmp_pid, "w", encoding="utf-8") as f:
        json.dump(
            {
                "wrapperPid": wrapper_pid,
                "childPid": os.getpid(),
                "grandchildPid": grand.pid,
            },
            f,
        )
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp_pid, marker_path)
    time.sleep(45)
    sys.exit(0)

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "askpass_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as f:
    cfg = json.load(f)

mode = cfg["mode"]
prompt = sys.argv[1] if len(sys.argv) > 1 else "Credentials"
invoked_marker = cfg["invokedMarkerPath"]
pid_marker = cfg["pidMarkerPath"]

tmp_inv = invoked_marker + ".tmp"
with open(tmp_inv, "w", encoding="utf-8") as f:
    f.write(prompt + "\n")
    f.flush()
    os.fsync(f.fileno())
os.replace(tmp_inv, invoked_marker)

if mode == "allow":
    sys.stderr.write("[askpass] Waiting for credentials: " + prompt + "\n")
    sys.stderr.flush()
    if "username" in prompt.lower():
        sys.stdout.write(cfg["username"] + "\n")
    else:
        sys.stdout.write(cfg["password"] + "\n")
    sys.stdout.flush()
    sys.exit(0)

if mode == "deny":
    sys.stderr.write("[askpass] Waiting for credentials: " + prompt + "\n")
    sys.stderr.flush()
    sys.stderr.write("[askpass] Authentication denied by user\n")
    sys.stderr.flush()
    sys.exit(1)

if mode == "silent_wait_uncooperative":
    for sig_name in ("SIGTERM", "SIGINT"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                signal.signal(sig, signal.SIG_IGN)
            except (OSError, ValueError):
                pass
    subprocess.Popen(
        [
            sys.executable,
            os.path.abspath(__file__),
            "--role-child",
            str(os.getpid()),
            pid_marker,
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    time.sleep(45)
    sys.exit(1)

sys.exit(2)
"#;

struct AskpassTestDouble {
    _dir: ExclusiveTempDir,
    wrapper_path: PathBuf,
    invoked_marker_path: PathBuf,
    pid_marker_path: PathBuf,
}

impl AskpassTestDouble {
    fn create(mode: AskpassMode, username: &str, password: &str) -> Self {
        let dir = ExclusiveTempDir::new_or_panic("turret-11c-askpass");
        let env_state = EnvFixState::new();
        let python_bin = resolve_python3_for_test(&env_state);

        let py_script = dir.path().join("askpass.py");
        let cfg_path = dir.path().join("askpass_cfg.json");
        let invoked_marker_path = dir.path().join("invoked.marker");
        let pid_marker_path = dir.path().join("pid.marker");

        fs::write(&py_script, ASKPASS_DOUBLE_PY.as_bytes()).expect("write askpass.py");

        let mode_str = match mode {
            AskpassMode::Allow => "allow",
            AskpassMode::Deny => "deny",
            AskpassMode::SilentWaitUncooperative => "silent_wait_uncooperative",
        };
        let cfg = json!({
            "mode": mode_str,
            "username": username,
            "password": password,
            "invokedMarkerPath": strip_windows_verbatim_prefix(&invoked_marker_path)
                .to_string_lossy()
                .into_owned(),
            "pidMarkerPath": strip_windows_verbatim_prefix(&pid_marker_path)
                .to_string_lossy()
                .into_owned(),
        });
        fs::write(
            &cfg_path,
            serde_json::to_vec_pretty(&cfg).expect("serialize askpass cfg"),
        )
        .expect("write askpass_cfg.json");

        let wrapper_path = match current_platform() {
            PlatformTarget::Windows => {
                let p = dir.path().join("askpass.cmd");
                let py_str = strip_windows_verbatim_prefix(&python_bin)
                    .to_string_lossy()
                    .into_owned();
                let script_str = strip_windows_verbatim_prefix(&py_script)
                    .to_string_lossy()
                    .into_owned();
                let content = format!("@echo off\r\n\"{py_str}\" -u \"{script_str}\" %*\r\n");
                fs::write(&p, content.as_bytes()).expect("write askpass.cmd");
                p
            }
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let p = dir.path().join("askpass.sh");
                let py_str = python_bin.to_string_lossy().replace('\'', "'\"'\"'");
                let script_str = py_script.to_string_lossy().replace('\'', "'\"'\"'");
                let content = format!("#!/bin/sh\nexec '{py_str}' -u '{script_str}' \"$@\"\n");
                fs::write(&p, content.as_bytes()).expect("write askpass.sh");
                set_executable_permissions(&p).expect("chmod +x askpass.sh");
                p
            }
        };

        Self {
            _dir: dir,
            wrapper_path,
            invoked_marker_path,
            pid_marker_path,
        }
    }

    fn wrapper_os_string(&self) -> OsString {
        strip_windows_verbatim_prefix(&self.wrapper_path).into_os_string()
    }

    fn was_invoked(&self) -> bool {
        self.invoked_marker_path.exists()
    }

    fn read_pid_marker(&self) -> Option<AskpassPidMarker> {
        let bytes = fs::read(&self.pid_marker_path).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

// ============================================================================
// 全隔离伪 GPG 签名/验签替身（绝不触碰宿主 ~/.gnupg 或 ~/.ssh，跨平台可复现 b06 签名链路）
// ============================================================================

const ISOLATED_GPG_DOUBLE_PY: &str = r#"import hashlib
import json
import os
import sys

cfg_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "gpg_cfg.json")
with open(cfg_path, "r", encoding="utf-8") as f:
    cfg = json.load(f)

argv = sys.argv[1:]
with open(cfg["callsLogPath"], "a", encoding="utf-8") as log_f:
    log_f.write(json.dumps(argv) + "\n")
    log_f.flush()

status_fd = 2
i = 0
while i < len(argv):
    arg = argv[i]
    if arg.startswith("--status-fd="):
        try:
            status_fd = int(arg.split("=", 1)[1])
        except ValueError:
            status_fd = 2
    elif arg == "--status-fd" and i + 1 < len(argv):
        try:
            status_fd = int(argv[i + 1])
        except ValueError:
            status_fd = 2
        i += 1
    i += 1

def write_status(text):
    os.write(status_fd, text.encode("utf-8"))

payload = sys.stdin.buffer.read()
digest = hashlib.sha256(payload).hexdigest()
key_id = cfg["keyId"]
fingerprint = cfg["fingerprint"]

if "--verify" in argv:
    verify_idx = argv.index("--verify")
    sig_path = None
    for candidate in argv[verify_idx + 1:]:
        if candidate != "-" and not candidate.startswith("-"):
            sig_path = candidate
            break
    if sig_path is None or not os.path.isfile(sig_path):
        write_status(f"[GNUPG:] ERRSIG {key_id} 1 8 00 1720000000 9\n")
        sys.exit(1)
    with open(sig_path, "r", encoding="utf-8") as sf:
        sig_text = sf.read()
    if f"SHA256={digest}" in sig_text and f"KEY={key_id}" in sig_text:
        write_status(
            "[GNUPG:] NEWSIG\n"
            f"[GNUPG:] GOODSIG {key_id} Turret Test Signer <wave11c@turret.local>\n"
            f"[GNUPG:] VALIDSIG {fingerprint} 2024-07-03 1720000000 0 4 0 1 8 00 {fingerprint}\n"
            "[GNUPG:] TRUST_ULTIMATE 0 pgp\n"
        )
        sys.exit(0)
    write_status(f"[GNUPG:] BADSIG {key_id} Turret Test Signer <wave11c@turret.local>\n")
    sys.exit(1)

if cfg["mode"] == "deny":
    write_status("[GNUPG:] FAILURE sign 1\n")
    sys.stderr.write("gpg: signing failed: Operation cancelled by isolated test double\n")
    sys.stderr.flush()
    sys.exit(1)

sig_block = (
    "-----BEGIN PGP SIGNATURE-----\n"
    "\n"
    f"SHA256={digest}\n"
    f"KEY={key_id}\n"
    "-----END PGP SIGNATURE-----\n"
)
sys.stdout.write(sig_block)
sys.stdout.flush()
write_status(
    f"[GNUPG:] BEGIN_SIGNING H8\n[GNUPG:] SIG_CREATED D 1 8 00 1720000000 {fingerprint}\n"
)
sys.exit(0)
"#;

struct IsolatedGpgTestDouble {
    _dir: ExclusiveTempDir,
    wrapper_path: PathBuf,
    cfg_path: PathBuf,
    calls_log_path: PathBuf,
    key_id: String,
    fingerprint: String,
}

impl IsolatedGpgTestDouble {
    fn create(key_id: &str) -> Self {
        let dir = ExclusiveTempDir::new_or_panic("turret-11c-iso-gpg");
        let env_state = EnvFixState::new();
        let python_bin = resolve_python3_for_test(&env_state);

        let py_script = dir.path().join("iso_gpg.py");
        let cfg_path = dir.path().join("gpg_cfg.json");
        let calls_log_path = dir.path().join("gpg_calls.log");
        let fingerprint = "0123456789ABCDEF0123456789ABCDEF01234567".to_string();

        fs::write(&py_script, ISOLATED_GPG_DOUBLE_PY.as_bytes()).expect("write iso_gpg.py");

        let wrapper_path = match current_platform() {
            PlatformTarget::Windows => {
                let p = dir.path().join("iso_gpg.cmd");
                let py_str = strip_windows_verbatim_prefix(&python_bin)
                    .to_string_lossy()
                    .into_owned();
                let script_str = strip_windows_verbatim_prefix(&py_script)
                    .to_string_lossy()
                    .into_owned();
                let content = format!("@echo off\r\n\"{py_str}\" -u \"{script_str}\" %*\r\n");
                fs::write(&p, content.as_bytes()).expect("write iso_gpg.cmd");
                p
            }
            PlatformTarget::MacOs | PlatformTarget::Linux => {
                let p = dir.path().join("iso_gpg.sh");
                let py_str = python_bin.to_string_lossy().replace('\'', "'\"'\"'");
                let script_str = py_script.to_string_lossy().replace('\'', "'\"'\"'");
                let content = format!("#!/bin/sh\nexec '{py_str}' -u '{script_str}' \"$@\"\n");
                fs::write(&p, content.as_bytes()).expect("write iso_gpg.sh");
                set_executable_permissions(&p).expect("chmod +x iso_gpg.sh");
                p
            }
        };

        let instance = Self {
            _dir: dir,
            wrapper_path,
            cfg_path,
            calls_log_path,
            key_id: key_id.to_string(),
            fingerprint,
        };
        instance.set_mode("sign_and_verify");
        instance
    }

    fn set_mode(&self, mode: &str) {
        let cfg = json!({
            "mode": mode,
            "keyId": self.key_id,
            "fingerprint": self.fingerprint,
            "callsLogPath": strip_windows_verbatim_prefix(&self.calls_log_path)
                .to_string_lossy()
                .into_owned(),
        });
        fs::write(
            &self.cfg_path,
            serde_json::to_vec_pretty(&cfg).expect("serialize gpg cfg"),
        )
        .expect("write gpg_cfg.json");
    }

    fn git_program_path(&self) -> String {
        strip_windows_verbatim_prefix(&self.wrapper_path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    fn read_calls_log(&self) -> String {
        fs::read_to_string(&self.calls_log_path).unwrap_or_default()
    }
}

// ============================================================================
// b01：添加 / Init 成功与失败（无假书签）、书签与分组持久化、同仓聚焦与多仓/linked worktree 隔离、事件/选择/草稿不串仓
// 注：b01 的 Clone 界面子项明确登记为待 11D 接通 CloneDialog UI 后执行（底层 repo_clone 流式进度与取消已在 wave_11a b08 固化）。
// ============================================================================

#[test]
fn b01_bookmarks_init_multi_repo_worktree_and_isolation() {
    let app_data_fixture = IsolatedBAppDataFixture::new("b01");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let dual = DualCloneFixture::new("11c-b01");
    let init_tmp = ExclusiveTempDir::new_or_panic("turret-11c-b01-init");

    // 构造隶属于 clone_a 的真实 linked worktree
    let linked_wt_dir = dual.work_root().join("clone-a-linked-wt");
    let linked_wt_str = linked_wt_dir.to_string_lossy().into_owned();
    let wt_out = dual
        .git_command(
            CloneSide::CloneA,
            &["worktree", "add", "-b", "feat/11c-b01-wt", &linked_wt_str],
        )
        .output()
        .expect("spawn git worktree add");
    assert!(
        wt_out.status.success(),
        "git worktree add failed: {}",
        String::from_utf8_lossy(&wt_out.stderr)
    );
    assert!(linked_wt_dir.join(".git").is_file());

    let clone_a_files_before = collect_worktree_non_git_entries(dual.clone_a_path());
    let clone_b_files_before = collect_worktree_non_git_entries(dual.clone_b_path());

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 1. Init 成功（自定义默认分支）与失败（选项注入分支名 / 非法路径），失败绝不残留假书签或假句柄
        let init_ok_dir = init_tmp.path().join("init-ok-repo");
        let init_resp = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: init_ok_dir.to_string_lossy().into_owned(),
                default_branch: Some("trunk".to_string()),
                operation_id: "op-11c-b01-init-ok".to_string(),
            },
        )
        .await
        .expect("repo_init_in_state must succeed");
        assert_eq!(init_resp.default_branch, "trunk");
        assert_eq!(init_resp.snapshot.head_kind, HeadKind::Unborn);
        assert!(init_ok_dir.join(".git").exists());
        assert!(commands::repo_close_in_state(&state, init_resp.repo_id)
            .await
            .expect("close initialized repo"));

        let open_before_init_fail = state.repo_manager.list_open_repo_ids().len();
        let bad_init_err = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: init_tmp
                    .path()
                    .join("init-bad-branch")
                    .to_string_lossy()
                    .into_owned(),
                default_branch: Some("--evil-branch".to_string()),
                operation_id: "op-11c-b01-init-bad".to_string(),
            },
        )
        .await
        .expect_err("option-injection branch name in repo_init must fail");
        assert_eq!(bad_init_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            state.repo_manager.list_open_repo_ids().len(),
            open_before_init_fail
        );

        // 2. 书签添加失败（不存在目录 / 非 Git 目录）绝不落盘假书签
        let non_git_dir = init_tmp.path().join("plain-dir-not-git");
        fs::create_dir_all(&non_git_dir).expect("create plain non-git dir");
        for bad_path in [
            init_tmp.path().join("nonexistent-bookmark-dir"),
            non_git_dir,
        ] {
            let err = commands::bookmarks_mutate_in_state(
                &state,
                BookmarkMutationRequest::AddBookmark {
                    name: "Should Never Persist".to_string(),
                    worktree_path: bad_path.to_string_lossy().into_owned(),
                    folder_id: None,
                },
            )
            .await
            .expect_err("adding invalid or non-git bookmark must fail");
            assert_eq!(err.code, AppErrorCode::InvalidInput);
        }
        let after_bad_adds = commands::bookmarks_list_in_state(&state)
            .await
            .expect("list bookmarks after rejected adds");
        assert!(
            after_bad_adds.bookmarks.is_empty(),
            "failed bookmark additions must leave zero fake bookmarks"
        );

        // 3. 书签与分组创建、修改、重排并模拟进程重启持久化恢复
        let folder_snap = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::CreateFolder {
                name: "Platform Repos".to_string(),
                parent_id: None,
            },
        )
        .await
        .expect("create bookmark folder");
        let folder_id = folder_snap.folders[0].id.clone();

        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Alpha Clone".to_string(),
                worktree_path: dual.clone_a_path().to_string_lossy().into_owned(),
                folder_id: Some(folder_id.clone()),
            },
        )
        .await
        .expect("add clone_a bookmark");
        let after_b_add = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::AddBookmark {
                name: "Beta Clone".to_string(),
                worktree_path: dual.clone_b_path().to_string_lossy().into_owned(),
                folder_id: None,
            },
        )
        .await
        .expect("add clone_b bookmark");
        assert_eq!(after_b_add.bookmarks.len(), 2);

        let bm_a_id = after_b_add
            .bookmarks
            .iter()
            .find(|b| b.name == "Alpha Clone")
            .expect("find Alpha bookmark")
            .id
            .clone();
        let bm_b_id = after_b_add
            .bookmarks
            .iter()
            .find(|b| b.name == "Beta Clone")
            .expect("find Beta bookmark")
            .id
            .clone();

        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::RenameFolder {
                folder_id: folder_id.clone(),
                name: "Core Workspaces".to_string(),
            },
        )
        .await
        .expect("rename bookmark folder");
        let _ = commands::bookmarks_mutate_in_state(
            &state,
            BookmarkMutationRequest::Reorder {
                folder_ids: vec![folder_id.clone()],
                bookmark_ids: vec![bm_b_id.clone(), bm_a_id.clone()],
            },
        )
        .await
        .expect("reorder bookmarks");

        let restarted_state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&restarted_state);
        let reloaded = commands::bookmarks_list_in_state(&restarted_state)
            .await
            .expect("reload bookmarks after simulated restart");
        assert_eq!(reloaded.folders.len(), 1);
        assert_eq!(reloaded.folders[0].name, "Core Workspaces");
        assert_eq!(reloaded.bookmarks.len(), 2);
        assert_eq!(reloaded.bookmarks[0].id, bm_b_id);
        assert_eq!(reloaded.bookmarks[1].id, bm_a_id);

        // 4. 同仓聚焦（含 .git 与父折叠路径别名）、不同仓独立、linked worktree 及 .git 指针文件隔离
        let open_a = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11c-b01-a".to_string()),
                request_id: "req-11c-b01-a".to_string(),
            },
            None,
        )
        .await
        .expect("open clone_a");
        assert_eq!(open_a.outcome, WindowFocusOutcome::OpenedNew);

        for (idx, alias) in [
            dual.clone_a_path().join(".git"),
            dual.clone_a_path().join(".git").join(".."),
        ]
        .iter()
        .enumerate()
        {
            let focused = focus_or_open_repo_in_state(
                &state,
                WindowFocusRequest {
                    path: alias.to_string_lossy().into_owned(),
                    preferred_window_label: Some(format!("ignored-win-{idx}")),
                    request_id: format!("req-11c-b01-alias-{idx}"),
                },
                None,
            )
            .await
            .expect("same-repo alias must focus existing window");
            assert_eq!(focused.outcome, WindowFocusOutcome::FocusedExisting);
            assert_eq!(focused.window_label, open_a.window_label);
            assert_eq!(focused.repo_id, open_a.repo_id);
        }

        let open_b = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: dual.clone_b_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11c-b01-b".to_string()),
                request_id: "req-11c-b01-b".to_string(),
            },
            None,
        )
        .await
        .expect("open clone_b");
        assert_eq!(open_b.outcome, WindowFocusOutcome::OpenedNew);
        assert_ne!(open_b.repo_id, open_a.repo_id);
        assert_ne!(open_b.window_label, open_a.window_label);

        let open_wt = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: linked_wt_dir.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11c-b01-wt".to_string()),
                request_id: "req-11c-b01-wt".to_string(),
            },
            None,
        )
        .await
        .expect("open linked worktree");
        assert_eq!(open_wt.outcome, WindowFocusOutcome::OpenedNew);
        assert_ne!(open_wt.repo_id, open_a.repo_id);
        assert_ne!(open_wt.repo_id, open_b.repo_id);

        let wt_ptr_focus = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: linked_wt_dir.join(".git").to_string_lossy().into_owned(),
                preferred_window_label: Some("win-11c-b01-wt-dup".to_string()),
                request_id: "req-11c-b01-wt-ptr".to_string(),
            },
            None,
        )
        .await
        .expect("linked worktree .git pointer must focus linked worktree window");
        assert_eq!(wt_ptr_focus.outcome, WindowFocusOutcome::FocusedExisting);
        assert_eq!(wt_ptr_focus.repo_id, open_wt.repo_id);
        assert_eq!(wt_ptr_focus.window_label, open_wt.window_label);

        // 5. 事件、选择、快照与布局/草稿归属不串仓
        let mut sub_a = state
            .repo_manager
            .subscribe(&open_a.repo_id)
            .expect("subscribe repo_a");
        let sub_b = state
            .repo_manager
            .subscribe(&open_b.repo_id)
            .expect("subscribe repo_b");
        let b_ver_before = sub_b.borrow().state_version;

        // 分别为两个窗口同步独立菜单/选择代次上下文
        commands::action_dispatch_in_state(
            &state,
            format!(
                "menu.sync:{}",
                json!({
                    "windowLabel": "win-11c-b01-a",
                    "repoId": open_a.repo_id,
                    "selectionEpoch": 11,
                    "items": [{ "id": "repo.commit", "enabled": true }]
                })
            ),
            Some(open_a.repo_id.clone()),
            Some("win-11c-b01-a"),
            None,
        )
        .await
        .expect("sync menu context for win-a");
        commands::action_dispatch_in_state(
            &state,
            format!(
                "menu.sync:{}",
                json!({
                    "windowLabel": "win-11c-b01-b",
                    "repoId": open_b.repo_id,
                    "selectionEpoch": 22,
                    "items": [{ "id": "repo.commit", "enabled": false }]
                })
            ),
            Some(open_b.repo_id.clone()),
            Some("win-11c-b01-b"),
            None,
        )
        .await
        .expect("sync menu context for win-b");

        let windows = [
            ActionTargetWindow {
                label: "win-11c-b01-a".to_string(),
                focused: true,
            },
            ActionTargetWindow {
                label: "win-11c-b01-b".to_string(),
                focused: false,
            },
        ];
        let mut dispatched = Vec::new();
        let delivery = dispatch_action_envelope_to_targets(
            "repo.commit",
            None,
            &windows,
            |label, envelope| {
                dispatched.push((label.to_string(), envelope.clone()));
                Ok(())
            },
        )
        .expect("dispatch action to focused window a");
        assert_eq!(
            delivery.target_window_label.as_deref(),
            Some("win-11c-b01-a")
        );
        assert!(!delivery.used_broadcast_fallback);
        assert_eq!(dispatched.len(), 1);
        assert_eq!(dispatched[0].1.event_name, ACTION_DISPATCH_EVENT);
        assert_eq!(
            dispatched[0].1.repo_id.as_deref(),
            Some(open_a.repo_id.as_str())
        );
        assert_eq!(dispatched[0].1.payload.selection_epoch, Some(11));

        // 仅修改并暂存 repo_a 的文件，断言仅 repo_a 版本递增，repo_b 快照/版本完全不受影响
        fs::write(
            dual.clone_a_path().join("only_a.txt"),
            b"draft scoped to a\n",
        )
        .expect("write only_a.txt");
        let snap_a_refreshed = commands::repo_get_snapshot_in_state(&state, open_a.repo_id.clone())
            .await
            .expect("refresh repo_a snapshot");
        let staged_a = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: open_a.repo_id.clone(),
                paths: vec!["only_a.txt".to_string()],
                operation_id: "op-11c-b01-stage-a".to_string(),
                expected_state_version: snap_a_refreshed.state_version,
                expected_index_version: snap_a_refreshed.index_version,
            },
        )
        .await
        .expect("stage only_a.txt in repo_a");
        assert!(staged_a.allowed_actions.has_staged_changes);
        assert!(sub_a.borrow_and_update().state_version >= staged_a.state_version);
        assert_eq!(
            sub_b.borrow().state_version,
            b_ver_before,
            "mutating repo_a must not advance repo_b state_version"
        );
        let snap_b_check = commands::repo_get_snapshot_in_state(&state, open_b.repo_id.clone())
            .await
            .expect("snapshot repo_b");
        assert!(
            snap_b_check.files.is_empty(),
            "repo_b must remain completely clean without repo_a files"
        );

        // 验证两仓独立布局持久化隔离在应用数据区且不写工作区
        let mut layout_a = LayoutSnapshot::default_main();
        layout_a.repo_id = Some(open_a.repo_id.clone());
        layout_a.width = 1400;
        layout_a.working_copy_composer_ratio = 0.36;
        let mut layout_b = LayoutSnapshot::default_main();
        layout_b.repo_id = Some(open_b.repo_id.clone());
        layout_b.width = 1180;
        layout_b.working_copy_composer_ratio = 0.52;
        layout_save_in_dir(&app_data_dir, layout_a.clone()).expect("save layout_a");
        layout_save_in_dir(&app_data_dir, layout_b.clone()).expect("save layout_b");
        assert_eq!(
            layout_load_in_dir(
                &app_data_dir,
                Some(open_a.repo_id.clone()),
                WindowKind::Main
            )
            .expect("load layout_a"),
            layout_a
        );
        assert_eq!(
            layout_load_in_dir(
                &app_data_dir,
                Some(open_b.repo_id.clone()),
                WindowKind::Main
            )
            .expect("load layout_b"),
            layout_b
        );

        // 释放全部窗口资源
        assert_eq!(
            release_window_resources(&state, &open_a.window_label)
                .await
                .as_deref(),
            Some(open_a.repo_id.as_str())
        );
        assert!(state.repo_manager.get_handle(&open_b.repo_id).is_ok());
        assert!(state.repo_manager.get_handle(&open_wt.repo_id).is_ok());
        let _ = release_window_resources(&state, &open_b.window_label).await;
        let _ = release_window_resources(&state, &open_wt.window_label).await;
        assert!(state.repo_manager.list_open_repo_ids().is_empty());

        // 清理测试临时写入的 only_a.txt 后核对两仓零客户端私有文件污染
        fs::remove_file(dual.clone_a_path().join("only_a.txt")).expect("remove only_a.txt");
        assert_eq!(
            collect_worktree_non_git_entries(dual.clone_a_path()),
            clone_a_files_before
        );
        assert_eq!(
            collect_worktree_non_git_entries(dual.clone_b_path()),
            clone_b_files_before
        );
    });

    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// b02：多层分支名、标签、远端、领先/落后/分叉、单击浏览拒改 HEAD、Checkout 切换、Fetch 刷新引用与时间
// ============================================================================

#[test]
fn b02_refs_tree_nested_branches_tags_ahead_behind_browse_vs_checkout_and_fetch() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("b02");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-b02-probe");
    let dual = DualCloneFixture::new("11c-b02");

    // 构造多层分支名与轻量/附注标签
    for args in [
        &["branch", "feat/ui/sidebar/refs"][..],
        &["branch", "release/v1.1/rc1"][..],
        &["tag", "v1.1.0-light"][..],
        &["tag", "-a", "v1.1.0-ann", "-m", "annotated tag v1.1.0"][..],
    ] {
        let out = dual
            .git_command(CloneSide::CloneA, args)
            .output()
            .expect("spawn git ref setup");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        let snap_0 = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-11c-b02"),
            None,
        )
        .await
        .expect("open clone_a");
        let repo_id = snap_0.repo_id.clone();

        // 1. 领先状态（ahead=2, behind=0, diverged=false）
        let _ = dual.commit_in_a("ahead_1.txt", b"a1\n", "feat(a): ahead 1");
        let _ = dual.commit_in_a("ahead_2.txt", b"a2\n", "feat(a): ahead 2");
        let refs_ahead = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list_refs ahead");
        let main_ahead = refs_ahead
            .local_branches
            .iter()
            .find(|b| b.short_name == "main")
            .expect("local main");
        let ab_ahead = main_ahead.ahead_behind.expect("ahead_behind for ahead");
        assert_eq!(
            (ab_ahead.ahead, ab_ahead.behind, ab_ahead.diverged),
            (2, 0, false)
        );

        // 2. 分叉状态（远端推 1 笔 + Fetch -> ahead=2, behind=1, diverged=true）
        let remote_oid_1 = dual.commit_in_b("remote_1.txt", b"r1\n", "feat(b): remote 1");
        dual.push_b().expect("push clone_b remote 1");
        let snap_before_fetch1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("snapshot before fetch 1");
        let fetch_1 = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11c-b02-fetch-1".to_string(),
                expected_state_version: snap_before_fetch1.state_version,
            },
            |_| {},
        )
        .await
        .expect("fetch 1 must succeed");
        let first_fetch_ts = fetch_1
            .refs
            .last_fetch_timestamp_ms
            .expect("last_fetch_timestamp_ms after fetch 1");
        let main_div = fetch_1
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "main")
            .expect("local main after fetch 1");
        let ab_div = main_div.ahead_behind.expect("ahead_behind for diverged");
        let (truth_ahead, truth_behind) =
            dual.rev_list_ahead_behind(CloneSide::CloneA, "HEAD", "origin/main");
        assert_eq!((ab_div.ahead, ab_div.behind), (truth_ahead, truth_behind));
        assert_eq!((ab_div.ahead, ab_div.behind, ab_div.diverged), (2, 1, true));
        assert_eq!(
            fetch_1
                .refs
                .remote_branches
                .iter()
                .find(|r| r.short_name == "origin/main")
                .expect("origin/main")
                .target_oid,
            remote_oid_1
        );

        // 验证多层分支、远端分支与轻量/附注标签齐全
        assert!(fetch_1
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/ui/sidebar/refs"
                && b.full_name == "refs/heads/feat/ui/sidebar/refs"));
        assert!(fetch_1
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "release/v1.1/rc1"));
        assert!(fetch_1
            .refs
            .tags
            .iter()
            .any(|t| t.kind == RefKind::Tag && t.short_name == "v1.1.0-light"));
        assert!(fetch_1
            .refs
            .tags
            .iter()
            .any(|t| t.kind == RefKind::Tag && t.short_name == "v1.1.0-ann"));

        // 3. 落后状态验证（基于 origin/main 建追踪分支 track-behind，再由 clone_b 推进远端并 Fetch）
        let mut create_behind = dual.git_command(
            CloneSide::CloneA,
            &["branch", "--track", "track/behind", "origin/main"],
        );
        assert!(create_behind
            .status()
            .expect("create track/behind")
            .success());

        let remote_oid_2 = dual.commit_in_b("remote_2.txt", b"r2\n", "feat(b): remote 2");
        dual.push_b().expect("push clone_b remote 2");
        let mut create_remote_br =
            dual.git_command(CloneSide::CloneB, &["checkout", "-b", "feat/remote/new"]);
        assert!(create_remote_br
            .status()
            .expect("checkout feat/remote/new")
            .success());
        let _ = dual.commit_in_b("rnew.txt", b"rnew\n", "feat(b): remote new branch");
        let mut push_remote_br = dual.git_command(
            CloneSide::CloneB,
            &["push", "-u", "origin", "feat/remote/new"],
        );
        assert!(push_remote_br
            .status()
            .expect("push feat/remote/new")
            .success());

        let fetch_2 = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11c-b02-fetch-2".to_string(),
                expected_state_version: fetch_1.snapshot.state_version,
            },
            |_| {},
        )
        .await
        .expect("fetch 2 must succeed");
        let second_fetch_ts = fetch_2
            .refs
            .last_fetch_timestamp_ms
            .expect("last_fetch_timestamp_ms after fetch 2");
        assert!(
            second_fetch_ts >= first_fetch_ts,
            "last_fetch_timestamp_ms must not move backward"
        );
        assert!(fetch_2
            .refs
            .remote_branches
            .iter()
            .any(|r| r.short_name == "origin/feat/remote/new"));
        assert_eq!(
            fetch_2
                .refs
                .remote_branches
                .iter()
                .find(|r| r.short_name == "origin/main")
                .expect("origin/main updated")
                .target_oid,
            remote_oid_2
        );
        let behind_branch = fetch_2
            .refs
            .local_branches
            .iter()
            .find(|b| b.short_name == "track/behind")
            .expect("track/behind branch");
        let ab_behind = behind_branch
            .ahead_behind
            .expect("ahead_behind for pure behind branch");
        assert_eq!(
            (ab_behind.ahead, ab_behind.behind, ab_behind.diverged),
            (0, 1, false)
        );

        // 4. 单击浏览（BrowseHistory）严格拒绝修改 HEAD
        let head_oid_before_browse = run_readonly_git_probe(
            dual.clone_a_path(),
            probe_iso.path(),
            &["rev-parse", "HEAD"],
        );
        let head_sym_before_browse = run_readonly_git_probe(
            dual.clone_a_path(),
            probe_iso.path(),
            &["symbolic-ref", "HEAD"],
        );

        let browse_page = commands::repo_list_history_in_state(
            &state,
            CommitHistoryRequest {
                repo_id: repo_id.clone(),
                ref_name: Some("refs/heads/feat/ui/sidebar/refs".to_string()),
                cursor: None,
                limit: 10,
                request_id: "req-11c-b02-browse".to_string(),
            },
        )
        .await
        .expect("browse history of nested branch");
        assert!(!browse_page.entries.is_empty());
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "HEAD"]
            ),
            head_oid_before_browse
        );

        let browse_checkout_err = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "feat/ui/sidebar/refs".to_string(),
                intent: RefSelectionIntent::BrowseHistory,
                operation_id: "op-11c-b02-reject-browse".to_string(),
                expected_state_version: fetch_2.snapshot.state_version,
            },
        )
        .await
        .expect_err("CheckoutRefRequest with BrowseHistory intent must be rejected");
        assert_eq!(browse_checkout_err.code, AppErrorCode::InvalidInput);
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["symbolic-ref", "HEAD"]
            ),
            head_sym_before_browse,
            "BrowseHistory must never switch HEAD"
        );

        // 5. 明确 Checkout 切换多层分支并核对工作区脏标记变化
        let co_nested = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "feat/ui/sidebar/refs".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-11c-b02-checkout-nested".to_string(),
                expected_state_version: fetch_2.snapshot.state_version,
            },
        )
        .await
        .expect("explicit Checkout to nested branch must succeed");
        assert_eq!(
            co_nested.snapshot.head_branch.as_deref(),
            Some("feat/ui/sidebar/refs")
        );
        assert_eq!(
            co_nested.refs.head_ref.as_deref(),
            Some("refs/heads/feat/ui/sidebar/refs")
        );
        assert!(!co_nested.refs.dirty);
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["symbolic-ref", "HEAD"]
            ),
            "refs/heads/feat/ui/sidebar/refs"
        );

        // 制造脏文件并核对 refs.dirty=true
        let dirty_path = dual.clone_a_path().join("dirty_b02.txt");
        fs::write(&dirty_path, b"dirty marker\n").expect("write dirty_b02.txt");
        let dirty_refs = commands::repo_list_refs_in_state(
            &state,
            ListRefsRequest {
                repo_id: repo_id.clone(),
            },
        )
        .await
        .expect("list_refs with dirty worktree");
        assert!(dirty_refs.dirty);
        fs::remove_file(&dirty_path).expect("clean dirty_b02.txt");

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// b03：根提交、普通提交、合并提交与同时间戳历史按 ref 分页无重复/漏项，切换 Parent 验证详情与 Diff
// ============================================================================

#[test]
fn b03_history_pagination_root_normal_merge_same_timestamp_and_parent_switch() {
    let app_data_fixture = IsolatedBAppDataFixture::new("b03");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-b03-probe");
    let dual = DualCloneFixture::new("11c-b03");
    let root_oid = dual.head_oid(CloneSide::CloneA);

    // 1. 普通提交 + 3 条完全相同时间戳提交 + 重命名提交 + 双 Parent 合并提交
    let normal_oid = dual.commit_in_a("normal.txt", b"normal commit\n", "feat: normal commit");
    let same_ts = 1_728_000_000_i64;
    let same_ts_oids = [
        dual.commit_with_timestamp(
            CloneSide::CloneA,
            "ts_a.txt",
            b"same timestamp A\nshared line for rename detection\n",
            "chore: same timestamp #1",
            same_ts,
        ),
        dual.commit_with_timestamp(
            CloneSide::CloneA,
            "ts_b.txt",
            b"same timestamp B\n",
            "chore: same timestamp #2",
            same_ts,
        ),
        dual.commit_with_timestamp(
            CloneSide::CloneA,
            "ts_c.txt",
            b"same timestamp C\n",
            "chore: same timestamp #3",
            same_ts,
        ),
    ];

    let mv_out = dual
        .git_command(CloneSide::CloneA, &["mv", "ts_a.txt", "ts_a_moved.txt"])
        .output()
        .expect("git mv");
    assert!(mv_out.status.success());
    let rename_out = dual
        .git_command(CloneSide::CloneA, &["commit", "-m", "refactor: move ts_a"])
        .output()
        .expect("git commit rename");
    assert!(rename_out.status.success());
    let rename_oid = dual.head_oid(CloneSide::CloneA);
    let rename_parent_oid = same_ts_oids[2].clone();

    let (merge_oid, merge_parents) = dual.create_merge_commit_in_a(
        "feat/11c-b03-topic",
        "topic_side.txt",
        b"topic file line\n",
        "main_side.txt",
        b"main file line\n",
        "merge: integrate feat/11c-b03-topic",
    );
    assert_eq!(merge_parents.len(), 2);

    let expected_main_oids: Vec<String> = run_readonly_git_probe(
        dual.clone_a_path(),
        probe_iso.path(),
        &["rev-list", "refs/heads/main"],
    )
    .lines()
    .map(ToString::to_string)
    .collect();
    let expected_topic_oids: Vec<String> = run_readonly_git_probe(
        dual.clone_a_path(),
        probe_iso.path(),
        &["rev-list", "refs/heads/feat/11c-b03-topic"],
    )
    .lines()
    .map(ToString::to_string)
    .collect();

    let truth_p1 = collect_diff_tree_ground_truth(
        dual.clone_a_path(),
        probe_iso.path(),
        &merge_oid,
        Some(&merge_parents[0]),
    );
    let truth_p2 = collect_diff_tree_ground_truth(
        dual.clone_a_path(),
        probe_iso.path(),
        &merge_oid,
        Some(&merge_parents[1]),
    );
    let truth_root =
        collect_diff_tree_ground_truth(dual.clone_a_path(), probe_iso.path(), &root_oid, None);
    let truth_rename = collect_diff_tree_ground_truth(
        dual.clone_a_path(),
        probe_iso.path(),
        &rename_oid,
        Some(&rename_parent_oid),
    );
    assert_ne!(truth_p1, truth_p2);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-11c-b03"),
            None,
        )
        .await
        .expect("open clone_a for b03");
        let repo_id = snap.repo_id.clone();

        // 2. 按 refs/heads/main 小页长（limit=2）完整翻页，零重复零漏项
        let mut cursor = None;
        let mut main_entries = Vec::new();
        let mut seen_oids = HashSet::new();
        for page_no in 1..=32u32 {
            let page = commands::repo_list_history_in_state(
                &state,
                CommitHistoryRequest {
                    repo_id: repo_id.clone(),
                    ref_name: Some("refs/heads/main".to_string()),
                    cursor: cursor.clone(),
                    limit: 2,
                    request_id: format!("req-11c-b03-main-p{page_no}"),
                },
            )
            .await
            .expect("paginate main history");
            for entry in &page.entries {
                assert!(
                    seen_oids.insert(entry.oid.clone()),
                    "duplicate oid '{}' in history pagination",
                    entry.oid
                );
            }
            main_entries.extend(page.entries);
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            assert!(cursor.is_some());
        }
        assert_eq!(main_entries.len(), expected_main_oids.len());
        let observed_main_set: HashSet<&str> =
            main_entries.iter().map(|e| e.oid.as_str()).collect();
        for oid in &expected_main_oids {
            assert!(
                observed_main_set.contains(oid.as_str()),
                "missing commit '{oid}' in paginated main history"
            );
        }
        for ts_oid in &same_ts_oids {
            assert!(seen_oids.contains(ts_oid));
        }
        assert!(seen_oids.contains(&normal_oid));
        assert!(main_entries[0].is_head && main_entries[0].is_merge);
        let root_entry = main_entries
            .iter()
            .find(|e| e.oid == root_oid)
            .expect("root entry present");
        assert!(root_entry.is_root && root_entry.parent_oids.is_empty());

        // 按特性分支 ref 分页遍历，验证与 git rev-list 一致且不改 HEAD
        let mut topic_cursor = None;
        let mut topic_oids = Vec::new();
        for page_no in 1..=32u32 {
            let page = commands::repo_list_history_in_state(
                &state,
                CommitHistoryRequest {
                    repo_id: repo_id.clone(),
                    ref_name: Some("refs/heads/feat/11c-b03-topic".to_string()),
                    cursor: topic_cursor.clone(),
                    limit: 2,
                    request_id: format!("req-11c-b03-topic-p{page_no}"),
                },
            )
            .await
            .expect("paginate topic history");
            topic_oids.extend(page.entries.into_iter().map(|e| e.oid));
            if !page.has_more {
                break;
            }
            topic_cursor = page.next_cursor;
        }
        assert_eq!(topic_oids.len(), expected_topic_oids.len());
        let topic_unique: HashSet<&str> = topic_oids.iter().map(String::as_str).collect();
        assert_eq!(topic_unique.len(), expected_topic_oids.len());
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "HEAD"]
            ),
            merge_oid
        );

        // 3. 切换 Parent（Parent 1 / Parent 2）、重命名提交与根提交详情 + Commit Diff 精确对照
        type DetailCase<'a> = (
            &'a str,
            &'a str,
            Option<&'a str>,
            &'a BTreeMap<String, (FileChangeStatus, Option<String>)>,
        );
        let cases: [DetailCase<'_>; 4] = [
            ("merge-p1", &merge_oid, Some(&merge_parents[0]), &truth_p1),
            ("merge-p2", &merge_oid, Some(&merge_parents[1]), &truth_p2),
            (
                "rename",
                &rename_oid,
                Some(&rename_parent_oid),
                &truth_rename,
            ),
            ("root", &root_oid, None, &truth_root),
        ];

        for (label, target_oid, selected_parent, expected_truth) in cases {
            let detail = commands::repo_get_commit_detail_in_state(
                &state,
                CommitDetailRequest {
                    repo_id: repo_id.clone(),
                    commit_oid: target_oid.to_string(),
                    parent_oid: selected_parent.map(ToString::to_string),
                    request_id: format!("req-11c-b03-detail-{label}"),
                },
            )
            .await
            .unwrap_or_else(|err| panic!("commit detail '{label}' failed: {err}"));

            assert_eq!(detail.commit_oid, target_oid);
            assert_eq!(detail.selected_parent_oid.as_deref(), selected_parent);

            let mut actual_map = BTreeMap::new();
            for entry in &detail.files {
                assert!(
                    actual_map
                        .insert(
                            entry.repo_path.clone(),
                            (entry.status, entry.old_path.clone()),
                        )
                        .is_none(),
                    "duplicate file '{}' in commit detail '{label}'",
                    entry.repo_path
                );
            }
            assert_eq!(
                actual_map, *expected_truth,
                "commit detail '{label}' must match readonly git diff-tree truth"
            );

            for (idx, file) in detail.files.iter().enumerate() {
                let diff = commands::repo_get_diff_in_state(
                    &state,
                    DiffRequest {
                        repo_id: repo_id.clone(),
                        repo_path: file.repo_path.clone(),
                        basis: DiffBasis::Commit,
                        ignore_whitespace: false,
                        state_version: snap.state_version,
                        index_version: snap.index_version,
                        request_id: Some(format!("req-11c-b03-diff-{label}-{idx}")),
                        hunk_index: None,
                        chunk_index: None,
                        commit_oid: Some(target_oid.to_string()),
                        parent_oid: detail.selected_parent_oid.clone(),
                    },
                )
                .await
                .unwrap_or_else(|err| {
                    panic!(
                        "Commit diff for '{label}' file '{}' failed: {err}",
                        file.repo_path
                    )
                });
                assert_eq!(diff.basis, DiffBasis::Commit);
                assert_eq!(diff.commit_oid.as_deref(), Some(target_oid));
                assert_eq!(diff.parent_oid, detail.selected_parent_oid);
                if file.status == FileChangeStatus::Renamed {
                    assert_eq!(diff.old_path, file.old_path);
                    assert_eq!(diff.new_path.as_deref(), Some(file.repo_path.as_str()));
                } else {
                    assert_eq!(diff.kind, DiffKind::Text);
                    assert!(!diff.lines.is_empty());
                }
            }
        }

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// b04：Amend 仅改说明保持树、有暂存修正、父关系正确，根提交与合并提交边界
// ============================================================================

#[test]
fn b04_amend_message_only_with_staged_root_and_merge_boundaries() {
    let app_data_fixture = IsolatedBAppDataFixture::new("b04");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let root_tmp = ExclusiveTempDir::new_or_panic("turret-11c-b04-root");
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-b04-probe");
    let root_repo_dir = root_tmp.path().join("root-amend-repo");
    let dual = DualCloneFixture::new("11c-b04-dual");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 1. 根提交边界：仅改说明保持 Tree OID + 带新暂存修正均保持 is_root_commit=true & parent_oids=[]
        let init_resp = commands::repo_init_in_state(
            &state,
            InitRepoRequest {
                target_path: root_repo_dir.to_string_lossy().into_owned(),
                default_branch: Some("main".to_string()),
                operation_id: "op-11c-b04-init".to_string(),
            },
        )
        .await
        .expect("init root repo for b04");
        configure_local_test_identity(&root_repo_dir, root_tmp.path());

        fs::write(root_repo_dir.join("seed.txt"), b"root v1\n").expect("write seed.txt");
        let snap_r0 = commands::repo_get_snapshot_in_state(&state, init_resp.repo_id.clone())
            .await
            .expect("refresh root repo");
        let staged_r0 = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: init_resp.repo_id.clone(),
                paths: vec!["seed.txt".to_string()],
                operation_id: "op-11c-b04-stage-root".to_string(),
                expected_state_version: snap_r0.state_version,
                expected_index_version: snap_r0.index_version,
            },
        )
        .await
        .expect("stage seed.txt");
        let committed_r0 = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: init_resp.repo_id.clone(),
                subject: "feat: root initial".to_string(),
                body: "Root original body.".to_string(),
                amend: false,
                no_verify: false,
                operation_id: "op-11c-b04-commit-root".to_string(),
                expected_state_version: staged_r0.state_version,
                expected_index_version: staged_r0.index_version,
            },
        )
        .await
        .expect("create root commit");

        let root_tree_before = run_readonly_git_probe(
            &root_repo_dir,
            probe_iso.path(),
            &["rev-parse", "HEAD^{tree}"],
        );
        let root_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: init_resp.repo_id.clone(),
            },
        )
        .await
        .expect("get root amend baseline");
        assert!(root_base.is_root_commit);
        assert!(!root_base.is_merge_commit);
        assert!(root_base.parent_oids.is_empty());
        assert!(root_base.can_amend_message_only);

        // 1a. 根提交仅改说明 -> Tree OID 严格不变、仍无父提交
        let amended_root_msg = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: init_resp.repo_id.clone(),
                subject: "feat: root message amended".to_string(),
                body: "Root updated body.".to_string(),
                amend: true,
                no_verify: false,
                operation_id: "op-11c-b04-amend-root-msg".to_string(),
                expected_state_version: committed_r0.state_version,
                expected_index_version: committed_r0.index_version,
            },
        )
        .await
        .expect("message-only amend on root commit");
        assert_ne!(amended_root_msg.head_oid, committed_r0.head_oid);
        assert_eq!(
            run_readonly_git_probe(
                &root_repo_dir,
                probe_iso.path(),
                &["rev-parse", "HEAD^{tree}"]
            ),
            root_tree_before,
            "message-only amend on root commit must keep identical tree OID"
        );

        // 1b. 根提交带新暂存修正 -> Tree OID 变化、仍保持根提交（零父提交）
        fs::write(root_repo_dir.join("root_extra.txt"), b"added in amend\n")
            .expect("write root_extra.txt");
        let snap_r1 = commands::repo_get_snapshot_in_state(&state, init_resp.repo_id.clone())
            .await
            .expect("refresh root repo before staged amend");
        let staged_r1 = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: init_resp.repo_id.clone(),
                paths: vec!["root_extra.txt".to_string()],
                operation_id: "op-11c-b04-stage-root-extra".to_string(),
                expected_state_version: snap_r1.state_version,
                expected_index_version: snap_r1.index_version,
            },
        )
        .await
        .expect("stage root_extra.txt");
        let amended_root_staged = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: init_resp.repo_id.clone(),
                subject: "feat: root with staged file".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-11c-b04-amend-root-staged".to_string(),
                expected_state_version: staged_r1.state_version,
                expected_index_version: staged_r1.index_version,
            },
        )
        .await
        .expect("staged amend on root commit");
        assert_ne!(
            run_readonly_git_probe(
                &root_repo_dir,
                probe_iso.path(),
                &["rev-parse", "HEAD^{tree}"]
            ),
            root_tree_before
        );
        let after_root_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: init_resp.repo_id.clone(),
            },
        )
        .await
        .expect("re-read root amend baseline");
        assert!(after_root_base.is_root_commit && after_root_base.parent_oids.is_empty());
        assert!(amended_root_staged.files.is_empty());
        let _ = commands::repo_close_in_state(&state, init_resp.repo_id).await;

        // 2. 普通提交：仅改说明保持树 + 带暂存修正 + 父关系一致 + 已推送提示不封锁
        let dual_snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-11c-b04-dual"),
            None,
        )
        .await
        .expect("open dual clone_a");
        let dual_repo_id = dual_snap.repo_id.clone();

        let pushed_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_repo_id.clone(),
            },
        )
        .await
        .expect("pushed amend baseline");
        assert!(pushed_base.is_pushed_to_upstream);

        let parent_before_normal = dual.head_oid(CloneSide::CloneA);
        let normal_oid =
            dual.commit_in_a("normal_b04.txt", b"normal body\n", "feat: unpushed normal");
        let normal_tree_before = run_readonly_git_probe(
            dual.clone_a_path(),
            probe_iso.path(),
            &["rev-parse", "HEAD^{tree}"],
        );
        let snap_n0 = commands::repo_get_snapshot_in_state(&state, dual_repo_id.clone())
            .await
            .expect("refresh after normal commit");
        let n_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_repo_id.clone(),
            },
        )
        .await
        .expect("normal amend baseline");
        assert!(!n_base.is_pushed_to_upstream);
        assert_eq!(n_base.parent_oids, vec![parent_before_normal.clone()]);

        // 2a. 普通提交仅改说明保持树 OID 与原父提交
        let n_msg_amended = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: dual_repo_id.clone(),
                subject: "feat: unpushed normal (reworded)".to_string(),
                body: "Body preserved and updated.".to_string(),
                amend: true,
                no_verify: false,
                operation_id: "op-11c-b04-normal-msg-only".to_string(),
                expected_state_version: snap_n0.state_version,
                expected_index_version: snap_n0.index_version,
            },
        )
        .await
        .expect("message-only amend on normal commit");
        assert_ne!(n_msg_amended.head_oid.as_deref(), Some(normal_oid.as_str()));
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "HEAD^{tree}"]
            ),
            normal_tree_before
        );
        assert_eq!(
            dual.commit_parents(CloneSide::CloneA, "HEAD"),
            vec![parent_before_normal.clone()]
        );

        // 2b. 普通提交带暂存修正：Tree OID 更新，原父提交不变
        fs::write(
            dual.clone_a_path().join("amended_staged.txt"),
            b"staged amendment payload\n",
        )
        .expect("write amended_staged.txt");
        let snap_n1 = commands::repo_get_snapshot_in_state(&state, dual_repo_id.clone())
            .await
            .expect("refresh before staged normal amend");
        let staged_n1 = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: dual_repo_id.clone(),
                paths: vec!["amended_staged.txt".to_string()],
                operation_id: "op-11c-b04-stage-normal-amend".to_string(),
                expected_state_version: snap_n1.state_version,
                expected_index_version: snap_n1.index_version,
            },
        )
        .await
        .expect("stage amended_staged.txt");
        let n_staged_amended = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: dual_repo_id.clone(),
                subject: "feat: unpushed normal with staged fix".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-11c-b04-normal-staged".to_string(),
                expected_state_version: staged_n1.state_version,
                expected_index_version: staged_n1.index_version,
            },
        )
        .await
        .expect("staged amend on normal commit");
        assert_ne!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "HEAD^{tree}"]
            ),
            normal_tree_before
        );
        assert_eq!(
            dual.commit_parents(CloneSide::CloneA, "HEAD"),
            vec![parent_before_normal]
        );
        assert!(n_staged_amended.files.is_empty());

        // 3. 合并提交边界：仅改说明保持 Tree 与双父，带新暂存修正仍保留双父
        let (_merge_oid, merge_parents) = dual.create_merge_commit_in_a(
            "feat/11c-b04-merge",
            "b04_feat.txt",
            b"feat\n",
            "b04_main.txt",
            b"main\n",
            "merge: b04 original merge",
        );
        let merge_tree_before = run_readonly_git_probe(
            dual.clone_a_path(),
            probe_iso.path(),
            &["rev-parse", "HEAD^{tree}"],
        );
        let snap_m0 = commands::repo_get_snapshot_in_state(&state, dual_repo_id.clone())
            .await
            .expect("refresh after merge commit");
        let merge_base = commands::repo_get_amend_baseline_in_state(
            &state,
            AmendBaselineRequest {
                repo_id: dual_repo_id.clone(),
            },
        )
        .await
        .expect("merge amend baseline");
        assert!(merge_base.is_merge_commit);
        assert_eq!(merge_base.parent_oids, merge_parents);

        let m_msg_amended = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: dual_repo_id.clone(),
                subject: "merge: b04 amended merge subject".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-11c-b04-merge-msg-only".to_string(),
                expected_state_version: snap_m0.state_version,
                expected_index_version: snap_m0.index_version,
            },
        )
        .await
        .expect("message-only amend on merge commit");
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "HEAD^{tree}"]
            ),
            merge_tree_before
        );
        assert_eq!(
            dual.commit_parents(CloneSide::CloneA, "HEAD"),
            merge_parents
        );

        fs::write(
            dual.clone_a_path().join("merge_fixup.txt"),
            b"merge staged tweak\n",
        )
        .expect("write merge_fixup.txt");
        let snap_m1 = commands::repo_get_snapshot_in_state(&state, dual_repo_id.clone())
            .await
            .expect("refresh before merge staged amend");
        let staged_m1 = commands::repo_stage_paths_in_state(
            &state,
            StagePathsRequest {
                repo_id: dual_repo_id.clone(),
                paths: vec!["merge_fixup.txt".to_string()],
                operation_id: "op-11c-b04-stage-merge-fixup".to_string(),
                expected_state_version: snap_m1.state_version,
                expected_index_version: snap_m1.index_version,
            },
        )
        .await
        .expect("stage merge_fixup.txt");
        let _ = commands::repo_commit_in_state(
            &state,
            CommitRequest {
                repo_id: dual_repo_id.clone(),
                subject: "merge: b04 amended merge with staged fixup".to_string(),
                body: String::new(),
                amend: true,
                no_verify: false,
                operation_id: "op-11c-b04-merge-staged".to_string(),
                expected_state_version: staged_m1.state_version,
                expected_index_version: staged_m1.index_version,
            },
        )
        .await
        .expect("staged amend on merge commit");
        assert_ne!(
            m_msg_amended.head_oid,
            Some(dual.head_oid(CloneSide::CloneA))
        );
        assert_eq!(
            dual.commit_parents(CloneSide::CloneA, "HEAD"),
            merge_parents,
            "merge amend must preserve both parents"
        );
        // P1-16：校验多父合并提交带暂存修正后的完整树内容，确认双父文件与新增暂存修正全部完整落树
        let merge_tree_files: BTreeSet<String> = run_readonly_git_probe(
            dual.clone_a_path(),
            probe_iso.path(),
            &["ls-tree", "-r", "--name-only", "HEAD"],
        )
        .lines()
        .map(ToString::to_string)
        .collect();
        for expected_file in ["b04_main.txt", "b04_feat.txt", "merge_fixup.txt"] {
            assert!(
                merge_tree_files.contains(expected_file),
                "amended merge commit tree must contain '{expected_file}', got {merge_tree_files:?}"
            );
        }
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["show", "HEAD:b04_main.txt"]
            ),
            "main"
        );
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["show", "HEAD:b04_feat.txt"]
            ),
            "feat"
        );
        assert_eq!(
            run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["show", "HEAD:merge_fixup.txt"]
            ),
            "merge staged tweak"
        );

        let _ = commands::repo_close_in_state(&state, dual_repo_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// b05：Fetch（含普通 Fetch 与 --prune 绝不误删本地独有标签）、Pull Merge / Pull --rebase、
//      普通 Push、无上游 Publish、非快进拒推（远端 OID 不变且无强推）、冲突后 Continue / Abort 恢复
// ============================================================================

#[test]
fn b05_sync_fetch_preserve_local_tags_pull_merge_rebase_push_publish_nff_and_conflict_recovery() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("b05");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-b05-probe");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // --- 1. Fetch（普通 Fetch 与 --prune 均绝不误删本地独有轻量/附注标签，且不改工作区/HEAD） ---
        {
            let dual = DualCloneFixture::new("11c-b05-fetch-tags");
            for args in [
                &["tag", "local-only-light"][..],
                &["tag", "-a", "local-only-ann", "-m", "keep local tag"][..],
            ] {
                assert!(dual
                    .git_command(CloneSide::CloneA, args)
                    .status()
                    .expect("create local-only tag")
                    .success());
            }
            let local_light_oid = run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "refs/tags/local-only-light"],
            );
            let local_ann_oid = run_readonly_git_probe(
                dual.clone_a_path(),
                probe_iso.path(),
                &["rev-parse", "refs/tags/local-only-ann"],
            );

            // 远端推送新分支与远端标签
            let mut b_ephem =
                dual.git_command(CloneSide::CloneB, &["checkout", "-b", "feat/b05-ephem"]);
            assert!(b_ephem.status().expect("checkout ephem").success());
            let _ = dual.commit_in_b("ephem.txt", b"ephem\n", "feat(b): ephem");
            assert!(dual
                .git_command(
                    CloneSide::CloneB,
                    &["push", "-u", "origin", "feat/b05-ephem"]
                )
                .status()
                .expect("push ephem")
                .success());
            assert!(dual
                .git_command(CloneSide::CloneB, &["tag", "remote-only-tag"])
                .status()
                .expect("create remote tag")
                .success());
            assert!(dual
                .git_command(CloneSide::CloneB, &["push", "origin", "remote-only-tag"])
                .status()
                .expect("push remote tag")
                .success());

            let dirty_file = dual.clone_a_path().join("README.md");
            let dirty_bytes = b"# Keep unstaged change intact during fetch\n";
            fs::write(&dirty_file, dirty_bytes).expect("write dirty README");

            let snap_0 = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b05-fetch"),
                None,
            )
            .await
            .expect("open clone_a for fetch");
            let repo_id = snap_0.repo_id.clone();
            let head_before = snap_0.head_oid.clone().expect("head_oid before fetch");

            let frames_1 = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let f1_sink = Arc::clone(&frames_1);
            let fetch_1 = commands::repo_fetch_with_sink_in_state(
                &state,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-fetch-normal".to_string(),
                    expected_state_version: snap_0.state_version,
                },
                move |f| f1_sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
            )
            .await
            .expect("normal fetch must succeed");
            assert_sync_stream_invariants(
                &frames_1.lock().unwrap_or_else(|e| e.into_inner()),
                "op-11c-b05-fetch-normal",
                "completed",
            );
            assert_eq!(
                fetch_1.snapshot.head_oid.as_deref(),
                Some(head_before.as_str())
            );
            assert_eq!(fs::read(&dirty_file).expect("read dirty file"), dirty_bytes);
            assert!(fetch_1
                .refs
                .tags
                .iter()
                .any(|t| t.short_name == "local-only-light"));
            assert!(fetch_1
                .refs
                .tags
                .iter()
                .any(|t| t.short_name == "local-only-ann"));
            assert!(fetch_1
                .refs
                .remote_branches
                .iter()
                .any(|r| r.short_name == "origin/feat/b05-ephem"));

            // 删除远端临时分支后执行 prune=true Fetch：清理远端过期分支，但绝不误删本地独有标签
            assert!(dual
                .git_command(
                    CloneSide::CloneB,
                    &["push", "origin", "--delete", "feat/b05-ephem"],
                )
                .status()
                .expect("delete remote ephem")
                .success());
            let fetch_prune = commands::repo_fetch_with_sink_in_state(
                &state,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: true,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-11c-b05-fetch-prune".to_string(),
                    expected_state_version: fetch_1.snapshot.state_version,
                },
                |_| {},
            )
            .await
            .expect("fetch --prune must succeed");
            assert!(!fetch_prune
                .refs
                .remote_branches
                .iter()
                .any(|r| r.short_name == "origin/feat/b05-ephem"));
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "refs/tags/local-only-light"]
                ),
                local_light_oid,
                "fetch --prune must never delete local-only lightweight tag"
            );
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "refs/tags/local-only-ann"]
                ),
                local_ann_oid,
                "fetch --prune must never delete local-only annotated tag"
            );
            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 2. Pull Merge 干净合入 & Pull --rebase 干净变基 ---
        {
            let dual_m = DualCloneFixture::new("11c-b05-pull-merge");
            let _ = dual_m.setup_ahead_behind(1, 1);
            let snap_m = commands::repo_open_in_state(
                &state,
                dual_m.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b05-pm"),
                None,
            )
            .await
            .expect("open pull-merge repo");
            let resp_m = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: snap_m.repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-pull-merge".to_string(),
                    expected_state_version: snap_m.state_version,
                },
                |_| {},
            )
            .await
            .expect("clean pull merge must succeed");
            assert!(!resp_m.has_conflicts);
            assert_eq!(dual_m.commit_parents(CloneSide::CloneA, "HEAD").len(), 2);
            let _ = commands::repo_close_in_state(&state, snap_m.repo_id).await;

            let dual_r = DualCloneFixture::new("11c-b05-pull-rebase");
            let setup_r = dual_r.setup_ahead_behind(1, 1);
            let snap_r = commands::repo_open_in_state(
                &state,
                dual_r.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b05-pr"),
                None,
            )
            .await
            .expect("open pull-rebase repo");
            let resp_r = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: snap_r.repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Rebase,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-pull-rebase".to_string(),
                    expected_state_version: snap_r.state_version,
                },
                |_| {},
            )
            .await
            .expect("clean pull --rebase must succeed");
            assert!(!resp_r.has_conflicts);
            assert_eq!(
                dual_r.commit_parents(CloneSide::CloneA, "HEAD"),
                vec![setup_r.b_commits[0].clone()]
            );
            let _ = commands::repo_close_in_state(&state, snap_r.repo_id).await;
        }

        // --- 3. 普通 Push、无上游 Publish 与非快进拒推（远端 OID 不变且无强推） ---
        {
            let dual = DualCloneFixture::new("11c-b05-push");
            let snap_0 = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b05-push"),
                None,
            )
            .await
            .expect("open push repo");
            let repo_id = snap_0.repo_id.clone();

            let oid_1 = dual.commit_in_a("p1.txt", b"push 1\n", "feat(a): normal push");
            let snap_1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before normal push");
            let push_ok = commands::repo_push_with_sink_in_state(
                &state,
                PushRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    set_upstream: false,
                    publish: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-push-ok".to_string(),
                    expected_state_version: snap_1.state_version,
                },
                |_| {},
            )
            .await
            .expect("normal push must succeed");
            assert!(!push_ok.rejected_non_fast_forward);
            assert_eq!(
                dual.remote().ref_oid("refs/heads/main").as_deref(),
                Some(oid_1.as_str())
            );

            // 无上游分支 Publish
            assert!(dual
                .git_command(CloneSide::CloneA, &["checkout", "-b", "feat/b05-publish"])
                .status()
                .expect("checkout publish branch")
                .success());
            let pub_oid = dual.commit_in_a("pub.txt", b"publish\n", "feat(a): publish branch");
            let snap_pub = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before publish");
            let pub_resp = commands::repo_push_with_sink_in_state(
                &state,
                PushRequest {
                    repo_id: repo_id.clone(),
                    remote_name: None,
                    branch_name: None,
                    set_upstream: true,
                    publish: true,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-publish".to_string(),
                    expected_state_version: snap_pub.state_version,
                },
                |_| {},
            )
            .await
            .expect("publish without upstream must succeed");
            assert_eq!(
                dual.remote()
                    .ref_oid("refs/heads/feat/b05-publish")
                    .as_deref(),
                Some(pub_oid.as_str())
            );
            assert_eq!(
                pub_resp
                    .refs
                    .local_branches
                    .iter()
                    .find(|b| b.short_name == "feat/b05-publish")
                    .expect("published branch in refs")
                    .upstream_full_name
                    .as_deref(),
                Some("refs/remotes/origin/feat/b05-publish")
            );

            // 非快进拒推：远端 OID 严格不变、无强推
            assert!(dual
                .git_command(CloneSide::CloneA, &["checkout", "main"])
                .status()
                .expect("checkout main")
                .success());
            dual.fetch_b();
            assert!(dual
                .git_command(CloneSide::CloneB, &["reset", "--hard", "origin/main"])
                .status()
                .expect("sync clone_b")
                .success());
            let remote_tip = dual.commit_in_b("r_win.txt", b"remote tip\n", "feat(b): ahead");
            dual.push_b().expect("push clone_b ahead");
            let _ = dual.commit_in_a("l_div.txt", b"local div\n", "feat(a): diverged");
            let snap_nff = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before nff push");

            let nff_resp = commands::repo_push_with_sink_in_state(
                &state,
                PushRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    set_upstream: false,
                    publish: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-nff".to_string(),
                    expected_state_version: snap_nff.state_version,
                },
                |_| {},
            )
            .await
            .expect("non-fast-forward push must return structured response");
            assert!(nff_resp.rejected_non_fast_forward);
            assert!(!nff_resp.diagnostic_output.trim().is_empty());
            assert_eq!(
                dual.remote().ref_oid("refs/heads/main").as_deref(),
                Some(remote_tip.as_str()),
                "non-fast-forward rejection must leave remote OID intact without force push"
            );
            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 4. Pull Merge & Pull --rebase 冲突后 Abort 与 Continue 完整恢复 ---
        {
            let dual_mc = DualCloneFixture::new("11c-b05-merge-conflict");
            let conflict = dual_mc.setup_diverged_conflict("shared_merge.txt");
            let snap = commands::repo_open_in_state(
                &state,
                dual_mc.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b05-mc"),
                None,
            )
            .await
            .expect("open merge conflict repo");
            let repo_id = snap.repo_id.clone();
            let handle = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("handle merge conflict");

            let c1 = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-mc-1".to_string(),
                    expected_state_version: snap.state_version,
                },
                |_| {},
            )
            .await
            .expect("conflicted merge pull");
            assert!(c1.has_conflicts);
            assert_eq!(c1.snapshot.operation_kind, RepoOperationKind::Merging);

            let aborted = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-11c-b05-mc-abort")
                    .with_expected_versions(
                        Some(c1.snapshot.state_version),
                        Some(c1.snapshot.index_version),
                    ),
                None,
            )
            .await
            .expect("abort merge conflict");
            assert_eq!(aborted.operation_kind, RepoOperationKind::None);
            assert_eq!(
                aborted.head_oid.as_deref(),
                Some(conflict.local_a_oid.as_str())
            );

            let c2 = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Merge,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-mc-2".to_string(),
                    expected_state_version: aborted.state_version,
                },
                |_| {},
            )
            .await
            .expect("second conflicted merge pull");
            assert!(c2.has_conflicts);
            fs::write(
                dual_mc.clone_a_path().join("shared_merge.txt"),
                b"header\nresolved merge\nfooter\n",
            )
            .expect("resolve merge file");
            let staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: repo_id.clone(),
                    paths: vec!["shared_merge.txt".to_string()],
                    operation_id: "op-11c-b05-mc-stage".to_string(),
                    expected_state_version: c2.snapshot.state_version,
                    expected_index_version: c2.snapshot.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved merge file");
            let continued = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-11c-b05-mc-cont")
                    .with_expected_versions(Some(staged.state_version), Some(staged.index_version)),
                None,
            )
            .await
            .expect("continue merge conflict");
            assert_eq!(continued.operation_kind, RepoOperationKind::None);
            assert_eq!(dual_mc.commit_parents(CloneSide::CloneA, "HEAD").len(), 2);
            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        {
            let dual_rc = DualCloneFixture::new("11c-b05-rebase-conflict");
            let conflict = dual_rc.setup_diverged_conflict("shared_rebase.txt");
            let snap = commands::repo_open_in_state(
                &state,
                dual_rc.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b05-rc"),
                None,
            )
            .await
            .expect("open rebase conflict repo");
            let repo_id = snap.repo_id.clone();
            let handle = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("handle rebase conflict");

            let r1 = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Rebase,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-rc-1".to_string(),
                    expected_state_version: snap.state_version,
                },
                |_| {},
            )
            .await
            .expect("conflicted rebase pull");
            assert!(r1.has_conflicts);
            assert_eq!(r1.snapshot.operation_kind, RepoOperationKind::Rebasing);

            let aborted = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-11c-b05-rc-abort")
                    .with_expected_versions(
                        Some(r1.snapshot.state_version),
                        Some(r1.snapshot.index_version),
                    ),
                None,
            )
            .await
            .expect("abort rebase conflict");
            assert_eq!(aborted.operation_kind, RepoOperationKind::None);
            assert_eq!(
                aborted.head_oid.as_deref(),
                Some(conflict.local_a_oid.as_str())
            );

            let r2 = commands::repo_pull_with_sink_in_state(
                &state,
                PullRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    strategy: PullStrategy::Rebase,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b05-rc-2".to_string(),
                    expected_state_version: aborted.state_version,
                },
                |_| {},
            )
            .await
            .expect("second conflicted rebase pull");
            assert!(r2.has_conflicts);
            fs::write(
                dual_rc.clone_a_path().join("shared_rebase.txt"),
                b"header\nresolved rebase\nfooter\n",
            )
            .expect("resolve rebase file");
            let staged = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: repo_id.clone(),
                    paths: vec!["shared_rebase.txt".to_string()],
                    operation_id: "op-11c-b05-rc-stage".to_string(),
                    expected_state_version: r2.snapshot.state_version,
                    expected_index_version: r2.snapshot.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved rebase file");
            let continued = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-11c-b05-rc-cont")
                    .with_expected_versions(Some(staged.state_version), Some(staged.index_version)),
                None,
            )
            .await
            .expect("continue rebase conflict");
            assert_eq!(continued.operation_kind, RepoOperationKind::None);
            assert_eq!(
                dual_rc.commit_parents(CloneSide::CloneA, "HEAD"),
                vec![conflict.remote_b_oid]
            );
            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// b06：可控 GIT_ASKPASS 认证允许、拒绝、取消后无残留进程与清晰输出，本地 Hook 拒绝，不污染用户配置
// ============================================================================

#[test]
fn b06_auth_askpass_allow_deny_cancel_local_hooks_and_zero_config_pollution() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("b06");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        const AUTH_USER: &str = "turret-11c-user";
        const AUTH_PASS: &str = "turret-11c-secret-pass-7319";

        let bare = BareRemoteFixture::new("11c-b06-auth");
        let isolated_cfg = IsolatedGitConfigFixture::new("11c-b06-cfg");
        let global_cfg_before = isolated_cfg.global_config_bytes();

        let work_guard = ExclusiveTempDir::new_or_panic("turret-11c-b06-work");
        let seed_dir = work_guard.path().join("seed");
        let client_dir = work_guard.path().join("client");
        fs::create_dir_all(&seed_dir).expect("create seed dir");

        run_isolated_git_setup(&seed_dir, work_guard.path(), &["init", "-b", "main"]);
        configure_local_test_identity(&seed_dir, work_guard.path());
        fs::write(seed_dir.join("seed.txt"), b"v1\n").expect("write seed v1");
        run_isolated_git_setup(&seed_dir, work_guard.path(), &["add", "seed.txt"]);
        run_isolated_git_setup(&seed_dir, work_guard.path(), &["commit", "-m", "init v1"]);
        let bare_url = bare.file_url();
        run_isolated_git_setup(
            &seed_dir,
            work_guard.path(),
            &["remote", "add", "origin", &bare_url],
        );
        run_isolated_git_setup(
            &seed_dir,
            work_guard.path(),
            &["push", "-u", "origin", "main"],
        );

        let http_server = LocalBasicAuthGitHttpServer::start(
            bare.path().to_path_buf(),
            work_guard.path().to_path_buf(),
            AUTH_USER,
            AUTH_PASS,
        );
        let http_url = http_server.repo_url();

        let client_str = strip_windows_verbatim_prefix(&client_dir)
            .to_string_lossy()
            .into_owned();
        run_isolated_git_setup(
            work_guard.path(),
            work_guard.path(),
            &["clone", &bare_url, &client_str],
        );
        configure_local_test_identity(&client_dir, work_guard.path());
        run_isolated_git_setup(
            &client_dir,
            work_guard.path(),
            &["remote", "set-url", "origin", &http_url],
        );
        run_isolated_git_setup(
            &client_dir,
            work_guard.path(),
            &["config", "--local", "credential.helper", ""],
        );

        // 远端新增一笔提交待拉取
        fs::write(seed_dir.join("seed.txt"), b"v2-auth\n").expect("write seed v2");
        run_isolated_git_setup(&seed_dir, work_guard.path(), &["add", "seed.txt"]);
        run_isolated_git_setup(
            &seed_dir,
            work_guard.path(),
            &["commit", "-m", "feat: remote v2"],
        );
        run_isolated_git_setup(&seed_dir, work_guard.path(), &["push", "origin", "main"]);
        let expected_v2_oid = bare
            .ref_oid("refs/heads/main")
            .expect("bare main v2 OID must exist");

        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap_0 = commands::repo_open_in_state(
            &state,
            client_dir.to_string_lossy().into_owned(),
            Some("win-11c-b06"),
            None,
        )
        .await
        .expect("open http client repo");
        let repo_id = snap_0.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for b06");

        // 1. NonInteractive 阻断认证交互
        {
            let allow_double = AskpassTestDouble::create(AskpassMode::Allow, AUTH_USER, AUTH_PASS);
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                allow_double.wrapper_os_string(),
            ));
            let err = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-11c-b06-noninteractive".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                |_| {},
                &envs,
                None,
            )
            .await
            .expect_err("NonInteractive must block GIT_ASKPASS");
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert!(!allow_double.was_invoked());
        }

        // 2. Askpass 拒绝（Deny）：返回 AuthFailed 与清晰诊断输出
        {
            let deny_double = AskpassTestDouble::create(AskpassMode::Deny, AUTH_USER, AUTH_PASS);
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                deny_double.wrapper_os_string(),
            ));
            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let sink = Arc::clone(&frames);
            let err = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b06-deny".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |f| sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
                &envs,
                None,
            )
            .await
            .expect_err("askpass deny must fail");
            assert!(deny_double.was_invoked());
            assert_eq!(err.code, AppErrorCode::AuthFailed);
            assert!(!err.message.trim().is_empty());
            assert_sync_stream_invariants(
                &frames.lock().unwrap_or_else(|e| e.into_inner()),
                "op-11c-b06-deny",
                "failed",
            );
        }

        // 3. Askpass 等待中取消：三层不配合后代进程彻底终结无残留，返回 Cancelled
        {
            let uncoop_double = AskpassTestDouble::create(
                AskpassMode::SilentWaitUncooperative,
                AUTH_USER,
                AUTH_PASS,
            );
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                uncoop_double.wrapper_os_string(),
            ));
            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let sink = Arc::clone(&frames);
            let op_id = "op-11c-b06-cancel".to_string();
            let handle_task = Arc::clone(&handle);
            let req = FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: op_id.clone(),
                expected_state_version: handle.latest_snapshot().state_version,
            };
            let fetch_task = tokio::spawn(async move {
                fetch_remote_with_env(
                    &handle_task,
                    req,
                    move |f| sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
                    &envs,
                    None,
                )
                .await
            });

            let deadline = Instant::now() + Duration::from_secs(8);
            let mut marker: Option<AskpassPidMarker> = None;
            while Instant::now() < deadline {
                if let Some(m) = uncoop_double.read_pid_marker() {
                    if m.grandchild_pid.is_some() {
                        marker = Some(m);
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let pids = marker.expect("uncooperative askpass must spawn 3-level process tree");
            let grandchild_pid = pids.grandchild_pid.expect("grandchild pid present");
            assert!(is_process_alive(pids.wrapper_pid));
            assert!(is_process_alive(pids.child_pid));
            assert!(is_process_alive(grandchild_pid));

            assert!(cancel_sync(&op_id)
                .await
                .expect("cancel_sync must accept active askpass wait"));
            let cancel_err = fetch_task
                .await
                .expect("join cancelled task")
                .expect_err("cancelled fetch must return Cancelled");
            assert_eq!(cancel_err.code, AppErrorCode::Cancelled);
            assert!(!cancel_err.message.trim().is_empty());
            assert_sync_stream_invariants(
                &frames.lock().unwrap_or_else(|e| e.into_inner()),
                &op_id,
                "cancelled",
            );

            let reap_deadline = Instant::now() + Duration::from_millis(2_500);
            while (is_process_alive(pids.wrapper_pid)
                || is_process_alive(pids.child_pid)
                || is_process_alive(grandchild_pid))
                && Instant::now() < reap_deadline
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(!is_process_alive(pids.wrapper_pid));
            assert!(!is_process_alive(pids.child_pid));
            assert!(!is_process_alive(grandchild_pid));
        }

        // 4. Askpass 允许（Allow）：认证成功、追踪引用更新且零明文密码泄漏
        {
            let allow_double = AskpassTestDouble::create(AskpassMode::Allow, AUTH_USER, AUTH_PASS);
            let mut envs = build_isolated_extra_envs(
                work_guard.path(),
                Some(isolated_cfg.global_config_path()),
            );
            envs.push((
                OsString::from("GIT_ASKPASS"),
                allow_double.wrapper_os_string(),
            ));
            let frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
            let sink = Arc::clone(&frames);
            let resp = fetch_remote_with_env(
                &handle,
                FetchRequest {
                    repo_id: repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    prune: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b06-allow".to_string(),
                    expected_state_version: handle.latest_snapshot().state_version,
                },
                move |f| sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
                &envs,
                None,
            )
            .await
            .expect("askpass allow fetch must succeed");
            assert!(allow_double.was_invoked());
            let captured = frames.lock().unwrap_or_else(|e| e.into_inner()).clone();
            assert_sync_stream_invariants(&captured, "op-11c-b06-allow", "completed");
            assert!(captured
                .iter()
                .any(|f| matches!(f, SyncStreamFrame::AuthWaiting { .. })));
            assert!(!resp.diagnostic_output.contains(AUTH_PASS));
            for frame in &captured {
                assert!(!serde_json::to_string(frame)
                    .expect("serialize frame")
                    .contains(AUTH_PASS));
            }
            assert_eq!(
                resp.refs
                    .remote_branches
                    .iter()
                    .find(|r| r.short_name == "origin/main")
                    .expect("origin/main updated")
                    .target_oid,
                expected_v2_oid
            );
        }

        // 5. 本地 Hook 拒绝（pre-commit 与 pre-push 均遵循本地钩子并返回清晰脱敏输出）
        {
            let dual_hooks = DualCloneFixture::new("11c-b06-hooks");
            let hooks_dir = dual_hooks.clone_a_path().join(".git").join("hooks");
            let hook_snap = commands::repo_open_in_state(
                &state,
                dual_hooks.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b06-hooks"),
                None,
            )
            .await
            .expect("open hooks repo");
            let h_repo_id = hook_snap.repo_id.clone();

            // 5a. pre-commit 拒绝且不泄露敏感 token
            let pre_commit_path = hooks_dir.join("pre-commit");
            fs::write(
                &pre_commit_path,
                b"#!/bin/sh\necho \"pre-commit blocked: lint failure Bearer secret_b06_tok_888\" >&2\nexit 1\n",
            )
            .expect("write pre-commit hook");
            set_executable_permissions(&pre_commit_path).expect("chmod pre-commit");

            fs::write(
                dual_hooks.clone_a_path().join("hook_commit.txt"),
                b"blocked by pre-commit\n",
            )
            .expect("write hook_commit.txt");
            let snap_hc = commands::repo_get_snapshot_in_state(&state, h_repo_id.clone())
                .await
                .expect("refresh before pre-commit");
            let staged_hc = commands::repo_stage_paths_in_state(
                &state,
                StagePathsRequest {
                    repo_id: h_repo_id.clone(),
                    paths: vec!["hook_commit.txt".to_string()],
                    operation_id: "op-11c-b06-stage-hc".to_string(),
                    expected_state_version: snap_hc.state_version,
                    expected_index_version: snap_hc.index_version,
                },
            )
            .await
            .expect("stage hook_commit.txt");
            let commit_hook_err = commands::repo_commit_in_state(
                &state,
                CommitRequest {
                    repo_id: h_repo_id.clone(),
                    subject: "feat: blocked by local pre-commit".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11c-b06-commit-hook".to_string(),
                    expected_state_version: staged_hc.state_version,
                    expected_index_version: staged_hc.index_version,
                },
            )
            .await
            .expect_err("local pre-commit hook must reject commit");
            assert_eq!(commit_hook_err.code, AppErrorCode::HookFailed);
            assert!(!commit_hook_err.message.contains("secret_b06_tok_888"));
            fs::remove_file(&pre_commit_path).expect("remove pre-commit hook");

            // 5b. pre-push 拒绝且远端 OID 保持不变
            let remote_before_push_hook = dual_hooks
                .remote()
                .ref_oid("refs/heads/main")
                .expect("remote main oid before pre-push hook");
            let _ = dual_hooks.commit_in_a(
                "hook_push.txt",
                b"blocked by pre-push\n",
                "feat: commit for pre-push hook",
            );
            let pre_push_path = hooks_dir.join("pre-push");
            fs::write(
                &pre_push_path,
                b"#!/bin/sh\necho \"pre-push denied: branch guard blocked\" >&2\nexit 1\n",
            )
            .expect("write pre-push hook");
            set_executable_permissions(&pre_push_path).expect("chmod pre-push");

            let snap_hp = commands::repo_get_snapshot_in_state(&state, h_repo_id.clone())
                .await
                .expect("refresh before pre-push");
            let h_handle = state
                .repo_manager
                .get_handle(&h_repo_id)
                .expect("handle hooks repo");
            let extra_envs = build_isolated_extra_envs(work_guard.path(), None);
            let push_hook_err = push_remote_with_env(
                &h_handle,
                PushRequest {
                    repo_id: h_repo_id.clone(),
                    remote_name: Some("origin".to_string()),
                    branch_name: Some("main".to_string()),
                    set_upstream: false,
                    publish: false,
                    auth_mode: SyncAuthMode::ForegroundInteractive,
                    operation_id: "op-11c-b06-push-hook".to_string(),
                    expected_state_version: snap_hp.state_version,
                },
                |_| {},
                &extra_envs,
                None,
            )
            .await
            .expect_err("local pre-push hook must reject push");
            assert_eq!(push_hook_err.code, AppErrorCode::HookFailed);
            assert_eq!(
                dual_hooks.remote().ref_oid("refs/heads/main").as_deref(),
                Some(remote_before_push_hook.as_str())
            );
            let _ = commands::repo_close_in_state(&state, h_repo_id).await;
        }

        // 6. P1-16：全隔离自定义 gpg.program 签名提交、git verify-commit 验签调用链与签名拒绝保护（绝不触碰宿主 ~/.gnupg 或 ~/.ssh）
        {
            let sign_work = ExclusiveTempDir::new_or_panic("turret-11c-b06-sign");
            let sign_repo_dir = sign_work.path().join("signed-repo");
            let gpg_double = IsolatedGpgTestDouble::create("TURRET11CTESTKEY");

            let sign_init = commands::repo_init_in_state(
                &state,
                InitRepoRequest {
                    target_path: sign_repo_dir.to_string_lossy().into_owned(),
                    default_branch: Some("main".to_string()),
                    operation_id: "op-11c-b06-sign-init".to_string(),
                },
            )
            .await
            .expect("init isolated signed repo");
            let sign_repo_id = sign_init.repo_id.clone();
            let sign_handle = state
                .repo_manager
                .get_handle(&sign_repo_id)
                .expect("handle for isolated signed repo");
            sign_handle.set_git_env_overrides(build_isolated_extra_envs(sign_work.path(), None));
            configure_local_test_identity(&sign_repo_dir, sign_work.path());

            let gpg_prog = gpg_double.git_program_path();
            for (k, v) in [
                ("gpg.format", "openpgp"),
                ("gpg.program", gpg_prog.as_str()),
                ("commit.gpgsign", "true"),
                ("user.signingkey", "TURRET11CTESTKEY"),
            ] {
                run_isolated_git_setup(
                    &sign_repo_dir,
                    sign_work.path(),
                    &["config", "--local", k, v],
                );
            }

            // 6a. 允许签名：提交成功、对象头包含 gpgsig、git verify-commit 校验通过
            fs::write(sign_repo_dir.join("signed.txt"), b"signed commit payload\n")
                .expect("write signed.txt");
            let snap_s0 = commands::repo_get_snapshot_in_state(&state, sign_repo_id.clone())
                .await
                .expect("refresh before signed commit");
            let staged_s0 = commands::repo_stage_paths_in_state(
                &state,
                StagePathsRequest {
                    repo_id: sign_repo_id.clone(),
                    paths: vec!["signed.txt".to_string()],
                    operation_id: "op-11c-b06-sign-stage-1".to_string(),
                    expected_state_version: snap_s0.state_version,
                    expected_index_version: snap_s0.index_version,
                },
            )
            .await
            .expect("stage signed.txt");
            let signed_snap = commands::repo_commit_in_state(
                &state,
                CommitRequest {
                    repo_id: sign_repo_id.clone(),
                    subject: "feat: isolated gpg signed commit".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11c-b06-sign-commit-ok".to_string(),
                    expected_state_version: staged_s0.state_version,
                    expected_index_version: staged_s0.index_version,
                },
            )
            .await
            .expect("signed commit via isolated gpg.program must succeed");
            let signed_head_oid = signed_snap
                .head_oid
                .clone()
                .expect("signed commit must produce HEAD OID");

            let raw_commit_obj = run_readonly_git_probe(
                &sign_repo_dir,
                sign_work.path(),
                &["cat-file", "-p", "HEAD"],
            );
            assert!(
                raw_commit_obj.contains("gpgsig -----BEGIN PGP SIGNATURE-----")
                    && raw_commit_obj.contains("KEY=TURRET11CTESTKEY"),
                "signed commit object must embed signature generated by isolated test key: {raw_commit_obj}"
            );

            // 经 git verify-commit HEAD 核验签名摘要与签名者一致
            let verify_out = build_isolated_git_cmd(
                &sign_repo_dir,
                sign_work.path(),
                &["verify-commit", "HEAD"],
                true,
            )
            .output()
            .expect("spawn git verify-commit");
            assert!(
                verify_out.status.success(),
                "git verify-commit HEAD must succeed:\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&verify_out.stdout),
                String::from_utf8_lossy(&verify_out.stderr)
            );
            let gpg_calls = gpg_double.read_calls_log();
            assert!(
                gpg_calls.contains("TURRET11CTESTKEY") && gpg_calls.contains("--verify"),
                "isolated gpg program must observe both sign (-u key) and --verify invocations: {gpg_calls}"
            );

            // 6b. 拒绝签名：提交失败、HEAD 不变且暂存区改动完好保留
            gpg_double.set_mode("deny");
            fs::write(sign_repo_dir.join("denied_sign.txt"), b"must stay staged\n")
                .expect("write denied_sign.txt");
            let snap_s1 = commands::repo_get_snapshot_in_state(&state, sign_repo_id.clone())
                .await
                .expect("refresh before denied sign commit");
            let staged_s1 = commands::repo_stage_paths_in_state(
                &state,
                StagePathsRequest {
                    repo_id: sign_repo_id.clone(),
                    paths: vec!["denied_sign.txt".to_string()],
                    operation_id: "op-11c-b06-sign-stage-2".to_string(),
                    expected_state_version: snap_s1.state_version,
                    expected_index_version: snap_s1.index_version,
                },
            )
            .await
            .expect("stage denied_sign.txt");
            let sign_deny_err = commands::repo_commit_in_state(
                &state,
                CommitRequest {
                    repo_id: sign_repo_id.clone(),
                    subject: "feat: signing denied must fail".to_string(),
                    body: String::new(),
                    amend: false,
                    no_verify: false,
                    operation_id: "op-11c-b06-sign-commit-deny".to_string(),
                    expected_state_version: staged_s1.state_version,
                    expected_index_version: staged_s1.index_version,
                },
            )
            .await
            .expect_err("commit must fail when signing program rejects");
            assert_eq!(sign_deny_err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                run_readonly_git_probe(&sign_repo_dir, sign_work.path(), &["rev-parse", "HEAD"]),
                signed_head_oid,
                "failed signing must leave HEAD unchanged"
            );
            let after_deny = commands::repo_get_snapshot_in_state(&state, sign_repo_id.clone())
                .await
                .expect("refresh after denied sign");
            assert!(
                after_deny.allowed_actions.has_staged_changes,
                "failed signing must preserve staged changes"
            );
            let _ = commands::repo_close_in_state(&state, sign_repo_id).await;
        }

        // 核验隔离 global gitconfig 未被污染
        assert_eq!(
            isolated_cfg.global_config_bytes(),
            global_cfg_before,
            "isolated global gitconfig must remain byte-for-byte untouched"
        );
        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// b07：分支新建、重命名、删除（-d 拒未合并 / -D 强删 / 拒删当前 HEAD）、Checkout、
//      Merge（快进 / --no-ff / 冲突）、Rebase（正常 / 冲突）与原生 Git 对照；
//      脏工作区会被覆盖时失败且原改动保留；冲突重扫与 Abort 恢复；无暗中清理
// ============================================================================

#[test]
fn b07_branch_crud_checkout_merge_rebase_dirty_guard_and_conflict_recovery() {
    let app_data_fixture = IsolatedBAppDataFixture::new("b07");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-b07-probe");
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // --- 1. 分支新建、重命名、删除（-d 拒未合并 / -D 强删 / 拒删当前 HEAD）与 Checkout + 标签分离头 ---
        {
            let dual = DualCloneFixture::new("11c-b07-crud");
            let base_oid = dual.head_oid(CloneSide::CloneA);
            assert!(dual
                .git_command(CloneSide::CloneA, &["tag", "v0.7.0-tag"])
                .status()
                .expect("create tag v0.7.0-tag")
                .success());

            let snap_0 = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b07-crud"),
                None,
            )
            .await
            .expect("open crud repo");
            let repo_id = snap_0.repo_id.clone();

            // 1a. 新建分支（不检出）：HEAD 保持 main，新分支指向 start_point
            let created_stay = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07/base".to_string(),
                    start_point: Some(base_oid.clone()),
                    checkout_after_create: false,
                    operation_id: "op-11c-b07-create-stay".to_string(),
                    expected_state_version: snap_0.state_version,
                },
            )
            .await
            .expect("branch create without checkout must succeed");
            assert_eq!(created_stay.snapshot.head_branch.as_deref(), Some("main"));
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "refs/heads/feat/b07/base"]
                ),
                base_oid
            );

            // 1b. 新建分支并立即检出
            let created_co = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07/active".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-create-co".to_string(),
                    expected_state_version: created_stay.snapshot.state_version,
                },
            )
            .await
            .expect("branch create with checkout_after_create=true must succeed");
            assert_eq!(
                created_co.snapshot.head_branch.as_deref(),
                Some("feat/b07/active")
            );
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["symbolic-ref", "HEAD"]
                ),
                "refs/heads/feat/b07/active"
            );

            // 在新分支提交一笔未合并提交，用于后续 -d / -D 校验
            let unmerged_oid = dual.commit_in_a(
                "unmerged_b07.txt",
                b"unmerged branch work\n",
                "feat(b07): unmerged commit",
            );
            let snap_after_commit = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh after unmerged commit");

            // 1c. 重命名当前分支 feat/b07/active -> feat/b07/renamed
            let renamed = commands::repo_branch_rename_in_state(
                &state,
                BranchRenameRequest {
                    repo_id: repo_id.clone(),
                    old_name: "feat/b07/active".to_string(),
                    new_name: "feat/b07/renamed".to_string(),
                    operation_id: "op-11c-b07-rename".to_string(),
                    expected_state_version: snap_after_commit.state_version,
                },
            )
            .await
            .expect("branch rename must succeed");
            assert_eq!(
                renamed.snapshot.head_branch.as_deref(),
                Some("feat/b07/renamed")
            );
            assert!(!readonly_git_ref_exists(
                dual.clone_a_path(),
                probe_iso.path(),
                "refs/heads/feat/b07/active"
            ));
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "refs/heads/feat/b07/renamed"]
                ),
                unmerged_oid
            );

            // 1d. 拒删当前 HEAD 分支（force=false 与 force=true 均必须拒绝且引用完好）
            for (idx, force_flag) in [false, true].into_iter().enumerate() {
                let latest = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                    .await
                    .expect("refresh before delete current HEAD");
                let del_head_err = commands::repo_branch_delete_in_state(
                    &state,
                    BranchDeleteRequest {
                        repo_id: repo_id.clone(),
                        name: "feat/b07/renamed".to_string(),
                        force: force_flag,
                        operation_id: format!("op-11c-b07-del-head-{idx}"),
                        expected_state_version: latest.state_version,
                        expected_oid: Some(unmerged_oid.clone()),
                    },
                )
                .await
                .expect_err("deleting current HEAD branch must fail");
                assert!(
                    matches!(
                        del_head_err.code,
                        AppErrorCode::InvalidInput | AppErrorCode::GitCliFailed
                    ),
                    "unexpected error code for deleting HEAD: {del_head_err:?}"
                );
                assert!(readonly_git_ref_exists(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    "refs/heads/feat/b07/renamed"
                ));
            }

            // 切回 main
            let latest_before_main = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before checkout main");
            let back_main = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-co-main".to_string(),
                    expected_state_version: latest_before_main.state_version,
                },
            )
            .await
            .expect("checkout back to main");
            assert_eq!(back_main.snapshot.head_branch.as_deref(), Some("main"));

            // 1e. -d (force=false) 拒删未合并分支，分支 OID 纹丝不动
            let del_unmerged_err = commands::repo_branch_delete_in_state(
                &state,
                BranchDeleteRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07/renamed".to_string(),
                    force: false,
                    operation_id: "op-11c-b07-del-safe-reject".to_string(),
                    expected_state_version: back_main.snapshot.state_version,
                    expected_oid: Some(unmerged_oid.clone()),
                },
            )
            .await
            .expect_err("-d must reject deleting unmerged branch");
            assert!(
                matches!(
                    del_unmerged_err.code,
                    AppErrorCode::GitCliFailed | AppErrorCode::InvalidInput
                ),
                "unexpected error code for -d unmerged reject: {del_unmerged_err:?}"
            );
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "refs/heads/feat/b07/renamed"]
                ),
                unmerged_oid
            );

            // 1f. -D (force=true) 强删未合并分支成功，且 -d 删除已合并分支 feat/b07/base 成功
            let snap_before_force_del =
                commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                    .await
                    .expect("refresh before -D");
            let force_deleted = commands::repo_branch_delete_in_state(
                &state,
                BranchDeleteRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07/renamed".to_string(),
                    force: true,
                    operation_id: "op-11c-b07-del-force".to_string(),
                    expected_state_version: snap_before_force_del.state_version,
                    expected_oid: Some(unmerged_oid.clone()),
                },
            )
            .await
            .expect("-D must delete unmerged branch");
            assert!(!readonly_git_ref_exists(
                dual.clone_a_path(),
                probe_iso.path(),
                "refs/heads/feat/b07/renamed"
            ));

            let safe_deleted = commands::repo_branch_delete_in_state(
                &state,
                BranchDeleteRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07/base".to_string(),
                    force: false,
                    operation_id: "op-11c-b07-del-merged".to_string(),
                    expected_state_version: force_deleted.snapshot.state_version,
                    expected_oid: Some(base_oid.clone()),
                },
            )
            .await
            .expect("-d must delete merged branch");
            assert!(!readonly_git_ref_exists(
                dual.clone_a_path(),
                probe_iso.path(),
                "refs/heads/feat/b07/base"
            ));

            // 1g. Checkout 标签进入 Detached HEAD，再切回 main
            let co_tag = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "v0.7.0-tag".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-co-tag".to_string(),
                    expected_state_version: safe_deleted.snapshot.state_version,
                },
            )
            .await
            .expect("checkout tag must enter Detached HEAD");
            assert_eq!(co_tag.snapshot.head_kind, HeadKind::Detached);
            assert_eq!(co_tag.snapshot.head_oid.as_deref(), Some(base_oid.as_str()));

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 2. 脏工作区会被覆盖时 Checkout / Merge 失败且原改动字节级保留（无暗中清理） ---
        {
            let dual = DualCloneFixture::new("11c-b07-dirty-guard");
            let snap_0 = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b07-dirty"),
                None,
            )
            .await
            .expect("open dirty guard repo");
            let repo_id = snap_0.repo_id.clone();

            // 建分支 feat/dirty-target 并修改 shared.txt，然后切回 main
            let br_created = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/dirty-target".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-dirty-br".to_string(),
                    expected_state_version: snap_0.state_version,
                },
            )
            .await
            .expect("create feat/dirty-target");
            assert_eq!(
                br_created.snapshot.head_branch.as_deref(),
                Some("feat/dirty-target")
            );
            let _ = dual.commit_in_a(
                "shared.txt",
                b"line 1\nbranch target modified shared\nline 3\n",
                "feat: modify shared on target branch",
            );
            let snap_t = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh on target branch");
            let on_main = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-dirty-main".to_string(),
                    expected_state_version: snap_t.state_version,
                },
            )
            .await
            .expect("checkout main");
            assert_eq!(on_main.snapshot.head_branch.as_deref(), Some("main"));
            let main_head_oid = on_main.snapshot.head_oid.clone().expect("main head oid");

            // 在 main 上对 shared.txt 写入未提交脏修改
            let dirty_bytes = b"line 1\nUSER UNSAVED DIRTY WORK MUST SURVIVE\nline 3\n";
            let shared_path = dual.clone_a_path().join("shared.txt");
            fs::write(&shared_path, dirty_bytes).expect("write dirty shared.txt");
            let snap_dirty = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh dirty snapshot");

            // 尝试 Checkout 覆盖脏文件 -> 必须失败、HEAD 留 main、脏文件原字节完好
            let co_dirty_err = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "feat/dirty-target".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-co-dirty-reject".to_string(),
                    expected_state_version: snap_dirty.state_version,
                },
            )
            .await
            .expect_err("checkout overwriting dirty worktree file must fail");
            assert!(
                matches!(
                    co_dirty_err.code,
                    AppErrorCode::GitCliFailed | AppErrorCode::RepoConflict
                ),
                "unexpected error code for dirty checkout: {co_dirty_err:?}"
            );
            assert_eq!(
                fs::read(&shared_path).expect("read shared.txt after failed checkout"),
                dirty_bytes,
                "failed checkout must preserve user's dirty modifications untouched"
            );
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "HEAD"]
                ),
                main_head_oid
            );

            // 尝试 Merge 覆盖脏文件 -> 同样必须失败、原改动字节完好
            let snap_dirty_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before dirty merge");
            let merge_dirty_err = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: repo_id.clone(),
                    source_ref: "feat/dirty-target".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-11c-b07-merge-dirty-reject".to_string(),
                    expected_state_version: snap_dirty_2.state_version,
                },
            )
            .await
            .expect_err("merge overwriting dirty worktree file must fail");
            assert!(
                matches!(
                    merge_dirty_err.code,
                    AppErrorCode::GitCliFailed | AppErrorCode::RepoConflict
                ),
                "unexpected error code for dirty merge: {merge_dirty_err:?}"
            );
            assert_eq!(
                fs::read(&shared_path).expect("read shared.txt after failed merge"),
                dirty_bytes,
                "failed merge must preserve user's dirty modifications untouched"
            );
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "HEAD"]
                ),
                main_head_oid
            );

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 3. Merge（快进、--no-ff、冲突 + Abort + Continue）与原生 Git 对照 ---
        {
            let dual = DualCloneFixture::new("11c-b07-merge");
            let snap_0 = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b07-merge"),
                None,
            )
            .await
            .expect("open merge repo");
            let repo_id = snap_0.repo_id.clone();

            // 3a. 快进合并（no_fast_forward=false）
            let ff_br = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07-ff".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-ff-br".to_string(),
                    expected_state_version: snap_0.state_version,
                },
            )
            .await
            .expect("create feat/b07-ff");
            assert_eq!(ff_br.snapshot.head_branch.as_deref(), Some("feat/b07-ff"));
            let ff_tip = dual.commit_in_a("ff_file.txt", b"fast-forward\n", "feat: ff commit");
            let snap_ff_co = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before checkout main for ff");
            let back_main_1 = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-ff-main".to_string(),
                    expected_state_version: snap_ff_co.state_version,
                },
            )
            .await
            .expect("checkout main for ff");
            assert_eq!(back_main_1.snapshot.head_branch.as_deref(), Some("main"));

            let ff_merged = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: repo_id.clone(),
                    source_ref: "feat/b07-ff".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-11c-b07-merge-ff".to_string(),
                    expected_state_version: back_main_1.snapshot.state_version,
                },
            )
            .await
            .expect("fast-forward merge must succeed");
            assert_eq!(
                ff_merged.snapshot.head_oid.as_deref(),
                Some(ff_tip.as_str())
            );
            assert_eq!(dual.commit_parents(CloneSide::CloneA, "HEAD").len(), 1);

            // 3b. --no-ff 合并（可快进但强制创建双父合并提交）
            let noff_br = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07-noff".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-noff-br".to_string(),
                    expected_state_version: ff_merged.snapshot.state_version,
                },
            )
            .await
            .expect("create feat/b07-noff");
            assert_eq!(
                noff_br.snapshot.head_branch.as_deref(),
                Some("feat/b07-noff")
            );
            let noff_tip = dual.commit_in_a("noff_file.txt", b"no-ff\n", "feat: no-ff commit");
            let snap_noff_co = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before checkout main for noff");
            let back_main_2 = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-noff-main".to_string(),
                    expected_state_version: snap_noff_co.state_version,
                },
            )
            .await
            .expect("checkout main for noff");
            assert_eq!(back_main_2.snapshot.head_branch.as_deref(), Some("main"));

            let noff_merged = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: repo_id.clone(),
                    source_ref: "feat/b07-noff".to_string(),
                    no_fast_forward: true,
                    operation_id: "op-11c-b07-merge-noff".to_string(),
                    expected_state_version: back_main_2.snapshot.state_version,
                },
            )
            .await
            .expect("--no-ff merge must succeed");
            assert_eq!(noff_merged.snapshot.operation_kind, RepoOperationKind::None);
            let noff_parents = dual.commit_parents(CloneSide::CloneA, "HEAD");
            assert_eq!(noff_parents.len(), 2);
            assert_eq!(noff_parents[0], ff_tip);
            assert_eq!(noff_parents[1], noff_tip);

            // 同步原生 Git 对照验证（在 clone_b 复现相同 ff + no-ff 合并并对比 Tree OID）
            assert!(dual
                .git_command(CloneSide::CloneB, &["checkout", "-b", "feat/b07-ff"])
                .status()
                .expect("clone_b ff branch")
                .success());
            let _ = dual.commit_in_b("ff_file.txt", b"fast-forward\n", "feat: ff commit");
            assert!(dual
                .git_command(CloneSide::CloneB, &["checkout", "main"])
                .status()
                .expect("clone_b main")
                .success());
            assert!(dual
                .git_command(CloneSide::CloneB, &["merge", "feat/b07-ff"])
                .status()
                .expect("clone_b native ff merge")
                .success());
            assert!(dual
                .git_command(CloneSide::CloneB, &["checkout", "-b", "feat/b07-noff"])
                .status()
                .expect("clone_b noff branch")
                .success());
            let _ = dual.commit_in_b("noff_file.txt", b"no-ff\n", "feat: no-ff commit");
            assert!(dual
                .git_command(CloneSide::CloneB, &["checkout", "main"])
                .status()
                .expect("clone_b main 2")
                .success());
            assert!(dual
                .git_command(
                    CloneSide::CloneB,
                    &["merge", "--no-ff", "feat/b07-noff", "-m", "native no-ff"],
                )
                .status()
                .expect("clone_b native no-ff merge")
                .success());
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "HEAD^{tree}"]
                ),
                run_readonly_git_probe(
                    dual.clone_b_path(),
                    probe_iso.path(),
                    &["rev-parse", "HEAD^{tree}"]
                ),
                "merged tree OID must exactly match native git"
            );

            // 3c. Merge 冲突 -> 冲突重扫 + 保留冲突现场（无暗中清理）+ Abort 恢复 + 解决后 Continue
            let conflict_br = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07-merge-conflict".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-mc-br".to_string(),
                    expected_state_version: noff_merged.snapshot.state_version,
                },
            )
            .await
            .expect("create conflict branch");
            assert_eq!(
                conflict_br.snapshot.head_branch.as_deref(),
                Some("feat/b07-merge-conflict")
            );
            let _ = dual.commit_in_a(
                "shared.txt",
                b"line 1\nbranch side conflict\nline 3\n",
                "feat: branch conflict edit",
            );
            let snap_mc_co = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before main conflict edit");
            let back_main_3 = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-mc-main".to_string(),
                    expected_state_version: snap_mc_co.state_version,
                },
            )
            .await
            .expect("checkout main for conflict edit");
            assert_eq!(back_main_3.snapshot.head_branch.as_deref(), Some("main"));
            let main_pre_conflict_oid = dual.commit_in_a(
                "shared.txt",
                b"line 1\nmain side conflict\nline 3\n",
                "feat: main conflict edit",
            );
            let snap_before_mc = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh before merge conflict");
            let handle = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("handle for b07 merge conflict");

            let mc_res = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: repo_id.clone(),
                    source_ref: "feat/b07-merge-conflict".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-11c-b07-merge-conflict-1".to_string(),
                    expected_state_version: snap_before_mc.state_version,
                },
            )
            .await;
            let mc_snap = assert_branch_op_entered_conflict(
                &state,
                &repo_id,
                mc_res,
                RepoOperationKind::Merging,
                "shared.txt",
                "b07 merge conflict",
            )
            .await;
            let conflict_text = fs::read_to_string(dual.clone_a_path().join("shared.txt"))
                .expect("read conflict file");
            assert!(
                conflict_text.contains("<<<<<<<") && conflict_text.contains(">>>>>>>"),
                "merge conflict markers must stay intact without silent cleanup"
            );

            let aborted_mc = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-11c-b07-mc-abort")
                    .with_expected_versions(
                        Some(mc_snap.state_version),
                        Some(mc_snap.index_version),
                    ),
                None,
            )
            .await
            .expect("abort b07 merge conflict");
            assert_eq!(aborted_mc.operation_kind, RepoOperationKind::None);
            assert_eq!(aborted_mc.conflict_count, 0);
            assert_eq!(
                aborted_mc.head_oid.as_deref(),
                Some(main_pre_conflict_oid.as_str())
            );
            assert_eq!(
                fs::read(dual.clone_a_path().join("shared.txt")).expect("read restored shared.txt"),
                b"line 1\nmain side conflict\nline 3\n"
            );

            // 再次触发 Merge 冲突 -> 解决 + 暂存 -> Continue 完成双父合并
            let mc_res_2 = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: repo_id.clone(),
                    source_ref: "feat/b07-merge-conflict".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-11c-b07-merge-conflict-2".to_string(),
                    expected_state_version: aborted_mc.state_version,
                },
            )
            .await;
            let mc_snap_2 = assert_branch_op_entered_conflict(
                &state,
                &repo_id,
                mc_res_2,
                RepoOperationKind::Merging,
                "shared.txt",
                "b07 merge conflict round 2",
            )
            .await;
            fs::write(
                dual.clone_a_path().join("shared.txt"),
                b"line 1\nresolved merge conflict\nline 3\n",
            )
            .expect("resolve merge conflict");
            let staged_mc = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: repo_id.clone(),
                    paths: vec!["shared.txt".to_string()],
                    operation_id: "op-11c-b07-mc-stage-resolved".to_string(),
                    expected_state_version: mc_snap_2.state_version,
                    expected_index_version: mc_snap_2.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved merge conflict");
            let continued_mc = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-11c-b07-mc-cont")
                    .with_expected_versions(
                        Some(staged_mc.state_version),
                        Some(staged_mc.index_version),
                    ),
                None,
            )
            .await
            .expect("continue b07 merge conflict");
            assert_eq!(continued_mc.operation_kind, RepoOperationKind::None);
            assert_eq!(continued_mc.conflict_count, 0);
            assert_eq!(dual.commit_parents(CloneSide::CloneA, "HEAD").len(), 2);

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }

        // --- 4. Rebase（正常线性变基 + 脏工作区保护 + 冲突重扫与 Abort / Continue 恢复） ---
        {
            let dual = DualCloneFixture::new("11c-b07-rebase");
            let snap_0 = commands::repo_open_in_state(
                &state,
                dual.clone_a_path().to_string_lossy().into_owned(),
                Some("win-11c-b07-rebase"),
                None,
            )
            .await
            .expect("open rebase repo");
            let repo_id = snap_0.repo_id.clone();

            // 4a. 正常线性 Rebase
            let rb_clean_br = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07-rb-clean".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-rb-clean-br".to_string(),
                    expected_state_version: snap_0.state_version,
                },
            )
            .await
            .expect("create feat/b07-rb-clean");
            assert_eq!(
                rb_clean_br.snapshot.head_branch.as_deref(),
                Some("feat/b07-rb-clean")
            );
            let _ = dual.commit_in_a("rb_feat.txt", b"rb feat\n", "feat: rebase feature commit");
            let snap_rb_1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh after rb feat commit");
            let on_main = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-rb-main".to_string(),
                    expected_state_version: snap_rb_1.state_version,
                },
            )
            .await
            .expect("checkout main for rb");
            assert_eq!(on_main.snapshot.head_branch.as_deref(), Some("main"));
            let main_tip_oid =
                dual.commit_in_a("rb_main.txt", b"rb main\n", "feat: rebase main commit");
            let snap_rb_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh after main commit");
            let on_rb_feat = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "feat/b07-rb-clean".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-rb-back-feat".to_string(),
                    expected_state_version: snap_rb_2.state_version,
                },
            )
            .await
            .expect("checkout feat/b07-rb-clean");

            // 先验证脏工作区阻止 Rebase 且保留原修改
            let dirty_rb_path = dual.clone_a_path().join("rb_feat.txt");
            let dirty_rb_bytes = b"rb feat\nUNCOMMITTED DIRTY LINE\n";
            fs::write(&dirty_rb_path, dirty_rb_bytes).expect("write dirty rb_feat.txt");
            let snap_dirty_rb = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh dirty rb snapshot");
            let head_before_dirty_rb = on_rb_feat.snapshot.head_oid.clone().expect("head oid");
            let rb_dirty_err = commands::repo_rebase_branch_in_state(
                &state,
                RebaseBranchRequest {
                    repo_id: repo_id.clone(),
                    onto_ref: "main".to_string(),
                    operation_id: "op-11c-b07-rb-dirty-reject".to_string(),
                    expected_state_version: snap_dirty_rb.state_version,
                },
            )
            .await
            .expect_err("rebase with dirty tracked file must fail");
            assert!(
                matches!(
                    rb_dirty_err.code,
                    AppErrorCode::GitCliFailed | AppErrorCode::RepoConflict
                ),
                "unexpected dirty rebase error: {rb_dirty_err:?}"
            );
            assert_eq!(
                fs::read(&dirty_rb_path).expect("read dirty rb_feat.txt"),
                dirty_rb_bytes
            );
            assert_eq!(
                run_readonly_git_probe(
                    dual.clone_a_path(),
                    probe_iso.path(),
                    &["rev-parse", "HEAD"]
                ),
                head_before_dirty_rb
            );

            // 恢复干净工作区后执行正常 Rebase
            fs::write(&dirty_rb_path, b"rb feat\n").expect("restore rb_feat.txt");
            let snap_clean_rb = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh clean rb snapshot");
            let rebased = commands::repo_rebase_branch_in_state(
                &state,
                RebaseBranchRequest {
                    repo_id: repo_id.clone(),
                    onto_ref: "main".to_string(),
                    operation_id: "op-11c-b07-rb-clean-exec".to_string(),
                    expected_state_version: snap_clean_rb.state_version,
                },
            )
            .await
            .expect("clean rebase onto main must succeed");
            assert_eq!(rebased.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(
                rebased.snapshot.head_branch.as_deref(),
                Some("feat/b07-rb-clean")
            );
            assert_eq!(
                dual.commit_parents(CloneSide::CloneA, "HEAD"),
                vec![main_tip_oid]
            );
            assert!(dual.clone_a_path().join("rb_main.txt").is_file());
            assert!(dual.clone_a_path().join("rb_feat.txt").is_file());

            // 4b. Rebase 冲突 -> 冲突重扫 + Abort 恢复 + 二次解决后 Continue
            let rb_conflict_br = commands::repo_branch_create_in_state(
                &state,
                BranchCreateRequest {
                    repo_id: repo_id.clone(),
                    name: "feat/b07-rb-conflict".to_string(),
                    start_point: Some("main".to_string()),
                    checkout_after_create: true,
                    operation_id: "op-11c-b07-rb-conf-br".to_string(),
                    expected_state_version: rebased.snapshot.state_version,
                },
            )
            .await
            .expect("create feat/b07-rb-conflict");
            assert_eq!(
                rb_conflict_br.snapshot.head_branch.as_deref(),
                Some("feat/b07-rb-conflict")
            );
            let rb_pre_oid = dual.commit_in_a(
                "shared.txt",
                b"line 1\nrebase topic conflict\nline 3\n",
                "feat: rb conflict topic",
            );
            let snap_rb_c1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh rb conflict topic");
            let on_main_c = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "main".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-rb-conf-main".to_string(),
                    expected_state_version: snap_rb_c1.state_version,
                },
            )
            .await
            .expect("checkout main for rb conflict");
            assert_eq!(on_main_c.snapshot.head_branch.as_deref(), Some("main"));
            let main_conf_oid = dual.commit_in_a(
                "shared.txt",
                b"line 1\nrebase main conflict\nline 3\n",
                "feat: rb conflict main",
            );
            let snap_rb_c2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
                .await
                .expect("refresh main rb conflict");
            let back_rb_conf = commands::repo_checkout_ref_in_state(
                &state,
                CheckoutRefRequest {
                    repo_id: repo_id.clone(),
                    target_ref: "feat/b07-rb-conflict".to_string(),
                    intent: RefSelectionIntent::Checkout,
                    operation_id: "op-11c-b07-rb-conf-back".to_string(),
                    expected_state_version: snap_rb_c2.state_version,
                },
            )
            .await
            .expect("checkout feat/b07-rb-conflict");
            let handle = state
                .repo_manager
                .get_handle(&repo_id)
                .expect("handle rebase conflict");

            let rb_c_res = commands::repo_rebase_branch_in_state(
                &state,
                RebaseBranchRequest {
                    repo_id: repo_id.clone(),
                    onto_ref: "main".to_string(),
                    operation_id: "op-11c-b07-rb-conflict-exec-1".to_string(),
                    expected_state_version: back_rb_conf.snapshot.state_version,
                },
            )
            .await;
            let rb_c_snap = assert_branch_op_entered_conflict(
                &state,
                &repo_id,
                rb_c_res,
                RepoOperationKind::Rebasing,
                "shared.txt",
                "b07 rebase conflict",
            )
            .await;
            let rb_conflict_disk = fs::read_to_string(dual.clone_a_path().join("shared.txt"))
                .expect("read rebase conflict markers");
            assert!(rb_conflict_disk.contains("<<<<<<<") && rb_conflict_disk.contains(">>>>>>>"));

            let aborted_rb = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Abort, "op-11c-b07-rb-abort")
                    .with_expected_versions(
                        Some(rb_c_snap.state_version),
                        Some(rb_c_snap.index_version),
                    ),
                None,
            )
            .await
            .expect("abort rebase conflict");
            assert_eq!(aborted_rb.operation_kind, RepoOperationKind::None);
            assert_eq!(aborted_rb.head_oid.as_deref(), Some(rb_pre_oid.as_str()));
            assert_eq!(
                aborted_rb.head_branch.as_deref(),
                Some("feat/b07-rb-conflict")
            );

            // 再次触发 Rebase 冲突 -> 解决 + 暂存 -> Continue 完成线性变基
            let rb_c_res_2 = commands::repo_rebase_branch_in_state(
                &state,
                RebaseBranchRequest {
                    repo_id: repo_id.clone(),
                    onto_ref: "main".to_string(),
                    operation_id: "op-11c-b07-rb-conflict-exec-2".to_string(),
                    expected_state_version: aborted_rb.state_version,
                },
            )
            .await;
            let rb_c_snap_2 = assert_branch_op_entered_conflict(
                &state,
                &repo_id,
                rb_c_res_2,
                RepoOperationKind::Rebasing,
                "shared.txt",
                "b07 rebase conflict round 2",
            )
            .await;
            fs::write(
                dual.clone_a_path().join("shared.txt"),
                b"line 1\nresolved rebase conflict\nline 3\n",
            )
            .expect("resolve rebase conflict");
            let staged_rb = stage_paths(
                &handle,
                StagePathsRequest {
                    repo_id: repo_id.clone(),
                    paths: vec!["shared.txt".to_string()],
                    operation_id: "op-11c-b07-rb-stage-resolved".to_string(),
                    expected_state_version: rb_c_snap_2.state_version,
                    expected_index_version: rb_c_snap_2.index_version,
                },
                None,
            )
            .await
            .expect("stage resolved rebase conflict");
            let continued_rb = execute_operation_exit(
                &handle,
                OperationExitRequest::new(OperationExitAction::Continue, "op-11c-b07-rb-cont")
                    .with_expected_versions(
                        Some(staged_rb.state_version),
                        Some(staged_rb.index_version),
                    ),
                None,
            )
            .await
            .expect("continue rebase conflict");
            assert_eq!(continued_rb.operation_kind, RepoOperationKind::None);
            assert_eq!(
                dual.commit_parents(CloneSide::CloneA, "HEAD"),
                vec![main_conf_oid]
            );

            let _ = commands::repo_close_in_state(&state, repo_id).await;
        }
    });

    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 并发多窗不串流：两独立仓库并发执行同步（Fetch / Push）与分支操作，
// 断言 SyncStreamFrame(operation_id)、取消操作归属、快照与引用树严格归属各自仓库与会话，绝不串流
// ============================================================================

#[test]
fn concurrent_multi_window_no_stream_cross_talk() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("concurrent-multi-window");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let rt = build_multi_thread_rt();

    rt.block_on(async {
        const AUTH_USER: &str = "conc-alpha-user";
        const AUTH_PASS: &str = "conc-alpha-secret-4242";

        // 仓库 Alpha：使用本地 Basic-Auth HTTP 远端，用于挂起可控等待态同步并验证单边取消不误杀 Beta
        let alpha_bare = BareRemoteFixture::new("11c-conc-alpha");
        let alpha_work = ExclusiveTempDir::new_or_panic("turret-11c-conc-alpha-work");
        let alpha_seed = alpha_work.path().join("seed");
        let alpha_client = alpha_work.path().join("client");
        fs::create_dir_all(&alpha_seed).expect("create alpha seed");
        run_isolated_git_setup(&alpha_seed, alpha_work.path(), &["init", "-b", "main"]);
        configure_local_test_identity(&alpha_seed, alpha_work.path());
        fs::write(alpha_seed.join("alpha.txt"), b"alpha v1\n").expect("write alpha v1");
        run_isolated_git_setup(&alpha_seed, alpha_work.path(), &["add", "alpha.txt"]);
        run_isolated_git_setup(
            &alpha_seed,
            alpha_work.path(),
            &["commit", "-m", "alpha v1"],
        );
        let alpha_bare_url = alpha_bare.file_url();
        run_isolated_git_setup(
            &alpha_seed,
            alpha_work.path(),
            &["remote", "add", "origin", &alpha_bare_url],
        );
        run_isolated_git_setup(
            &alpha_seed,
            alpha_work.path(),
            &["push", "-u", "origin", "main"],
        );

        let alpha_http = LocalBasicAuthGitHttpServer::start(
            alpha_bare.path().to_path_buf(),
            alpha_work.path().to_path_buf(),
            AUTH_USER,
            AUTH_PASS,
        );
        let alpha_client_str = strip_windows_verbatim_prefix(&alpha_client)
            .to_string_lossy()
            .into_owned();
        run_isolated_git_setup(
            alpha_work.path(),
            alpha_work.path(),
            &["clone", &alpha_bare_url, &alpha_client_str],
        );
        configure_local_test_identity(&alpha_client, alpha_work.path());
        run_isolated_git_setup(
            &alpha_client,
            alpha_work.path(),
            &["remote", "set-url", "origin", &alpha_http.repo_url()],
        );
        run_isolated_git_setup(
            &alpha_client,
            alpha_work.path(),
            &["config", "--local", "credential.helper", ""],
        );

        // 仓库 Beta：独立双克隆，用于与 Alpha 并发执行 Fetch / Push / 分支新建与检出
        let beta_dual = DualCloneFixture::new("11c-conc-beta");
        let beta_remote_oid =
            beta_dual.commit_in_b("beta_remote.txt", b"beta remote\n", "feat(beta): remote");
        beta_dual.push_b().expect("push beta remote");

        // 同一隔离 AppState 下分别为两个窗口打开 Alpha 与 Beta
        let state = Arc::new(AppState::with_data_dir(&app_data_dir));
        app_data_fixture.assert_state_confined(&state);

        let open_alpha = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: alpha_client.to_string_lossy().into_owned(),
                preferred_window_label: Some("win-conc-alpha".to_string()),
                request_id: "req-conc-alpha".to_string(),
            },
            None,
        )
        .await
        .expect("open alpha window");
        let open_beta = focus_or_open_repo_in_state(
            &state,
            WindowFocusRequest {
                path: beta_dual.clone_a_path().to_string_lossy().into_owned(),
                preferred_window_label: Some("win-conc-beta".to_string()),
                request_id: "req-conc-beta".to_string(),
            },
            None,
        )
        .await
        .expect("open beta window");

        let alpha_repo_id = open_alpha.repo_id.clone();
        let beta_repo_id = open_beta.repo_id.clone();
        assert_ne!(alpha_repo_id, beta_repo_id);
        assert_ne!(open_alpha.window_label, open_beta.window_label);

        let alpha_handle = state
            .repo_manager
            .get_handle(&alpha_repo_id)
            .expect("alpha handle");
        let alpha_snap_0 = commands::repo_get_snapshot_in_state(&state, alpha_repo_id.clone())
            .await
            .expect("alpha snap 0");
        let beta_snap_0 = commands::repo_get_snapshot_in_state(&state, beta_repo_id.clone())
            .await
            .expect("beta snap 0");

        // 阶段 1：Alpha 挂起在可控 GIT_ASKPASS 等待态，同时并发驱动 Beta 执行 Fetch + 分支操作 + Push
        let alpha_uncoop =
            AskpassTestDouble::create(AskpassMode::SilentWaitUncooperative, AUTH_USER, AUTH_PASS);
        let mut alpha_envs = build_isolated_extra_envs(alpha_work.path(), None);
        alpha_envs.push((
            OsString::from("GIT_ASKPASS"),
            alpha_uncoop.wrapper_os_string(),
        ));

        let alpha_op_id = "op-11c-conc-alpha-blocked-fetch".to_string();
        let alpha_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let af_sink = Arc::clone(&alpha_frames);
        let alpha_handle_task = Arc::clone(&alpha_handle);
        let alpha_req = FetchRequest {
            repo_id: alpha_repo_id.clone(),
            remote_name: Some("origin".to_string()),
            prune: false,
            auth_mode: SyncAuthMode::ForegroundInteractive,
            operation_id: alpha_op_id.clone(),
            expected_state_version: alpha_snap_0.state_version,
        };
        let alpha_task = tokio::spawn(async move {
            fetch_remote_with_env(
                &alpha_handle_task,
                alpha_req,
                move |f| af_sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
                &alpha_envs,
                None,
            )
            .await
        });

        // 等待 Alpha 进入真实挂起等待状态
        let wait_deadline = Instant::now() + Duration::from_secs(8);
        let mut alpha_pids: Option<AskpassPidMarker> = None;
        while Instant::now() < wait_deadline {
            if let Some(m) = alpha_uncoop.read_pid_marker() {
                if m.grandchild_pid.is_some() {
                    alpha_pids = Some(m);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pids = alpha_pids.expect("alpha askpass must become active");
        let alpha_grandchild = pids.grandchild_pid.expect("alpha grandchild pid");

        // 在 Alpha 阻塞期间，Beta 并发执行 Fetch + 分支新建/检出 + Publish Push（绝不被 Alpha 写队列阻塞）
        let beta_fetch_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let bf_sink = Arc::clone(&beta_fetch_frames);
        let beta_fetch = commands::repo_fetch_with_sink_in_state(
            &state,
            FetchRequest {
                repo_id: beta_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-11c-conc-beta-fetch".to_string(),
                expected_state_version: beta_snap_0.state_version,
            },
            move |f| bf_sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
        )
        .await
        .expect("beta fetch must succeed while alpha is waiting on auth");
        assert_eq!(beta_fetch.snapshot.repo_id, beta_repo_id);
        assert_eq!(beta_fetch.refs.repo_id, beta_repo_id);
        assert_eq!(
            beta_fetch
                .refs
                .remote_branches
                .iter()
                .find(|r| r.short_name == "origin/main")
                .expect("beta origin/main")
                .target_oid,
            beta_remote_oid
        );
        assert_sync_stream_invariants(
            &beta_fetch_frames.lock().unwrap_or_else(|e| e.into_inner()),
            "op-11c-conc-beta-fetch",
            "completed",
        );

        let beta_branch = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: beta_repo_id.clone(),
                name: "feat/conc/beta-only".to_string(),
                start_point: None,
                checkout_after_create: true,
                operation_id: "op-11c-conc-beta-branch".to_string(),
                expected_state_version: beta_fetch.snapshot.state_version,
            },
        )
        .await
        .expect("beta branch create must succeed concurrently");
        assert_eq!(beta_branch.snapshot.repo_id, beta_repo_id);
        assert_eq!(
            beta_branch.snapshot.head_branch.as_deref(),
            Some("feat/conc/beta-only")
        );

        let beta_pub_oid = beta_dual.commit_in_a(
            "beta_branch_file.txt",
            b"beta branch commit\n",
            "feat(beta): publish concurrent branch",
        );
        let beta_snap_pub = commands::repo_get_snapshot_in_state(&state, beta_repo_id.clone())
            .await
            .expect("refresh beta before publish");
        let beta_push_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let bp_sink = Arc::clone(&beta_push_frames);
        let beta_push = commands::repo_push_with_sink_in_state(
            &state,
            PushRequest {
                repo_id: beta_repo_id.clone(),
                remote_name: Some("origin".to_string()),
                branch_name: Some("feat/conc/beta-only".to_string()),
                set_upstream: true,
                publish: true,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-11c-conc-beta-push".to_string(),
                expected_state_version: beta_snap_pub.state_version,
            },
            move |f| bp_sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
        )
        .await
        .expect("beta publish push must succeed while alpha is still blocked");
        assert_sync_stream_invariants(
            &beta_push_frames.lock().unwrap_or_else(|e| e.into_inner()),
            "op-11c-conc-beta-push",
            "completed",
        );
        assert_eq!(
            beta_dual
                .remote()
                .ref_oid("refs/heads/feat/conc/beta-only")
                .as_deref(),
            Some(beta_pub_oid.as_str())
        );

        // 跨仓取消隔离校验：用 beta_repo_id 尝试取消 alpha 的操作必须被拒绝为 InvalidInput
        let cross_cancel_err = cancel_repo_operation(&alpha_op_id, Some(&beta_repo_id))
            .expect_err("cancelling alpha operation with beta repo_id must be rejected");
        assert_eq!(cross_cancel_err.code, AppErrorCode::InvalidInput);

        // 使用正确归属 alpha_repo_id 取消 Alpha 操作，断言精准取消且三层进程零残留
        let cancel_status = cancel_repo_operation(&alpha_op_id, Some(&alpha_repo_id))
            .expect("cancelling alpha operation with alpha repo_id must succeed");
        assert_eq!(cancel_status, OperationCancelStatus::CancelledActive);

        let alpha_err = alpha_task
            .await
            .expect("join cancelled alpha task")
            .expect_err("cancelled alpha fetch must fail with Cancelled");
        assert_eq!(alpha_err.code, AppErrorCode::Cancelled);
        assert_sync_stream_invariants(
            &alpha_frames.lock().unwrap_or_else(|e| e.into_inner()),
            &alpha_op_id,
            "cancelled",
        );

        let reap_deadline = Instant::now() + Duration::from_millis(2_500);
        while (is_process_alive(pids.wrapper_pid)
            || is_process_alive(pids.child_pid)
            || is_process_alive(alpha_grandchild))
            && Instant::now() < reap_deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!is_process_alive(pids.wrapper_pid));
        assert!(!is_process_alive(pids.child_pid));
        assert!(!is_process_alive(alpha_grandchild));

        // 阶段 2：双仓同时并发执行独立分支创建 + Fetch（不借助任何 Tokio 宏），断言结果严格归属各自仓库
        let alpha_state_2 = Arc::clone(&state);
        let beta_state_2 = Arc::clone(&state);
        let alpha_id_2 = alpha_repo_id.clone();
        let beta_id_2 = beta_repo_id.clone();

        let alpha_ver_2 = commands::repo_get_snapshot_in_state(&state, alpha_repo_id.clone())
            .await
            .expect("alpha snap phase 2")
            .state_version;
        let beta_ver_2 = beta_push.snapshot.state_version;

        let alpha_branch_task = tokio::spawn(async move {
            commands::repo_branch_create_in_state(
                &alpha_state_2,
                BranchCreateRequest {
                    repo_id: alpha_id_2,
                    name: "feat/conc/alpha-only".to_string(),
                    start_point: None,
                    checkout_after_create: true,
                    operation_id: "op-11c-conc-alpha-branch".to_string(),
                    expected_state_version: alpha_ver_2,
                },
            )
            .await
        });

        let beta_fetch_2_frames = Arc::new(Mutex::new(Vec::<SyncStreamFrame>::new()));
        let bf2_sink = Arc::clone(&beta_fetch_2_frames);
        let beta_sync_task = tokio::spawn(async move {
            commands::repo_fetch_with_sink_in_state(
                &beta_state_2,
                FetchRequest {
                    repo_id: beta_id_2,
                    remote_name: Some("origin".to_string()),
                    prune: true,
                    auth_mode: SyncAuthMode::NonInteractive,
                    operation_id: "op-11c-conc-beta-fetch-2".to_string(),
                    expected_state_version: beta_ver_2,
                },
                move |f| bf2_sink.lock().unwrap_or_else(|e| e.into_inner()).push(f),
            )
            .await
        });

        let alpha_br_res = alpha_branch_task
            .await
            .expect("join alpha branch task")
            .expect("alpha branch create must succeed");
        let beta_fetch_2_res = beta_sync_task
            .await
            .expect("join beta fetch 2 task")
            .expect("beta fetch 2 must succeed");

        assert_sync_stream_invariants(
            &beta_fetch_2_frames
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            "op-11c-conc-beta-fetch-2",
            "completed",
        );

        // 校验最终两个仓库的快照与引用树 100% 隔离，绝无任何分支名或 repo_id 串扰
        assert_eq!(alpha_br_res.snapshot.repo_id, alpha_repo_id);
        assert_eq!(alpha_br_res.refs.repo_id, alpha_repo_id);
        assert_eq!(
            alpha_br_res.snapshot.head_branch.as_deref(),
            Some("feat/conc/alpha-only")
        );
        assert!(alpha_br_res
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/conc/alpha-only"));
        assert!(
            !alpha_br_res
                .refs
                .local_branches
                .iter()
                .any(|b| b.short_name == "feat/conc/beta-only"),
            "alpha refs must never contain beta branch"
        );

        assert_eq!(beta_fetch_2_res.snapshot.repo_id, beta_repo_id);
        assert_eq!(beta_fetch_2_res.refs.repo_id, beta_repo_id);
        assert_eq!(
            beta_fetch_2_res.snapshot.head_branch.as_deref(),
            Some("feat/conc/beta-only")
        );
        assert!(beta_fetch_2_res
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/conc/beta-only"));
        assert!(
            !beta_fetch_2_res
                .refs
                .local_branches
                .iter()
                .any(|b| b.short_name == "feat/conc/alpha-only"),
            "beta refs must never contain alpha branch"
        );

        let _ = release_window_resources(&state, &open_alpha.window_label).await;
        let _ = release_window_resources(&state, &open_beta.window_label).await;
        assert!(state.repo_manager.list_open_repo_ids().is_empty());
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

// ============================================================================
// 波次 11C R2 · 后端真实 Git 定向回归套件（P0-01/02/03、P1-01/02/03/04/06/08/10/15、P2-01）
// ============================================================================

/// C-R1-P0-01：被 .gitignore 忽略的本地文件（含根目录与嵌套目录）在目标分支跟踪同路径时，
/// Checkout、BranchCreate(checkout_after_create=true) 与 Merge 均必须失败且逐字节保留本地忽略文件、HEAD 与 Index。
#[test]
fn regression_11c_r2_p0_01_ignore_file_overwrite_guard() {
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p0-01");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p0-01-probe");
    let dual = DualCloneFixture::new("11c-r2-p0-01");
    let repo_dir = dual.clone_a_path();

    // 在 main 提交 .gitignore 忽略 .env 与 nested/local.env
    let _ = dual.commit_in_a(
        ".gitignore",
        b".env\nnested/local.env\n",
        "chore: ignore local env files",
    );

    // 建目标分支 feat/tracked-env 并强制跟踪 .env 与 nested/local.env
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["checkout", "-b", "feat/tracked-env"],
    );
    fs::write(repo_dir.join(".env"), b"REMOTE_ENV=from_branch\n").expect("write tracked .env");
    fs::create_dir_all(repo_dir.join("nested")).expect("create nested dir");
    fs::write(
        repo_dir.join("nested").join("local.env"),
        b"REMOTE_NESTED=from_branch\n",
    )
    .expect("write tracked nested/local.env");
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["add", "-f", ".env", "nested/local.env"],
    );
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["commit", "-m", "feat: track env files on target branch"],
    );

    // 切回 main 并在工作区写入被忽略的本地用户文件
    run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "main"]);
    let local_env_bytes = b"LOCAL_SECRET=must_survive_byte_for_byte\n";
    let local_nested_bytes = b"LOCAL_NESTED_SECRET=must_survive_nested\n";
    fs::write(repo_dir.join(".env"), local_env_bytes).expect("write ignored .env");
    fs::create_dir_all(repo_dir.join("nested")).expect("create nested dir on main");
    fs::write(
        repo_dir.join("nested").join("local.env"),
        local_nested_bytes,
    )
    .expect("write ignored nested/local.env");

    let head_before = run_readonly_git_probe(repo_dir, probe_iso.path(), &["rev-parse", "HEAD"]);
    let index_before = run_readonly_git_probe(repo_dir, probe_iso.path(), &["ls-files", "--stage"]);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            repo_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p0-01"),
            None,
        )
        .await
        .expect("open repo for P0-01");
        let repo_id = snap.repo_id.clone();
        state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P0-01")
            .set_git_env_overrides(build_isolated_extra_envs(probe_iso.path(), None));

        // 1. Checkout 覆盖忽略文件 -> 必须返回 RepoConflict 且保留本地字节、HEAD 与 Index
        let co_err = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/heads/feat/tracked-env".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r2-p0-01-checkout".to_string(),
                expected_state_version: snap.state_version,
            },
        )
        .await
        .expect_err("checkout must refuse overwriting ignored local files");
        assert_eq!(co_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read(repo_dir.join(".env")).expect("read .env after checkout"),
            local_env_bytes
        );
        assert_eq!(
            fs::read(repo_dir.join("nested").join("local.env"))
                .expect("read nested/local.env after checkout"),
            local_nested_bytes
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["rev-parse", "HEAD"]),
            head_before
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["ls-files", "--stage"]),
            index_before
        );

        // 2. BranchCreate(checkout_after_create=true) 覆盖忽略文件 -> 必须失败且保留本地字节、HEAD、Index 与不切出新分支
        let snap_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh after checkout reject");
        let create_err = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_id.clone(),
                name: "feat/new-from-tracked".to_string(),
                start_point: Some("refs/heads/feat/tracked-env".to_string()),
                checkout_after_create: true,
                operation_id: "op-r2-p0-01-branch-create".to_string(),
                expected_state_version: snap_2.state_version,
            },
        )
        .await
        .expect_err(
            "branch_create(checkout_after_create=true) must refuse overwriting ignored files",
        );
        assert_eq!(create_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read(repo_dir.join(".env")).expect("read .env after branch_create"),
            local_env_bytes
        );
        assert_eq!(
            fs::read(repo_dir.join("nested").join("local.env"))
                .expect("read nested/local.env after branch_create"),
            local_nested_bytes
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["rev-parse", "HEAD"]),
            head_before
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["ls-files", "--stage"]),
            index_before
        );
        assert!(!readonly_git_ref_exists(
            repo_dir,
            probe_iso.path(),
            "refs/heads/feat/new-from-tracked"
        ));

        // 3. Merge 覆盖忽略文件 -> 必须返回 RepoConflict 且保留本地字节、HEAD 与 Index
        let snap_3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh after branch_create reject");
        let merge_err = commands::repo_merge_branch_in_state(
            &state,
            MergeBranchRequest {
                repo_id: repo_id.clone(),
                source_ref: "refs/heads/feat/tracked-env".to_string(),
                no_fast_forward: false,
                operation_id: "op-r2-p0-01-merge".to_string(),
                expected_state_version: snap_3.state_version,
            },
        )
        .await
        .expect_err("merge_branch must refuse overwriting ignored local files");
        assert_eq!(merge_err.code, AppErrorCode::RepoConflict);
        assert_eq!(
            fs::read(repo_dir.join(".env")).expect("read .env after merge"),
            local_env_bytes
        );
        assert_eq!(
            fs::read(repo_dir.join("nested").join("local.env"))
                .expect("read nested/local.env after merge"),
            local_nested_bytes
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["rev-parse", "HEAD"]),
            head_before
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["ls-files", "--stage"]),
            index_before
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P0-02：强删分支绑定确认目标 OID 的原子保护（目标 OID 变化时拒绝删除并要求重新确认）、
/// 未合并安全删保护、linked worktree 占用分支保护与提供最新 OID 后成功删除。
#[test]
fn regression_11c_r2_p0_02_force_delete_expected_oid_and_worktree_guard() {
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p0-02");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p0-02-probe");
    let dual = DualCloneFixture::new("11c-r2-p0-02");
    let repo_dir = dual.clone_a_path();

    // 构造未合并分支 feat/delete-guard，初始提交 OID X，随后由外部更新至新提交 OID Y
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["checkout", "-b", "feat/delete-guard"],
    );
    let oid_x = dual.commit_in_a("del_x.txt", b"initial unmerged x\n", "feat: commit X");
    let oid_y = dual.commit_in_a("del_y.txt", b"newer unmerged y\n", "feat: commit Y");
    assert_ne!(oid_x, oid_y);
    run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "main"]);

    // 额外构造被 linked worktree 占用的分支 feat/wt-occupied
    let linked_wt_dir = dual.work_root().join("r2-p0-02-linked-wt");
    let linked_wt_str = linked_wt_dir.to_string_lossy().into_owned();
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["worktree", "add", "-b", "feat/wt-occupied", &linked_wt_str],
    );
    let wt_oid = run_readonly_git_probe(
        repo_dir,
        probe_iso.path(),
        &["rev-parse", "refs/heads/feat/wt-occupied"],
    );

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            repo_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p0-02"),
            None,
        )
        .await
        .expect("open repo for P0-02");
        let repo_id = snap.repo_id.clone();
        state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P0-02")
            .set_git_env_overrides(build_isolated_extra_envs(probe_iso.path(), None));

        // 1. 传入过期的 expected_oid=Some(X) 执行 force=true 删除 -> 必须返回 StaleState 且保留指向 Y 的分支
        let stale_err = commands::repo_branch_delete_in_state(
            &state,
            BranchDeleteRequest {
                repo_id: repo_id.clone(),
                name: "refs/heads/feat/delete-guard".to_string(),
                force: true,
                operation_id: "op-r2-p0-02-stale-oid".to_string(),
                expected_state_version: snap.state_version,
                expected_oid: Some(oid_x.clone()),
            },
        )
        .await
        .expect_err("force delete with stale expected_oid must be rejected");
        assert_eq!(stale_err.code, AppErrorCode::StaleState);
        let stale_details = stale_err
            .details
            .as_ref()
            .expect("StaleState error for changed OID must include details");
        assert_eq!(
            stale_details
                .get("reason")
                .and_then(serde_json::Value::as_str),
            Some("branch_target_oid_changed")
        );
        assert_eq!(
            stale_details
                .get("requiresReconfirmation")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        assert_eq!(
            run_readonly_git_probe(
                repo_dir,
                probe_iso.path(),
                &["rev-parse", "refs/heads/feat/delete-guard"]
            ),
            oid_y,
            "branch updated to Y must survive stale-OID delete attempt"
        );

        // 2. 传入最新 OID Y 但 force=false（未合并分支）-> 必须拒绝删除并保留分支
        let snap_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before unmerged safe delete");
        let unmerged_err = commands::repo_branch_delete_in_state(
            &state,
            BranchDeleteRequest {
                repo_id: repo_id.clone(),
                name: "refs/heads/feat/delete-guard".to_string(),
                force: false,
                operation_id: "op-r2-p0-02-unmerged-safe".to_string(),
                expected_state_version: snap_2.state_version,
                expected_oid: Some(oid_y.clone()),
            },
        )
        .await
        .expect_err("non-force delete of unmerged branch with expected_oid must fail");
        assert!(matches!(
            unmerged_err.code,
            AppErrorCode::GitCliFailed | AppErrorCode::InvalidInput | AppErrorCode::RepoConflict
        ));
        assert!(readonly_git_ref_exists(
            repo_dir,
            probe_iso.path(),
            "refs/heads/feat/delete-guard"
        ));

        // 3. 被 linked worktree 占用的分支即使传正确 OID 与 force=true 也必须拒绝删除
        let snap_3 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before worktree occupied delete");
        let wt_err = commands::repo_branch_delete_in_state(
            &state,
            BranchDeleteRequest {
                repo_id: repo_id.clone(),
                name: "refs/heads/feat/wt-occupied".to_string(),
                force: true,
                operation_id: "op-r2-p0-02-wt-occupied".to_string(),
                expected_state_version: snap_3.state_version,
                expected_oid: Some(wt_oid.clone()),
            },
        )
        .await
        .expect_err("deleting branch checked out in linked worktree must be rejected");
        assert!(matches!(
            wt_err.code,
            AppErrorCode::InvalidInput | AppErrorCode::GitCliFailed | AppErrorCode::RepoConflict
        ));
        assert!(readonly_git_ref_exists(
            repo_dir,
            probe_iso.path(),
            "refs/heads/feat/wt-occupied"
        ));

        // 4. 提供最新确认 OID Y 且 force=true -> 原子删除成功
        let snap_4 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before fresh-OID force delete");
        let deleted = commands::repo_branch_delete_in_state(
            &state,
            BranchDeleteRequest {
                repo_id: repo_id.clone(),
                name: "refs/heads/feat/delete-guard".to_string(),
                force: true,
                operation_id: "op-r2-p0-02-fresh-oid-delete".to_string(),
                expected_state_version: snap_4.state_version,
                expected_oid: Some(oid_y),
            },
        )
        .await
        .expect("force delete with matching latest expected_oid must succeed");
        assert!(!deleted
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/delete-guard"));
        assert!(!readonly_git_ref_exists(
            repo_dir,
            probe_iso.path(),
            "refs/heads/feat/delete-guard"
        ));

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P0-03：双可写 bare 远端工作流（branch.main.remote=upstream、branch.main.pushRemote=fork 以及 remote.pushDefault=fork），
/// 普通 Push（remote_name=None）必须将提交准确推送到 fork，而 upstream 的 OID 保持原值零变动。
#[test]
fn regression_11c_r2_p0_03_dual_writable_remotes_push_remote_priority() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p0-03");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let work_guard = ExclusiveTempDir::new_or_panic("turret-11c-r2-p0-03-work");
    let upstream_bare = BareRemoteFixture::new("11c-r2-p0-03-upstream");
    let fork_bare = BareRemoteFixture::new("11c-r2-p0-03-fork");
    let repo_dir = work_guard.path().join("local-repo");
    fs::create_dir_all(&repo_dir).expect("create local repo dir");

    run_isolated_git_setup(&repo_dir, work_guard.path(), &["init", "-b", "main"]);
    configure_local_test_identity(&repo_dir, work_guard.path());
    fs::write(repo_dir.join("base.txt"), b"dual remote baseline\n").expect("write base.txt");
    run_isolated_git_setup(&repo_dir, work_guard.path(), &["add", "base.txt"]);
    run_isolated_git_setup(
        &repo_dir,
        work_guard.path(),
        &["commit", "-m", "chore: baseline"],
    );
    let base_oid = run_readonly_git_probe(&repo_dir, work_guard.path(), &["rev-parse", "HEAD"]);

    let upstream_url = upstream_bare.file_url();
    let fork_url = fork_bare.file_url();
    run_isolated_git_setup(
        &repo_dir,
        work_guard.path(),
        &["remote", "add", "upstream", &upstream_url],
    );
    run_isolated_git_setup(
        &repo_dir,
        work_guard.path(),
        &["remote", "add", "fork", &fork_url],
    );
    run_isolated_git_setup(
        &repo_dir,
        work_guard.path(),
        &["push", "-u", "upstream", "main"],
    );
    run_isolated_git_setup(&repo_dir, work_guard.path(), &["push", "fork", "main"]);
    run_isolated_git_setup(
        &repo_dir,
        work_guard.path(),
        &["config", "--local", "branch.main.pushRemote", "fork"],
    );

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap_0 = commands::repo_open_in_state(
            &state,
            repo_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p0-03"),
            None,
        )
        .await
        .expect("open dual remote repo");
        let repo_id = snap_0.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P0-03");
        let extra_envs = build_isolated_extra_envs(work_guard.path(), None);

        // 1. branch.main.pushRemote=fork 优先级高于 branch.main.remote=upstream
        fs::write(repo_dir.join("fork_only_1.txt"), b"must go to fork 1\n")
            .expect("write fork_only_1.txt");
        run_isolated_git_setup(&repo_dir, work_guard.path(), &["add", "fork_only_1.txt"]);
        run_isolated_git_setup(
            &repo_dir,
            work_guard.path(),
            &["commit", "-m", "feat: push via branch.pushRemote"],
        );
        let commit_1 = run_readonly_git_probe(&repo_dir, work_guard.path(), &["rev-parse", "HEAD"]);
        let snap_1 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before push 1");

        let push_1 = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-r2-p0-03-push-1".to_string(),
                expected_state_version: snap_1.state_version,
            },
            |_| {},
            &extra_envs,
            None,
        )
        .await
        .expect("ordinary push with branch.main.pushRemote=fork must succeed");
        assert!(!push_1.rejected_non_fast_forward);
        assert_eq!(
            fork_bare.ref_oid("refs/heads/main").as_deref(),
            Some(commit_1.as_str()),
            "fork remote must receive commit_1"
        );
        assert_eq!(
            upstream_bare.ref_oid("refs/heads/main").as_deref(),
            Some(base_oid.as_str()),
            "upstream remote OID must remain completely untouched"
        );

        // 2. 移除 branch.main.pushRemote 后回退至 remote.pushDefault=fork，仍严禁误推到 upstream
        run_isolated_git_setup(
            &repo_dir,
            work_guard.path(),
            &["config", "--local", "--unset", "branch.main.pushRemote"],
        );
        run_isolated_git_setup(
            &repo_dir,
            work_guard.path(),
            &["config", "--local", "remote.pushDefault", "fork"],
        );
        fs::write(repo_dir.join("fork_only_2.txt"), b"must go to fork 2\n")
            .expect("write fork_only_2.txt");
        run_isolated_git_setup(&repo_dir, work_guard.path(), &["add", "fork_only_2.txt"]);
        run_isolated_git_setup(
            &repo_dir,
            work_guard.path(),
            &["commit", "-m", "feat: push via remote.pushDefault"],
        );
        let commit_2 = run_readonly_git_probe(&repo_dir, work_guard.path(), &["rev-parse", "HEAD"]);
        let snap_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before push 2");

        let push_2 = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-r2-p0-03-push-2".to_string(),
                expected_state_version: snap_2.state_version,
            },
            |_| {},
            &extra_envs,
            None,
        )
        .await
        .expect("ordinary push with remote.pushDefault=fork must succeed");
        assert!(!push_2.rejected_non_fast_forward);
        assert_eq!(
            fork_bare.ref_oid("refs/heads/main").as_deref(),
            Some(commit_2.as_str()),
            "fork remote must receive commit_2"
        );
        assert_eq!(
            upstream_bare.ref_oid("refs/heads/main").as_deref(),
            Some(base_oid.as_str()),
            "upstream remote OID must still remain untouched"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P1-01：本地分支 work 跟踪异名上游 upstream/main（同时远端存在不同内容的 upstream/work），
/// 普通 Pull（remote_name=None, branch_name=None）必须合入 upstream/main 而非 upstream/work。
#[test]
fn regression_11c_r2_p1_01_heterogeneous_upstream_pull_no_args() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p1-01");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let work_guard = ExclusiveTempDir::new_or_panic("turret-11c-r2-p1-01-work");
    let upstream_bare = BareRemoteFixture::new("11c-r2-p1-01-upstream");
    let seed_dir = work_guard.path().join("seed");
    let client_dir = work_guard.path().join("client");
    fs::create_dir_all(&seed_dir).expect("create seed dir");

    run_isolated_git_setup(&seed_dir, work_guard.path(), &["init", "-b", "main"]);
    configure_local_test_identity(&seed_dir, work_guard.path());
    fs::write(seed_dir.join("base.txt"), b"base\n").expect("write base.txt");
    run_isolated_git_setup(&seed_dir, work_guard.path(), &["add", "base.txt"]);
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["commit", "-m", "chore: initial main"],
    );
    let upstream_url = upstream_bare.file_url();
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["remote", "add", "upstream", &upstream_url],
    );
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["push", "-u", "upstream", "main"],
    );

    // 在远端创建不同内容的 work 分支
    run_isolated_git_setup(&seed_dir, work_guard.path(), &["checkout", "-b", "work"]);
    fs::write(
        seed_dir.join("from_upstream_work_wrong.txt"),
        b"WRONG BRANCH CONTENT\n",
    )
    .expect("write wrong work file");
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["add", "from_upstream_work_wrong.txt"],
    );
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["commit", "-m", "feat(work): wrong branch commit"],
    );
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["push", "-u", "upstream", "work"],
    );

    // 克隆 client 并设置本地分支 work 跟踪 upstream/main
    let client_str = strip_windows_verbatim_prefix(&client_dir)
        .to_string_lossy()
        .into_owned();
    run_isolated_git_setup(
        work_guard.path(),
        work_guard.path(),
        &["clone", "-o", "upstream", &upstream_url, &client_str],
    );
    configure_local_test_identity(&client_dir, work_guard.path());
    run_isolated_git_setup(
        &client_dir,
        work_guard.path(),
        &["checkout", "-b", "work", "--track", "upstream/main"],
    );
    assert_eq!(
        run_readonly_git_probe(
            &client_dir,
            work_guard.path(),
            &["config", "--get", "branch.work.merge"]
        ),
        "refs/heads/main"
    );

    // 远端 upstream/main 推进新提交
    run_isolated_git_setup(&seed_dir, work_guard.path(), &["checkout", "main"]);
    fs::write(
        seed_dir.join("from_upstream_main.txt"),
        b"EXPECTED FROM UPSTREAM MAIN\n",
    )
    .expect("write upstream main file");
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["add", "from_upstream_main.txt"],
    );
    run_isolated_git_setup(
        &seed_dir,
        work_guard.path(),
        &["commit", "-m", "feat(main): expected upstream commit"],
    );
    run_isolated_git_setup(&seed_dir, work_guard.path(), &["push", "upstream", "main"]);
    let expected_main_oid = upstream_bare
        .ref_oid("refs/heads/main")
        .expect("upstream main OID");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            client_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p1-01"),
            None,
        )
        .await
        .expect("open heterogeneous upstream repo");
        let repo_id = snap.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P1-01");
        let extra_envs = build_isolated_extra_envs(work_guard.path(), None);

        let pull_resp = pull_remote_with_env(
            &handle,
            PullRequest {
                repo_id: repo_id.clone(),
                remote_name: None,
                branch_name: None,
                strategy: PullStrategy::Merge,
                auth_mode: SyncAuthMode::ForegroundInteractive,
                operation_id: "op-r2-p1-01-pull-no-args".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
            &extra_envs,
            None,
        )
        .await
        .expect("ordinary pull without explicit remote/branch must succeed");
        assert!(!pull_resp.has_conflicts);
        assert_eq!(
            pull_resp.snapshot.head_oid.as_deref(),
            Some(expected_main_oid.as_str()),
            "local branch work tracking upstream/main must pull upstream/main"
        );
        assert!(
            client_dir.join("from_upstream_main.txt").is_file(),
            "pulled worktree must contain upstream/main file"
        );
        assert!(
            !client_dir.join("from_upstream_work_wrong.txt").exists(),
            "pulled worktree must NEVER integrate unrelated upstream/work"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P1-02：仓库同时存在同名本地分支 `refs/heads/release` 与指向不同提交的标签 `refs/tags/release`，
/// 使用完整引用 `refs/heads/release` 执行 BranchCreate / Checkout / Merge / Rebase 均必须命中分支提交而非标签提交。
#[test]
fn regression_11c_r2_p1_02_ambiguous_same_name_branch_and_tag() {
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p1-02");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p1-02-probe");
    let dual = DualCloneFixture::new("11c-r2-p1-02");
    let repo_dir = dual.clone_a_path();

    // 构造标签提交（tag_oid）并打 refs/tags/release，再删辅助分支
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["checkout", "-b", "tmp/tag-seed"],
    );
    let tag_oid = dual.commit_in_a("from_tag.txt", b"tag commit\n", "chore: tag target");
    run_isolated_git_setup(repo_dir, probe_iso.path(), &["tag", "release", &tag_oid]);
    run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "main"]);
    run_isolated_git_setup(
        repo_dir,
        probe_iso.path(),
        &["branch", "-D", "tmp/tag-seed"],
    );

    // 构造同名分支 refs/heads/release 指向不同提交（branch_oid）
    run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "-b", "release"]);
    let branch_oid = dual.commit_in_a(
        "from_branch.txt",
        b"branch commit\n",
        "feat: branch release target",
    );
    assert_ne!(branch_oid, tag_oid);
    run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "main"]);

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            repo_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p1-02"),
            None,
        )
        .await
        .expect("open ambiguous ref repo");
        let repo_id = snap.repo_id.clone();
        state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P1-02")
            .set_git_env_overrides(build_isolated_extra_envs(probe_iso.path(), None));

        // 1. BranchCreate(start_point = refs/heads/release) -> 必须指向 branch_oid
        let created = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_id.clone(),
                name: "feat/from-release-branch".to_string(),
                start_point: Some("refs/heads/release".to_string()),
                checkout_after_create: false,
                operation_id: "op-r2-p1-02-create".to_string(),
                expected_state_version: snap.state_version,
            },
        )
        .await
        .expect("branch_create from refs/heads/release must succeed");
        assert_eq!(
            run_readonly_git_probe(
                repo_dir,
                probe_iso.path(),
                &["rev-parse", "refs/heads/feat/from-release-branch"]
            ),
            branch_oid,
            "start_point refs/heads/release must resolve to branch_oid, not tag_oid"
        );

        // 2. Checkout(target_ref = refs/heads/release) -> 必须附着到分支 release 且指向 branch_oid
        let checked_out = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/heads/release".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r2-p1-02-checkout".to_string(),
                expected_state_version: created.snapshot.state_version,
            },
        )
        .await
        .expect("checkout refs/heads/release must succeed");
        assert_eq!(checked_out.snapshot.head_kind, HeadKind::Normal);
        assert_eq!(checked_out.snapshot.head_branch.as_deref(), Some("release"));
        assert_eq!(
            checked_out.snapshot.head_oid.as_deref(),
            Some(branch_oid.as_str())
        );

        // 3. 切回 main 后 Merge(source_ref = refs/heads/release, no_fast_forward = true) -> 第二父必为 branch_oid
        let back_main = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/heads/main".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r2-p1-02-back-main".to_string(),
                expected_state_version: checked_out.snapshot.state_version,
            },
        )
        .await
        .expect("checkout refs/heads/main");
        let merged = commands::repo_merge_branch_in_state(
            &state,
            MergeBranchRequest {
                repo_id: repo_id.clone(),
                source_ref: "refs/heads/release".to_string(),
                no_fast_forward: true,
                operation_id: "op-r2-p1-02-merge".to_string(),
                expected_state_version: back_main.snapshot.state_version,
            },
        )
        .await
        .expect("merge refs/heads/release must succeed");
        let merge_parents = dual.commit_parents(CloneSide::CloneA, "HEAD");
        assert_eq!(merge_parents.len(), 2);
        assert_eq!(
            merge_parents[1], branch_oid,
            "merge source refs/heads/release must merge branch_oid, not tag_oid"
        );
        assert!(repo_dir.join("from_branch.txt").is_file());
        assert!(!repo_dir.join("from_tag.txt").exists());

        // 4. 在独立分支 Rebase(onto_ref = refs/heads/release) -> 父提交必为 branch_oid
        let base_for_rb =
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["rev-parse", "HEAD~1"]);
        let rb_br = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_id.clone(),
                name: "feat/rebase-onto-release".to_string(),
                start_point: Some(base_for_rb),
                checkout_after_create: true,
                operation_id: "op-r2-p1-02-rb-br".to_string(),
                expected_state_version: merged.snapshot.state_version,
            },
        )
        .await
        .expect("create branch for rebase");
        assert_eq!(
            rb_br.snapshot.head_branch.as_deref(),
            Some("feat/rebase-onto-release")
        );
        let _ = dual.commit_in_a("rb_work.txt", b"work to rebase\n", "feat: rebase work");
        let snap_before_rb = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before rebase");
        let rebased = commands::repo_rebase_branch_in_state(
            &state,
            RebaseBranchRequest {
                repo_id: repo_id.clone(),
                onto_ref: "refs/heads/release".to_string(),
                operation_id: "op-r2-p1-02-rebase".to_string(),
                expected_state_version: snap_before_rb.state_version,
            },
        )
        .await
        .expect("rebase onto refs/heads/release must succeed");
        assert_eq!(rebased.snapshot.operation_kind, RepoOperationKind::None);
        assert_eq!(
            dual.commit_parents(CloneSide::CloneA, "HEAD"),
            vec![branch_oid],
            "rebase onto refs/heads/release must rebase onto branch_oid, not tag_oid"
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P1-03：当 `no_fast_forward: false` 时，后端不传 `--ff` 覆盖仓库配置，
/// 严格遵循本地 `merge.ff=false` 与 `merge.ff=only`。
#[test]
fn regression_11c_r2_p1_03_merge_respects_repo_merge_ff_config() {
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p1-03");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p1-03-probe");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        // 1. merge.ff = false：即使是可快进历史，no_fast_forward=false 也必须尊重仓库配置生成双父合并提交
        {
            let dual = DualCloneFixture::new("11c-r2-p1-03-ff-false");
            let repo_dir = dual.clone_a_path();
            run_isolated_git_setup(
                repo_dir,
                probe_iso.path(),
                &["config", "--local", "merge.ff", "false"],
            );
            run_isolated_git_setup(
                repo_dir,
                probe_iso.path(),
                &["checkout", "-b", "feat/ff-candidate"],
            );
            let _ = dual.commit_in_a("ff_cand.txt", b"candidate\n", "feat: ff candidate");
            run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "main"]);

            let snap = commands::repo_open_in_state(
                &state,
                repo_dir.to_string_lossy().into_owned(),
                Some("win-11c-r2-p1-03-a"),
                None,
            )
            .await
            .expect("open merge.ff=false repo");
            state
                .repo_manager
                .get_handle(&snap.repo_id)
                .expect("handle for P1-03 ff=false")
                .set_git_env_overrides(build_isolated_extra_envs(probe_iso.path(), None));
            let merged = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: snap.repo_id.clone(),
                    source_ref: "refs/heads/feat/ff-candidate".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r2-p1-03-ff-false".to_string(),
                    expected_state_version: snap.state_version,
                },
            )
            .await
            .expect("merge under merge.ff=false must succeed with merge commit");
            assert_eq!(merged.snapshot.operation_kind, RepoOperationKind::None);
            assert_eq!(
                dual.commit_parents(CloneSide::CloneA, "HEAD").len(),
                2,
                "merge.ff=false must produce a 2-parent merge commit when no_fast_forward=false"
            );
            let _ = commands::repo_close_in_state(&state, snap.repo_id).await;
        }

        // 2. merge.ff = only：分叉历史不可快进时，no_fast_forward=false 必须尊重仓库配置拒绝合并
        {
            let dual = DualCloneFixture::new("11c-r2-p1-03-ff-only");
            let repo_dir = dual.clone_a_path();
            run_isolated_git_setup(
                repo_dir,
                probe_iso.path(),
                &["config", "--local", "merge.ff", "only"],
            );
            run_isolated_git_setup(
                repo_dir,
                probe_iso.path(),
                &["checkout", "-b", "feat/diverged-ff-only"],
            );
            let _ = dual.commit_in_a("div_feat.txt", b"feat\n", "feat: diverged branch");
            run_isolated_git_setup(repo_dir, probe_iso.path(), &["checkout", "main"]);
            let main_head = dual.commit_in_a("div_main.txt", b"main\n", "feat: diverged main");

            let snap = commands::repo_open_in_state(
                &state,
                repo_dir.to_string_lossy().into_owned(),
                Some("win-11c-r2-p1-03-b"),
                None,
            )
            .await
            .expect("open merge.ff=only repo");
            state
                .repo_manager
                .get_handle(&snap.repo_id)
                .expect("handle for P1-03 ff=only")
                .set_git_env_overrides(build_isolated_extra_envs(probe_iso.path(), None));
            let err = commands::repo_merge_branch_in_state(
                &state,
                MergeBranchRequest {
                    repo_id: snap.repo_id.clone(),
                    source_ref: "refs/heads/feat/diverged-ff-only".to_string(),
                    no_fast_forward: false,
                    operation_id: "op-r2-p1-03-ff-only".to_string(),
                    expected_state_version: snap.state_version,
                },
            )
            .await
            .expect_err("merge under merge.ff=only must fail for diverged branches");
            assert_eq!(err.code, AppErrorCode::GitCliFailed);
            assert_eq!(
                run_readonly_git_probe(repo_dir, probe_iso.path(), &["rev-parse", "HEAD"]),
                main_head,
                "rejected merge.ff=only must keep main HEAD intact"
            );
            let _ = commands::repo_close_in_state(&state, snap.repo_id).await;
        }
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P1-04：验证 `post-checkout` Hook 非零退出返回 `HookFailed` + `writeSucceeded=true` 且 HEAD 已真实切换，
/// 以及 `mark_post_write_refresh_failure` 标记 `needsRecovery=true` 后在恢复前拒绝后续写操作。
#[test]
fn regression_11c_r2_p1_04_post_checkout_hook_failure_and_refresh_recovery_block() {
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p1-04");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p1-04-probe");
    let dual = DualCloneFixture::new("11c-r2-p1-04");
    let repo_dir = dual.clone_a_path();

    run_isolated_git_setup(repo_dir, probe_iso.path(), &["branch", "feat/hook-target"]);

    let post_checkout_hook = repo_dir.join(".git").join("hooks").join("post-checkout");
    fs::write(
        &post_checkout_hook,
        b"#!/bin/sh\necho \"post-checkout hook failed after switch\" >&2\nexit 1\n",
    )
    .expect("write post-checkout hook");
    set_executable_permissions(&post_checkout_hook).expect("chmod post-checkout");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            repo_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p1-04"),
            None,
        )
        .await
        .expect("open repo for P1-04");
        let repo_id = snap.repo_id.clone();
        state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P1-04")
            .set_git_env_overrides(build_isolated_extra_envs(probe_iso.path(), None));

        // 1. post-checkout Hook 失败但 HEAD 已切换 -> HookFailed + writeSucceeded=true + hookName="post-checkout"
        let hook_err = commands::repo_checkout_ref_in_state(
            &state,
            CheckoutRefRequest {
                repo_id: repo_id.clone(),
                target_ref: "refs/heads/feat/hook-target".to_string(),
                intent: RefSelectionIntent::Checkout,
                operation_id: "op-r2-p1-04-post-checkout-hook".to_string(),
                expected_state_version: snap.state_version,
            },
        )
        .await
        .expect_err("checkout with failing post-checkout hook must return HookFailed");
        assert_eq!(hook_err.code, AppErrorCode::HookFailed);
        let details = hook_err
            .details
            .as_ref()
            .expect("post-checkout HookFailed must carry structured details");
        assert_eq!(
            details
                .get("writeSucceeded")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "post-checkout failure after HEAD change must report writeSucceeded=true: {details:?}"
        );
        assert_eq!(
            details
                .get("hookFailed")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "post-checkout failure must report hookFailed=true: {details:?}"
        );
        assert_eq!(
            details.get("hookName").and_then(serde_json::Value::as_str),
            Some("post-checkout"),
            "post-checkout failure must identify hookName='post-checkout': {details:?}"
        );
        assert_eq!(
            run_readonly_git_probe(repo_dir, probe_iso.path(), &["symbolic-ref", "HEAD"]),
            "refs/heads/feat/hook-target",
            "HEAD must actually have switched before post-checkout ran"
        );
        fs::remove_file(&post_checkout_hook).expect("remove post-checkout hook");

        // 2. 写后刷新/refs 失败标记 needsRecovery -> 恢复前阻止后续写操作，恢复后放行
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P1-04 recovery");
        let (marked_state_ver, _marked_idx_ver) = handle.mark_post_write_refresh_failure(
            "op-r2-p1-04-simulated-refs-fail",
            &AppError::io_error("simulated post-write refs refresh failure"),
        );

        let blocked_err = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_id.clone(),
                name: "feat/blocked-before-recovery".to_string(),
                start_point: None,
                checkout_after_create: false,
                operation_id: "op-r2-p1-04-blocked-write".to_string(),
                expected_state_version: marked_state_ver,
            },
        )
        .await
        .expect_err("subsequent branch write must be blocked while needsRecovery=true");
        let blocked_details = blocked_err
            .details
            .as_ref()
            .expect("recovery-blocked error must carry details");
        assert_eq!(
            blocked_details
                .get("needsRecovery")
                .and_then(serde_json::Value::as_bool),
            Some(true),
            "blocked write error must indicate needsRecovery=true: {blocked_details:?}"
        );
        assert!(!readonly_git_ref_exists(
            repo_dir,
            probe_iso.path(),
            "refs/heads/feat/blocked-before-recovery"
        ));

        // 执行恢复后后续分支写操作正常放行
        let recovered_snap = handle
            .recover_snapshot(None)
            .await
            .expect("recover_snapshot must succeed and clear needs_recovery");
        let created_after_recovery = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_id.clone(),
                name: "feat/after-recovery-ok".to_string(),
                start_point: None,
                checkout_after_create: false,
                operation_id: "op-r2-p1-04-after-recovery".to_string(),
                expected_state_version: recovered_snap.state_version,
            },
        )
        .await
        .expect("branch write must succeed after recover_snapshot");
        assert!(created_after_recovery
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/after-recovery-ok"));

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P1-06 & C-R1-P1-08：验证原生菜单白名单放行 `branch.new` / `branch.checkout`（仍拦截未交付项），
/// 且提前取消记录严格绑定 `(repo_id, session_generation)`，仓库 A 的提前取消绝不误杀仓库 B 的同 ID 操作。
#[test]
fn regression_11c_r2_p1_06_p1_08_native_menu_branch_actions_and_cross_repo_pre_cancel_isolation() {
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p1-06-08");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p1-06-08-probe");
    let dual_a = DualCloneFixture::new("11c-r2-p1-08-a");
    let dual_b = DualCloneFixture::new("11c-r2-p1-08-b");

    // 1. P1-06：原生菜单分发白名单必须放行 branch.new 与 branch.checkout，继续拦截 view.stashes 与 remote.manage
    let windows = [
        ActionTargetWindow {
            label: "win-r2-menu-a".to_string(),
            focused: true,
        },
        ActionTargetWindow {
            label: "win-r2-menu-b".to_string(),
            focused: false,
        },
    ];
    for allowed_action in ["branch.new", "branch.checkout"] {
        let mut delivered = Vec::new();
        let outcome =
            handle_native_menu_event_to_targets(allowed_action, &windows, |label, env| {
                delivered.push((label.to_string(), env.payload.action_id.clone()));
                Ok(())
            })
            .expect("native menu dispatch for delivered branch action must succeed");
        let delivery = outcome.unwrap_or_else(|| {
            panic!("native menu whitelist must allow '{allowed_action}', but it was blocked")
        });
        assert_eq!(
            delivery.target_window_label.as_deref(),
            Some("win-r2-menu-a")
        );
        assert_eq!(
            delivered,
            vec![("win-r2-menu-a".to_string(), allowed_action.to_string())]
        );
    }
    for blocked_action in ["view.stashes", "remote.manage"] {
        let mut delivered = Vec::new();
        let outcome =
            handle_native_menu_event_to_targets(blocked_action, &windows, |label, env| {
                delivered.push((label.to_string(), env.payload.action_id.clone()));
                Ok(())
            })
            .expect("blocked native menu check must not error");
        assert!(
            outcome.is_none() && delivered.is_empty(),
            "undelivered native menu action '{blocked_action}' must remain blocked"
        );
    }

    // 2. P1-08：跨仓提前取消记录严格隔离，仓库 A 的预取消绝不被仓库 B 同 ID 操作误消费
    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);

        let snap_a = commands::repo_open_in_state(
            &state,
            dual_a.clone_a_path().to_string_lossy().into_owned(),
            Some("win-r2-p1-08-a"),
            None,
        )
        .await
        .expect("open repo A");
        let snap_b = commands::repo_open_in_state(
            &state,
            dual_b.clone_a_path().to_string_lossy().into_owned(),
            Some("win-r2-p1-08-b"),
            None,
        )
        .await
        .expect("open repo B");
        let repo_a_id = snap_a.repo_id.clone();
        let repo_b_id = snap_b.repo_id.clone();
        assert_ne!(repo_a_id, repo_b_id);

        let shared_op_id = "op-r2-p1-08-cross-repo-pre-cancel-shared";
        let pre_cancel_status = cancel_repo_operation(shared_op_id, Some(&repo_a_id))
            .expect("recording pre-cancel for repo A must succeed");
        assert_eq!(pre_cancel_status, OperationCancelStatus::RecordedPreCancel);

        // 仓库 B 使用相同 operation_id 执行写操作 -> 必须正常成功，绝不被仓库 A 的提前取消误杀
        let b_res = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_b_id.clone(),
                name: "feat/r2-repo-b-survives".to_string(),
                start_point: None,
                checkout_after_create: false,
                operation_id: shared_op_id.to_string(),
                expected_state_version: snap_b.state_version,
            },
        )
        .await
        .expect("repo B operation with same operation_id must NOT be killed by repo A pre-cancel");
        assert!(b_res
            .refs
            .local_branches
            .iter()
            .any(|b| b.short_name == "feat/r2-repo-b-survives"));
        assert!(readonly_git_ref_exists(
            dual_b.clone_a_path(),
            probe_iso.path(),
            "refs/heads/feat/r2-repo-b-survives"
        ));

        // 仓库 A 自身随后使用该 operation_id -> 准确命中自己的提前取消记录返回 Cancelled
        let a_err = commands::repo_branch_create_in_state(
            &state,
            BranchCreateRequest {
                repo_id: repo_a_id.clone(),
                name: "feat/r2-repo-a-pre-cancelled".to_string(),
                start_point: None,
                checkout_after_create: false,
                operation_id: shared_op_id.to_string(),
                expected_state_version: snap_a.state_version,
            },
        )
        .await
        .expect_err("repo A operation must still honor its own pre-cancel record");
        assert_eq!(a_err.code, AppErrorCode::Cancelled);
        assert!(!readonly_git_ref_exists(
            dual_a.clone_a_path(),
            probe_iso.path(),
            "refs/heads/feat/r2-repo-a-pre-cancelled"
        ));

        let _ = commands::repo_close_in_state(&state, repo_a_id).await;
        let _ = commands::repo_close_in_state(&state, repo_b_id).await;
    });

    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P1-15：仓库已处于 Merge 冲突态时执行成功 Fetch，
/// 返回 `has_conflicts == false`（绝不把既有仓库冲突混淆为本次 Fetch 冲突）且正常更新远端追踪引用。
#[test]
fn regression_11c_r2_p1_15_fetch_success_with_existing_merge_conflict() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p1-15");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let probe_iso = ExclusiveTempDir::new_or_panic("turret-11c-r2-p1-15-probe");
    let dual = DualCloneFixture::new("11c-r2-p1-15");
    let _ = dual.setup_diverged_conflict("shared_p1_15.txt");

    // 先在 clone_a 制造并保留真实 Merge 冲突现场
    let pull_conflict_out = dual.pull_a_merge();
    assert!(
        pull_conflict_out.is_err(),
        "setup must enter real merge conflict state"
    );

    // 远端再推送一笔新提交，供冲突期间执行成功 Fetch 拉取
    let new_remote_oid = dual.commit_in_b(
        "remote_after_conflict.txt",
        b"fresh remote commit during existing conflict\n",
        "feat(b): new commit while clone_a is merging",
    );
    dual.push_b().expect("push new commit from clone_b");

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            dual.clone_a_path().to_string_lossy().into_owned(),
            Some("win-11c-r2-p1-15"),
            None,
        )
        .await
        .expect("open repo in existing merge conflict");
        assert_eq!(snap.operation_kind, RepoOperationKind::Merging);
        assert!(snap.conflict_count > 0);
        let repo_id = snap.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P1-15");
        let extra_envs = build_isolated_extra_envs(probe_iso.path(), None);

        let fetch_resp = fetch_remote_with_env(
            &handle,
            FetchRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("origin".to_string()),
                prune: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p1-15-fetch-in-conflict".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
            &extra_envs,
            None,
        )
        .await
        .expect("fetch during existing merge conflict must succeed");
        assert!(
            !fetch_resp.has_conflicts,
            "successful fetch must report has_conflicts=false even when repo already had a merge conflict"
        );
        assert_eq!(
            fetch_resp.snapshot.operation_kind,
            RepoOperationKind::Merging,
            "existing merge conflict state must stay truthfully reflected in snapshot"
        );
        assert_eq!(
            fetch_resp
                .refs
                .remote_branches
                .iter()
                .find(|r| r.short_name == "origin/main")
                .expect("origin/main updated after fetch")
                .target_oid,
            new_remote_oid
        );

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}

/// C-R1-P2-01 & C-R1-P1-10：
/// 1) 非 Hook 子进程参数 basename 恰好为 `pre-push` 且非零退出，以及 `pre-push` Hook 退出 0 但后续传输失败，均绝不误判为 `HookFailed`；
/// 2) 验证隔离全局配置哨兵通过子进程环境生效、只读探针禁锁且宿主 `~/.gitconfig` 零变更。
#[test]
fn regression_11c_r2_p2_01_p1_10_trace2_non_hook_pre_push_counterexample_and_env_isolation() {
    let _serial = WAVE_11C_SYNC_SERIAL_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let app_data_fixture = IsolatedBAppDataFixture::new("r2-p2-01-p1-10");
    let app_data_dir = app_data_fixture.active_data_dir().to_path_buf();
    let work_guard = ExclusiveTempDir::new_or_panic("turret-11c-r2-p2-01-work");
    let isolated_cfg = IsolatedGitConfigFixture::new("11c-r2-p1-10-sentinel");
    fs::write(
        isolated_cfg.global_config_path(),
        b"[turret]\n\tisoSentinel = wave11c-r2-isolated-global\n",
    )
    .expect("write sentinel into isolated global gitconfig");
    let global_cfg_before = isolated_cfg.global_config_bytes();

    let dual = DualCloneFixture::new("11c-r2-p2-01");
    let repo_dir = dual.clone_a_path();
    let _ = dual.commit_in_a("p2_01.txt", b"push counterexample\n", "feat: p2-01 commit");

    // 构造一个非 Git 仓库的空目录，其目录名恰好为 `pre-push`：
    // 本地 git push 启动 transport/receive-pack 子进程参数含 basename `pre-push` 并以非零退出，绝非 hook 子进程
    let fake_remote_named_pre_push = work_guard.path().join("pre-push");
    fs::create_dir_all(&fake_remote_named_pre_push).expect("create fake pre-push dir");
    let fake_remote_str = strip_windows_verbatim_prefix(&fake_remote_named_pre_push)
        .to_string_lossy()
        .replace('\\', "/");
    run_isolated_git_setup(
        repo_dir,
        work_guard.path(),
        &["remote", "add", "badtarget", &fake_remote_str],
    );

    // P1-10：验证带 GIT_OPTIONAL_LOCKS=0 + --no-optional-locks 的只读探针准确读取隔离全局配置哨兵，不继承宿主
    let iso_envs =
        build_isolated_extra_envs(work_guard.path(), Some(isolated_cfg.global_config_path()));
    let mut sentinel_cmd = build_isolated_git_cmd(
        repo_dir,
        work_guard.path(),
        &["config", "--get", "turret.isoSentinel"],
        true,
    );
    for (k, v) in &iso_envs {
        sentinel_cmd.env(k, v);
    }
    let sentinel_out = sentinel_cmd
        .output()
        .expect("read isolated sentinel config");
    assert!(sentinel_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&sentinel_out.stdout).trim(),
        "wave11c-r2-isolated-global"
    );

    let rt = build_multi_thread_rt();
    rt.block_on(async {
        let state = AppState::with_data_dir(&app_data_dir);
        app_data_fixture.assert_state_confined(&state);
        let snap = commands::repo_open_in_state(
            &state,
            repo_dir.to_string_lossy().into_owned(),
            Some("win-11c-r2-p2-01"),
            None,
        )
        .await
        .expect("open repo for P2-01");
        let repo_id = snap.repo_id.clone();
        let handle = state
            .repo_manager
            .get_handle(&repo_id)
            .expect("handle for P2-01");

        // 1. 反例 A：非 Hook 子进程 argv 含 basename `pre-push` 且失败 -> 绝不能误判为 HookFailed
        let non_hook_err = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("badtarget".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p2-01-non-hook-pre-push".to_string(),
                expected_state_version: snap.state_version,
            },
            |_| {},
            &iso_envs,
            None,
        )
        .await
        .expect_err("push to non-repo directory named 'pre-push' must fail");
        assert_ne!(
            non_hook_err.code,
            AppErrorCode::HookFailed,
            "non-hook subprocess with argv basename 'pre-push' must NOT be misclassified as HookFailed: {non_hook_err:?}"
        );
        assert_eq!(non_hook_err.code, AppErrorCode::GitCliFailed);

        // 2. 反例 B：真实 pre-push Hook 退出码 0（成功通过），随后远端传输失败 -> 仍绝不能误判为 HookFailed
        let pass_hook = repo_dir.join(".git").join("hooks").join("pre-push");
        fs::write(&pass_hook, b"#!/bin/sh\nexit 0\n").expect("write passing pre-push hook");
        set_executable_permissions(&pass_hook).expect("chmod passing pre-push hook");

        let snap_2 = commands::repo_get_snapshot_in_state(&state, repo_id.clone())
            .await
            .expect("refresh before passing hook counterexample");
        let pass_hook_err = push_remote_with_env(
            &handle,
            PushRequest {
                repo_id: repo_id.clone(),
                remote_name: Some("badtarget".to_string()),
                branch_name: Some("main".to_string()),
                set_upstream: false,
                publish: false,
                auth_mode: SyncAuthMode::NonInteractive,
                operation_id: "op-r2-p2-01-passing-hook".to_string(),
                expected_state_version: snap_2.state_version,
            },
            |_| {},
            &iso_envs,
            None,
        )
        .await
        .expect_err("push with exit-0 pre-push hook to broken remote must still fail");
        assert_ne!(
            pass_hook_err.code,
            AppErrorCode::HookFailed,
            "exit-0 pre-push hook followed by transport error must NOT be misclassified as HookFailed: {pass_hook_err:?}"
        );
        assert_eq!(pass_hook_err.code, AppErrorCode::GitCliFailed);

        let _ = commands::repo_close_in_state(&state, repo_id).await;
    });

    assert_eq!(
        isolated_cfg.global_config_bytes(),
        global_cfg_before,
        "isolated global gitconfig must remain byte-for-byte untouched"
    );
    assert_eq!(active_sync_operation_count(), 0);
    app_data_fixture.assert_isolated_unchanged();
}
